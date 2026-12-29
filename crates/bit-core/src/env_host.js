// @bit-no-check - runs inside envs and other packages (require.resolve from their dirs): not bit-core's own dependencies
// bitx env host: runs an env's own compilers for what bitx doesn't compile natively.
// Protocol: one JSON job per stdin line, one JSON result per stdout line.
//   {"id", "type": "mdx"|"babel"|"ts"|"ws-*"|"lint"|"format", …} (ws-*: an env's workspace config writers;
//   lint/format: the env's own linter/formatter on the given components)
//   → {"id", "outputs": [{"path", "text"}]} | {"id", "error"}
'use strict';
const { createRequire } = require('module');
const path = require('path');
const fs = require('fs');
const readline = require('readline');

// (deps_cache_guard.js is appended: an env's compiler or linter writing over a file in a sandbox that runs as root but
// may not chown)
tolerateChownRefusal();

// Every compiler package (`@teambit/compilation.babel-compiler`, `@teambit/mdx.compilers.mdx-compiler`,
// `@teambit/typescript.typescript-compiler`) exports its build task from its index, and the task's base
// (`@teambit/compilation.compiler-task`) requires Bit's core `@teambit/compiler` when it loads - only for the aspect id
// it records when a build runs the task. An install on a machine without Bit's runtime leaves the core aspects unlinked
// (an import's install never gets the runtime), so loading the compiler failed and its components were counted as
// failed to compile, though transpiling never touches the task. There, the task's base is a stand-in that fails only
// when a task is made (never in a compile: build tasks run in build_pipeline.js, on Bit's runtime).
const COMPILER_TASK = '@teambit/compilation.compiler-task';
const CORE_ASPECT_MISSING = /Cannot find module '@teambit\/[^/.']+'/;
function compilerTaskStandIn() {
  const fail = () => {
    throw new Error(`${COMPILER_TASK} needs Bit's core aspects, which aren't linked (Bit's runtime isn't installed): \`bitx install\` gets them`);
  };
  class CompilerTask {
    constructor() {
      fail();
    }
    static from() {
      fail();
    }
  }
  return { CompilerTask };
}

// legacy's hookRequire, for everything this process loads: aspects' UI code requires its styles (Node can't
// load them, legacy returns {}), and a package whose main isn't index.js is found by its main
{
  const Module = require('module');
  const origRequire = Module.prototype.require;
  Module.prototype.require = function (id) {
    if (typeof id === 'string' && (id.endsWith('.scss') || id.endsWith('.css') || id.endsWith('.less') || id === 'reset-css')) return {};
    try {
      return origRequire.call(this, id);
    } catch (firstErr) {
      if (!firstErr || firstErr.code !== 'MODULE_NOT_FOUND' || typeof id !== 'string') throw firstErr;
      if (id === COMPILER_TASK && CORE_ASPECT_MISSING.test(firstErr.message)) return compilerTaskStandIn();
      try {
        const pkgJson = origRequire.call(this, path.join(id, 'package.json'));
        if (!pkgJson.main || pkgJson.main === 'index.js') throw firstErr;
        return origRequire.call(this, path.join(id, pkgJson.main));
      } catch {
        throw firstErr;
      }
    }
  };
}

// a no-op logger; every method returns it, so createLongProcessLogger().logProgress() works too
// Bit's core aspects (`@teambit/compiler`, `@teambit/typescript`: no dot in the name, unlike components such as
// `@teambit/compilation.babel-compiler`): legacy runs env code inside Bit, which always has them - a package needing
// one (compiler-task's `require('@teambit/compiler')`) gets the installed runtime's when its install doesn't have it
if (process.env.BITX_BIT_RUNTIME_NM) {
  const Module = require('module');
  const origResolve = Module._resolveFilename;
  const runtimeRequire = createRequire(path.join(process.env.BITX_BIT_RUNTIME_NM, '..', 'package.json'));
  Module._resolveFilename = function (request, parent, isMain, options) {
    try {
      return origResolve.call(this, request, parent, isMain, options);
    } catch (e) {
      if (e && e.code === 'MODULE_NOT_FOUND' && /^@teambit\/[^/.]+(\/.*)?$/.test(request)) {
        try { return runtimeRequire.resolve(request); } catch {}
      }
      throw e;
    }
  };
}
const logger = new Proxy({}, { get: () => () => logger });
const cache = new Map();

/** a compiler instance: `Cls.create(options, { logger })`, or, for versions predating `create` (e.g. babel-compiler 1.0.x,
 * mdx-compiler 1.0.x, which an older mdx-multi-compiler resolves), `Cls.from(options)(context)` */
function instantiate(Cls, options) {
  if (typeof Cls.create === 'function') return Cls.create(options, { logger });
  return Cls.from(options)({ createLogger: () => logger });
}

function requireFrom(dir, spec) {
  return createRequire(path.join(dir, 'package.json'))(spec);
}
function resolveDirFrom(dir, pkg) {
  return path.dirname(createRequire(path.join(dir, 'package.json')).resolve(`${pkg}/package.json`));
}
/** a package reachable from the env, directly or through its parent envs */
function findFrom(envDir, pkg, via = []) {
  for (const d of [envDir, ...via.map((v) => { try { return resolveDirFrom(envDir, v); } catch { return null; } }).filter(Boolean)]) {
    try { return resolveDirFrom(d, pkg); } catch {}
  }
  throw new Error(`cannot resolve ${pkg} from ${envDir}`);
}

function mdxCompilers(envDir) {
  const key = `mdx:${envDir}`;
  if (cache.has(key)) return cache.get(key);
  const multiDir = findFrom(envDir, '@teambit/mdx.compilers.mdx-multi-compiler', ['@teambit/mdx.mdx-env']);
  const { MDXCompiler } = requireFrom(multiDir, '@teambit/mdx.compilers.mdx-compiler');
  const { BabelCompiler } = requireFrom(multiDir, '@teambit/compilation.babel-compiler');
  const babelOptions = { babelConfig: path.join(multiDir, 'config', 'babel.config.js'), shouldCopyNonSupportedFiles: false };
  const babel = instantiate(BabelCompiler, babelOptions);
  // DocsAspect's default patterns are left to the docs (copied), like MDXMultiCompiler's ignoredPatterns
  const mdx = instantiate(MDXCompiler, { ignoredPatterns: ['**/*.docs.*'], babelOptions });
  const v = { babel, mdx };
  cache.set(key, v);
  return v;
}

/** the env's own BabelCompiler with its Babel config */
function babelCompiler(envDir, babelConfig, babelOptionsFrom, fallbackDir) {
  const key = `babel:${envDir}:${babelConfig}:${babelOptionsFrom || ''}`;
  if (cache.has(key)) return cache.get(key);
  let dir;
  try {
    dir = findFrom(envDir, '@teambit/compilation.babel-compiler', ['@teambit/react.react-env', '@teambit/node.node', '@teambit/mdx.mdx-env']);
  } catch (e) {
    // an aspect env on Bit's own aspects (`babel.createCompiler`): Bit's BabelCompiler, from its runtime
    if (!fallbackDir) throw e;
    dir = findFrom(fallbackDir, '@teambit/compilation.babel-compiler');
  }
  const { BabelCompiler } = require(dir);
  // an env passing Babel's options object rather than a config file (the aspect env's `babelTransformOptions`)
  const options = babelOptionsFrom ? { babelTransformOptions: require(babelOptionsFrom).babelConfig } : { babelConfig };
  const babel = instantiate(BabelCompiler, { ...options, shouldCopyNonSupportedFiles: false });
  // (the names its options give that Babel can't find from the dir it runs in: from the env's package, as the build
  // host resolves them - deps_cache_guard.js, appended)
  if (babel && babel.transformOptions && typeof babel.transformOptions === 'object') babel.transformOptions = withEnvBabelNames(babel.transformOptions, envDir);
  cache.set(key, babel);
  return babel;
}

/** the TypeScript the env compiles with, as legacy's TypescriptCompiler gets it: the env's own `typescript` when the env
 * hands it one (tsOwn: Bit's core React/Node envs pass the one @teambit/react requires, an env file passing
 * `typescript`), else the compiler package's own; tsDir is where that resolves from. Without tsDir: its
 * TypescriptCompiler's, else one the env itself resolves */
function typescriptFor(envDir, fallbackDir, tsDir, tsOwn) {
  const key = `ts:${envDir}:${fallbackDir || ''}:${tsDir || ''}:${tsOwn ? 1 : 0}`;
  if (cache.has(key)) return cache.get(key);
  let ts;
  if (tsDir) {
    if (!tsOwn) {
      try { ts = requireFrom(findFrom(tsDir, '@teambit/typescript.typescript-compiler'), 'typescript'); } catch {}
    }
    if (!ts) {
      try { ts = requireFrom(tsDir, 'typescript'); } catch {}
    }
    if (ts) {
      cache.set(key, ts);
      return ts;
    }
  }
  try {
    ts = requireFrom(findFrom(envDir, '@teambit/typescript.typescript-compiler'), 'typescript');
  } catch {
    try {
      ts = requireFrom(envDir, 'typescript');
    } catch (e) {
      // an aspect env built on Bit's React env: its TypeScript is the React env's (from Bit's runtime)
      if (!fallbackDir) throw e;
      ts = requireFrom(findFrom(fallbackDir, '@teambit/typescript.typescript-compiler', ['@teambit/typescript']), 'typescript');
    }
  }
  cache.set(key, ts);
  return ts;
}

/** an env's workspace config writers (env.workspaceConfig().compute), per env, loaded once */
const writersByEnv = new Map();
function envWriters(envId, envMain) {
  // per env version (its main file): two versions of an env in one run each get their own
  const key = `${envId}|${envMain}`;
  if (writersByEnv.has(key)) return writersByEnv.get(key);
  const mod = require(envMain);
  let env = mod && mod.__esModule && mod.default ? mod.default : mod.default || mod;
  if (typeof env === 'function') env = new env();
  const context = {
    envId,
    createLogger: () => logger,
    getAspect: () => {
      throw new Error('bitx: config writers needing other aspects are not supported yet');
    },
  };
  const list = typeof env.workspaceConfig === 'function' ? env.workspaceConfig() : undefined;
  const writers = list ? (typeof list.compute === 'function' ? list.compute(context) : list) : [];
  const v = { env, writers };
  writersByEnv.set(key, v);
  return v;
}
function writerOf(job) {
  const { env, writers } = envWriters(job.envId, job.envMain);
  const writer = writers.find((w) => w.id === job.writerId);
  if (!writer) throw new Error(`${job.envId} has no config writer ${job.writerId}`);
  return { env, writer };
}
/** an env's scripts map (legacy ScriptsService.transform: `env.scripts()(context)`, a Scripts or a plain map); null
 * when it defines none */
function envScripts(job) {
  const { env } = envWriters(job.envId, job.envMain);
  if (typeof env.scripts !== 'function') return null;
  let s = env.scripts();
  if (typeof s === 'function') s = s({ envId: job.envId, createLogger: () => logger, getAspect: () => { throw new Error('bitx: scripts needing other aspects are not supported yet'); } });
  if (!s) return null;
  return typeof s.getAll === 'function' ? s.getAll() : s;
}
/** a function script, called with legacy's ScriptExecuteContext (`{ components }`) from the workspace root; what it
 * logs is returned (stdout carries the protocol), with its failure if it threw */
async function runScriptFunction(job) {
  const handler = (envScripts(job) || {})[job.name];
  if (typeof handler !== 'function') throw new Error(`script "${job.name}" is not a function in environment "${job.envId}"`);
  process.chdir(job.rootDir);
  const util = require('util');
  const logs = [];
  const saved = {};
  for (const m of ['log', 'info', 'warn', 'error', 'debug']) {
    saved[m] = console[m];
    console[m] = (...args) => logs.push(util.format(...args));
  }
  const components = job.components.map((c) => ({
    id: { toString: () => c.id, toStringWithoutVersion: () => c.id.split('@')[0], fullName: c.name, scope: c.scope },
    rootDir: c.rootDir,
  }));
  try {
    await handler({ components });
    return { logs, failure: null };
  } catch (e) {
    return { logs, failure: String((e && e.message) || e) };
  } finally {
    Object.assign(console, saved);
  }
}
/** EnvMapValue as legacy passes it: the env, its components' ids and dirs */
function envMapValue(job, env) {
  return { env, id: job.envMap.ids, paths: job.envMap.paths };
}

/** components as the env's linter/formatter reads them (legacy's Component + ComponentMap) */
function defenderContext(job) {
  const fs = require('fs');
  const components = job.components.map((c) => ({
    id: { toString: () => c.id },
    filesystem: {
      files: c.files.map((f) => ({
        path: f.path,
        relative: f.relative,
        extname: path.extname(f.path),
        get contents() { return fs.readFileSync(f.path); },
      })),
    },
  }));
  const componentsDirMap = { components, toArray: () => components.map((c, i) => [c, job.components[i].dir]) };
  return { components, componentsDirMap, rootDir: job.rootDir, envRuntime: { id: job.envId } };
}
/**
 * the core React env's linter/formatter, as ReactEnv.getLinter/getFormatter build them (teambit.react/react, and the
 * core envs merged with it: teambit.harmony/node, teambit.harmony/aspect, teambit.envs/env): its eslintrc, tsconfig
 * and prettier config through the same config mutators, from the installed @teambit/react (Bit's runtime version)
 */
function coreReactService(job, name, context, transformers = []) {
  const dist = path.join(job.coreReactDir, 'dist');
  // runTransformersWithContext: each transformer gets the mutator (and the transform context) and returns it
  const run = (mutator, ctx) => (Array.isArray(transformers) ? transformers : []).reduce((acc, t) => t(acc, ctx) || acc, mutator);
  const req = createRequire(path.join(dist, 'index.js'));
  if (name === 'linter') {
    const { ESLintLinter } = req('@teambit/defender.eslint-linter');
    const { EslintConfigMutator } = req('@teambit/defender.eslint.config-mutator');
    const eslintConfig = req(path.join(dist, 'eslint', 'eslintrc'));
    // ReactEnv.getEslintOptions: plugins resolve from the React env (cwd), no .eslintrc lookup
    const config = {
      overrideConfig: eslintConfig,
      extensions: context.extensionFormats,
      useEslintrc: false,
      cwd: dist,
      fix: !!context.fix,
      fixTypes: context.fixTypes,
    };
    const mutator = new EslintConfigMutator(Object.assign({}, eslintConfig, { config, extensions: context.extensionFormats }));
    mutator.addExtensionTypes(['.md', '.mdx']);
    mutator.setTsConfig(path.join(dist, 'typescript', 'tsconfig.json'));
    return ESLintLinter.create(run(mutator.clone(), { fix: !!context.fix }).raw, { logger });
  }
  const { PrettierFormatter } = req('@teambit/defender.prettier-formatter');
  const { PrettierConfigMutator } = req('@teambit/defender.prettier.config-mutator');
  const prettierConfig = req(path.join(dist, 'prettier', 'prettier.config'));
  return PrettierFormatter.create({ config: run(new PrettierConfigMutator(prettierConfig).clone(), { check: !!(context && context.check) }).raw }, { logger });
}

/**
 * an aspect-based env (an aspect whose provider registers an env built on a core env: `envs.merge(new MyEnv(react.reactEnv),
 * react.reactEnv)`, `node.compose([...])`): its provider runs with stand-ins for Bit's framework - the core envs being the
 * React env's linter/formatter above - and the env it registers is the one linted/formatted with. Lint/format overrides
 * the stand-ins don't know fail, never silently differ.
 */
const CORE_ENV_PKGS = { '@teambit/react': 'react', '@teambit/node': 'node', '@teambit/aspect': 'aspect', '@teambit/env': 'env', '@teambit/envs': 'envs' };
function legacyMerge(target, source) {
  const names = new Set();
  for (let o = source; o && o !== Object.prototype; o = Object.getPrototypeOf(o)) for (const n of Object.getOwnPropertyNames(o)) names.add(n);
  for (const key of names) {
    if (key === 'constructor' || target[key]) continue;
    const fn = source[key];
    if (['icon', 'name', 'description'].includes(key)) target[key] = fn;
    if (fn && fn.bind) target[key] = fn.bind(source);
  }
  return target;
}
function aspectEnv(job) {
  const key = `aspect:${job.envId}:${job.aspectEnvDir}`;
  if (cache.has(key)) return cache.get(key);
  // the core envs' build pipelines as Bit 2.2.164 builds them, as tasks (aspectId, name) - all a sign reads of them:
  // ReactEnv.getBuildPipe (NodeEnv's is React's) is its TypeScript compile and Jest; AspectEnv's adds a Babel compile.
  // An env written against the getter API calls them on the core env it was handed (`this.react.getBuildPipe(...)`,
  // with a reactEnv from `react.reactEnv`), or gets them through envs.merge
  const task = (aspectId, name) => ({ aspectId, name });
  const compilerTask = (name = 'TSCompiler') => task('teambit.compilation/compiler', name);
  const jestTask = (m) => task('teambit.defender/tester', (m && m.name) || 'JestTest');
  const coreEnv = (kind) => {
    const pipe = (modifiers = {}) =>
      kind === 'aspect' ? [compilerTask('BabelCompiler'), compilerTask(), jestTask()] : [compilerTask(), jestTask(modifiers && modifiers.jestModifier)];
    const withoutCompiler = () => pipe().filter((t) => t.aspectId !== 'teambit.compilation/compiler');
    return {
      getLinter: (ctx, t = []) => coreReactService(job, 'linter', ctx, t),
      getFormatter: (ctx, t = []) => coreReactService(job, 'formatter', ctx, t),
      getBuildPipe: pipe,
      createBuildPipeWithoutCompiler: withoutCompiler,
      getBuildPipeWithoutCompiler: withoutCompiler,
      getCjsCompilerTask: () => compilerTask(),
      createCjsCompilerTask: () => compilerTask(),
      getEsmCompilerTask: () => compilerTask(),
      createEsmCompilerTask: () => compilerTask(),
      getJestTesterTask: (m) => jestTask(m),
    };
  };
  const core = coreEnv('react');
  const lintish = /eslint|prettier|linter|formatter/i;
  const envs = {
    merge: legacyMerge,
    compose: (env, transformers = []) => transformers.reduce((acc, t) => t(acc), env),
    override: (props) => (env) => legacyMerge(props, env),
    registerEnv: (env) => { registered = env; },
  };
  let registered = null;
  // a core aspect's main: its env, compose/merge, and env transformers - useEslint/usePrettier as ReactMain has them
  const coreMain = (envProp, kind = 'react') => new Proxy({ [envProp]: kind === 'react' ? core : coreEnv(kind) }, {
    get(t, prop) {
      if (prop in t) return t[prop];
      if (prop === 'compose') return (transformers = [], target = {}) => envs.compose(legacyMerge(target, core), transformers);
      if (prop === 'useEslint') return (m) => envs.override({ getLinter: (ctx) => core.getLinter(ctx, (m && m.transformers) || []) });
      if (prop === 'usePrettier') return (m) => envs.override({ getFormatter: (ctx) => core.getFormatter(ctx, (m && m.transformers) || []) });
      if (typeof prop === 'string' && lintish.test(prop)) return () => { throw new Error(`bitx: ${job.envId} uses ${prop}, which bitx doesn't run natively yet`); };
      return () => (env) => env; // other env transformers (TypeScript, webpack, jest): not lint/format
    },
  });
  const stubs = { react: coreMain('reactEnv'), node: coreMain('nodeEnv', 'node'), aspect: coreMain('aspectEnv', 'aspect'), env: coreMain('envEnv', 'env'), envs };
  const noop = new Proxy(function () {}, { get: () => noop, apply: () => noop });
  // the core aspects' packages: just their aspect objects, tagged, so the provider's dependencies map to the stand-ins
  const Module = require('module');
  const origLoad = Module._load;
  Module._load = function (request, parent, isMain) {
    if (CORE_ENV_PKGS[request]) {
      const tag = CORE_ENV_PKGS[request];
      return new Proxy({}, { get: (_, prop) => (typeof prop === 'string' && prop.endsWith('Aspect') ? { id: request, __bitxStub: tag } : noop) });
    }
    if (/^@teambit\/(generator|typescript|compiler|preview|builder|logger|workspace|component|jest|webpack|babel|mdx|pkg|application|dependency-resolver|dev-files|tester|linter|formatter)$/.test(request)) {
      return new Proxy({}, { get: (_, prop) => (typeof prop === 'string' && prop.endsWith('Aspect') ? { id: request, __bitxStub: 'other' } : noop) });
    }
    return origLoad.apply(this, arguments);
  };
  try {
    const dist = path.join(job.aspectEnvDir, 'dist');
    const files = fs.readdirSync(dist).filter((f) => /\.(main\.runtime|extension)\.js$/.test(f));
    let Runtime = null;
    for (const f of files) {
      const mod = require(path.join(dist, f));
      Runtime = Object.values(mod).find((v) => typeof v === 'function' && typeof v.provider === 'function');
      // an older env's runtime manifest: `provider` and `dependencies` on an instance (`implements RuntimeManifest`,
      // registered with `Aspect.addRuntime(new XMain())`) rather than static on the class
      if (!Runtime) {
        const Manifest = Object.values(mod).find((v) => typeof v === 'function' && v.prototype && typeof v.prototype.provider === 'function');
        if (Manifest) Runtime = new Manifest();
      }
      if (Runtime) break;
    }
    if (!Runtime) throw new Error(`bitx: ${job.envId} has no main runtime to load`);
    const deps = (Runtime.dependencies || []).map((d) => (d && d.__bitxStub && stubs[d.__bitxStub]) || noop);
    const ret = Runtime.provider(deps, {}, {});
    return Promise.resolve(ret).then(() => {
      Module._load = origLoad;
      if (!registered) throw new Error(`bitx: ${job.envId} registered no env`);
      cache.set(key, registered);
      return registered;
    }, (e) => { Module._load = origLoad; throw e; });
  } catch (e) {
    Module._load = origLoad;
    throw e;
  }
}
/** an env service (linter/formatter): `env.linter()` returns the service, or a handler that creates it; undefined
 * when the env has none (legacy's LinterService/FormatterService then report nothing for it) */
async function envService(job, name, context) {
  if (job.aspectEnvDir) {
    const env = await aspectEnv(job);
    const get = name === 'linter' ? 'getLinter' : 'getFormatter';
    if (typeof env[get] !== 'function') return undefined;
    return env[get](context);
  }
  if (job.coreReactDir) return coreReactService(job, name, context);
  const { env } = envWriters(job.envId, job.envMain);
  if (typeof env[name] !== 'function') return undefined;
  let s = env[name]();
  if (typeof s === 'function') s = s({ envId: job.envId, createLogger: () => logger, getAspect: () => { throw new Error(`bitx: the ${name} needs other aspects`); } });
  return s;
}
/**
 * whether the env's build pipeline lints: legacy's `bit lint` runs every env's linter, but a build (Ripple CI) lints
 * only with a task of teambit.defender/linter in the env's pipeline (EslintTask, OxlintTask: LinterTask.from), and only
 * its errors fail the component. The core envs' pipelines (React's, and node/aspect/env's built on it) have none; an
 * env class's `build()` is asked for its tasks. null: unknown (a pipeline that can't be built here)
 */
async function buildLints(job) {
  if (job.coreReactDir && !job.aspectEnvDir) return false;
  const isLinter = (task) => !!task && task.aspectId === 'teambit.defender/linter';
  try {
    if (job.aspectEnvDir) {
      const env = await aspectEnv(job);
      // the core env's pipeline, unless the registered env brings its own
      if (typeof env.getBuildPipe !== 'function') return false;
      return env.getBuildPipe().some(isLinter);
    }
    const { env } = envWriters(job.envId, job.envMain);
    if (typeof env.build !== 'function') return false;
    const pipeline = env.build();
    const tasks = (pipeline && (pipeline.tasks || pipeline._tasks)) || [];
    // what tasks take from Bit (other aspects - the compiler's, the tester's -, workers) gets a stand-in: only the task's
    // own aspect matters
    const noop = new Proxy(function () {}, { get: () => noop, apply: () => noop });
    const context = new Proxy({ envId: job.envId, createLogger: () => logger, getAspect: () => noop }, { get: (t, k) => (k in t ? t[k] : noop) });
    let unknown = false;
    for (const t of tasks) {
      try {
        if (isLinter(typeof t.handler === 'function' ? t.handler(context) : t)) return true;
      } catch (_) {
        unknown = true;
      }
    }
    return unknown ? null : false;
  } catch (_) {
    return null;
  }
}
/**
 * the env's own build pipeline, as its tasks (aspectId, name), for a build that runs each task itself (bitx sign):
 * an env class's `build()` (its tasks' handlers given stand-ins for what they take from Bit), an aspect-based env's
 * getBuildPipe(); and whether the env has a preview (Bit's preview aspect adds its tasks then). tasks null: the
 * pipeline can't be read here (a core env's is Bit's own).
 */
async function buildTasks(job) {
  const describe = (t) => ({ aspectId: (t && t.aspectId) || null, name: (t && t.name) || null, description: (t && typeof t.description === 'string' && t.description) || null });
  const noop = new Proxy(function () {}, { get: () => noop, apply: () => noop });
  const context = new Proxy({ envId: job.envId, createLogger: () => logger, getAspect: () => noop }, { get: (t, k) => (k in t ? t[k] : noop) });
  const resolve = (t) => (typeof t.handler === 'function' ? t.handler(context) : t);
  if (job.coreReactDir && !job.aspectEnvDir) return { tasks: null, why: "a core env: its build pipeline is Bit's own" };
  if (job.aspectEnvDir) {
    const env = await aspectEnv(job);
    const tasks = typeof env.getBuildPipe === 'function' ? env.getBuildPipe() : [];
    return { tasks: tasks.map(describe), preview: typeof env.preview === 'function' || typeof env.getPreview === 'function' };
  }
  const { env } = envWriters(job.envId, job.envMain);
  const pipeline = typeof env.build === 'function' ? env.build() : null;
  const raw = (pipeline && (pipeline.tasks || pipeline._tasks)) || [];
  return { tasks: raw.map(resolve).map(describe), preview: typeof env.preview === 'function' };
}
/**
 * the env's formatter as legacy's schema hands it to the extractor (SchemaMain: env.getFormatter(), whose
 * formatSnippet formats `@example` code): the Prettier module it formats with and its options - the extractor runs
 * formatSnippet's own call with them. null: the env has no snippet formatter.
 */
async function snippetFormatter(job) {
  const f = await envService(job, 'formatter', defenderContext({ ...job, components: [] }));
  if (!f || typeof f.formatSnippet !== 'function' || !f.prettierModule) return { formatter: null };
  let modulePath = null;
  for (const [file, m] of Object.entries(require.cache)) {
    if (m && m.exports === f.prettierModule) {
      modulePath = file;
      break;
    }
  }
  if (!modulePath) return { formatter: null };
  return { formatter: { prettier: modulePath, options: JSON.parse(JSON.stringify(f.options || {})) } };
}
/** a tool's failure as legacy's JSON reports it (the error's own fields: loc, cause, codeFrame…), plus its message */
function toolError(e) {
  let plain = {};
  try {
    plain = JSON.parse(JSON.stringify(e));
  } catch (_) {}
  return { error: plain, message: String((e && e.message) || e).split('\n')[0] };
}
async function defender(job) {
  // the env's tools resolve configs (and their plugins) from the workspace
  process.chdir(job.rootDir);
  const context = defenderContext(job);
  // a tool that throws (a file it can't parse) fails the env's whole batch, like legacy: reported, not "not native"
  try {
    const r = await defenderRun(job, context);
    // the host's heap after the job: linters cache TypeScript programs, bitx starts a fresh host past a limit
    r.heapUsed = process.memoryUsage().heapUsed;
    return r;
  } catch (e) {
    const err = toolError(e);
    if (process.env.BITX_DEBUG) process.stderr.write(`${(e && e.stack) || e}\n`);
    return { results: [], errors: [err.error], messages: [err.message] };
  }
}
async function defenderRun(job, context) {
  if (job.type === 'lint') {
    // legacy's LinterService defaults (linter config: extension formats, fix types; quiet off)
    const lintContext = {
      ...context,
      quiet: false,
      extensionFormats: ['.ts', '.tsx', '.js', '.jsx', '.mjs'],
      fix: !!job.fix,
      fixTypes: job.fixTypes || ['layout', 'problem', 'suggestion'],
    };
    const linter = await envService(job, 'linter', lintContext);
    if (!linter) return { results: [] };
    const r = await linter.lint(lintContext);
    // the linter's own result (legacy's `bit lint --json` is built from it): per component without the
    // component object, and the env's totals
    const totals = {};
    for (const k of Object.keys(r)) if (k.startsWith('total')) totals[k] = r[k];
    return {
      totals,
      buildLints: await buildLints(job),
      results: (r.results || []).map((x) => {
        const { component, ...legacy } = x;
        return {
          id: component.id.toString(),
          output: x.output || '',
          errors: (x.totalErrorCount || 0) + (x.totalFatalErrorCount || 0),
          warnings: x.totalWarningCount || 0,
          fixable: (x.totalFixableErrorCount || 0) + (x.totalFixableWarningCount || 0),
          legacy,
        };
      }),
    };
  }
  const formatter = await envService(job, 'formatter', context);
  if (!formatter) return { results: [] };
  const r = job.check ? await formatter.check({ ...context, check: true }) : await formatter.format(context);
  return {
    results: (r.results || []).map((x) => ({
      id: x.component.id.toString(),
      files: (x.results || []).map((f) => ({ path: f.filePath, hasIssues: !!f.hasIssues })),
      // legacy's `bit format --json`: the formatter's file results as they are (newContent for files with issues)
      legacy: { results: x.results || [] },
    })),
  };
}

function stripDist(p) {
  return p.replace(/\\/g, '/').replace(/^dist\//, '');
}

// a Bit compiler's output file; a source map's sourceRoot (Bit's Babel compiler sets the component dir) is a URL
// in the map: forward slashes on Windows too, as the TS and SWC compiles write it
function compiledOutput(o) {
  let text = o.outputText;
  if (o.outputPath.endsWith('.map')) {
    try {
      const map = JSON.parse(text);
      if (typeof map.sourceRoot === 'string' && map.sourceRoot.includes('\\')) {
        map.sourceRoot = map.sourceRoot.replace(/\\/g, '/');
        text = JSON.stringify(map);
      }
    } catch (e) { /* not JSON: kept as written */ }
  }
  return { path: stripDist(o.outputPath), text };
}

/**
 * the env's own compiler, whatever it is (VueCompiler, an Angular multi-compiler, a framework's TypeScript compiler):
 * `env.compiler()` instantiated with an env context, as legacy's CompilerMain gets it. What it asks of Bit gets a
 * stand-in: the workspace (its path, component dirs), the scope and isolator paths a compiler adds to module lookup,
 * and no registered apps (a compiler telling apps apart then looks at the component's files, as it does for an app
 * not compiled yet). One instance per env version.
 */
const envCompilers = new Map();
async function envCompiler(job) {
  const key = `${job.envId}|${job.envMain}`;
  if (envCompilers.has(key)) return envCompilers.get(key);
  let mod;
  try {
    mod = require(job.envMain);
  } catch (e) {
    // an ES module Node can't require (top-level await): imported
    if (!e || (e.code !== 'ERR_REQUIRE_ASYNC_MODULE' && e.code !== 'ERR_REQUIRE_ESM')) throw e;
    mod = await import(require('url').pathToFileURL(job.envMain).href);
  }
  let env = mod && mod.__esModule && mod.default ? mod.default : mod.default || mod;
  if (typeof env === 'function') env = new env();
  if (typeof env.compiler !== 'function') {
    envCompilers.set(key, null);
    return null;
  }
  const os = require('os');
  const noop = new Proxy(function () {}, { get: (_, k) => (k === Symbol.toPrimitive ? () => '' : noop), apply: () => noop });
  const scratch = path.join(os.tmpdir(), 'bitx-compiler-capsules');
  const dirs = job.componentDirs || {};
  const bare = (id) => String(id).split('@')[0];
  const workspace = {
    path: job.rootDir,
    rootComponentsPath: path.join(job.rootDir, 'node_modules'),
    componentDir: (id) => path.join(job.rootDir, dirs[bare(id)] || ''),
    hasId: (id) => bare(id) in dirs,
    listIds: () => Object.keys(dirs).map((d) => componentIdOf(d)),
    getInjectedDirs: async () => [],
  };
  const aspects = {
    'teambit.workspace/workspace': workspace,
    'teambit.harmony/application': { listAppsById: () => undefined, listApps: () => [], listAppsComponents: async () => [] },
    'teambit.scope/scope': { path: path.join(job.rootDir, '.bit'), getAspectCapsulePath: () => scratch, getScopeAspectsLoader: () => ({ getIsolateOpts: () => ({}) }) },
    'teambit.component/isolator': { getCapsulesRootDir: ({ baseDir } = {}) => path.join(scratch, require('crypto').createHash('sha1').update(String(baseDir)).digest('hex').slice(0, 10)) },
  };
  // (the env's id as Bit hands it, a ComponentID)
  const envId = componentIdOf(job.envVersion ? `${job.envId}@${job.envVersion}` : job.envId);
  const context = { envId, name: job.envId, createLogger: () => logger, getAspect: (id) => aspects[id] || noop };
  let compiler = env.compiler();
  if (typeof compiler === 'function') compiler = compiler(context);
  compiler = await compiler;
  if (!compiler) {
    envCompilers.set(key, null);
    return null;
  }
  envCompilers.set(key, compiler);
  return compiler;
}
/** the package directory the compiler writes into (legacy's compiler.getDistDir(): `out` for a VS Code extension's) */
function compilerDistDir(compiler) {
  const d = (typeof compiler.getDistDir === 'function' && compiler.getDistDir()) || compiler.distDir || 'dist';
  const n = path.normalize(String(d)).replace(/[\\/]+$/, '');
  if (!n || n === '.' || path.isAbsolute(n) || n.split(/[\\/]/).includes('..') || n.split(/[\\/]/)[0] === 'node_modules')
    throw new Error(`the env's compiler writes into "${d}": not a directory inside the component's package`);
  return n.replace(/\\/g, '/');
}
async function envCompilerProbe(job) {
  const compiler = await envCompiler(job);
  if (!compiler) return { compiler: false };
  // a dist dir that isn't one (absolute, `..`) is left out: the compile itself fails with why, rather than the probe
  // failing and the env looking like it has no compiler
  let distDir;
  try {
    distDir = compilerDistDir(compiler);
  } catch {}
  return { compiler: true, distDir };
}
/**
 * one component through the env's own compiler, as legacy's ComponentCompiler does: each file the compiler supports
 * through transpileFile (outputs relative to its dist dir), the rest copied when it copies unsupported files, and
 * transpileComponent, which writes into the component's package itself - what it wrote is taken into the output
 * too. Everything lands in job.out, which bitx then makes the package's dist dir (the compiler's getDistDir()).
 */
/**
 * A component file's path as the compiler judges it (`isFileSupported`): the directories above the component without
 * dot-directories, whose segments a compiler's glob patterns (MDXCompiler's `**\/*.docs.*`) never match through - so
 * a workspace inside one (a `.claude/worktrees` checkout) judges its files as any other does (build_pipeline.js too).
 */
function judgedPath(file) {
  const p = file && file.path;
  const rel = file && file.relative;
  if (!p || !rel || !p.endsWith(rel)) return p;
  const above = p.slice(0, p.length - rel.length);
  return above.split(/([\\/])/).map((s) => (s.length > 1 && s.startsWith('.') && s !== '..' ? `_${s.slice(1)}` : s)).join('') + rel;
}

async function envCompile(job) {
  const compiler = await envCompiler(job);
  if (!compiler) throw new Error(`the env ${job.envId} has no compiler()`);
  const distDir = compilerDistDir(compiler);
  const compilers = Array.isArray(compiler.compilers) ? compiler.compilers : [compiler];
  const byFile = compilers.some((c) => c && typeof c.transpileFile === 'function');
  const byComponent = compilers.some((c) => c && typeof c.transpileComponent === 'function');
  if (!byFile && !byComponent) throw new Error(`the env's compiler implements neither transpileFile nor transpileComponent`);
  const files = job.files.map((f) => ({ path: f.path, relative: f.relative, basename: path.basename(f.path), extname: path.extname(f.path), contents: fs.readFileSync(f.path) }));
  const write = (rel, data) => {
    const p = path.join(job.out, rel);
    fs.mkdirSync(path.dirname(p), { recursive: true });
    fs.writeFileSync(p, data);
  };
  const written = new Set();
  let transpiled = 0;
  let copied = 0;
  const errors = [];
  const initiator = job.initiator || 'cmd-report';
  if (byFile) {
    for (const file of files) {
      const supported = compiler.isFileSupported(judgedPath(file));
      let results;
      if (supported) {
        try {
          results = await compiler.transpileFile(file.contents.toString(), { componentDir: job.componentDir, filePath: file.relative, initiator });
        } catch (e) {
          errors.push(`${file.relative}: ${(e && e.message) || e}`);
          continue;
        }
      }
      if (supported && results) {
        for (const r of results) {
          write(r.outputPath, r.outputText);
          written.add(path.normalize(r.outputPath));
        }
        transpiled += 1;
      } else if (compiler.shouldCopyNonSupportedFiles) {
        write(file.relative, file.contents);
        written.add(path.normalize(file.relative));
        copied += 1;
      }
    }
  }
  if (byComponent) {
    const toCompile = files.filter((f) => compiler.isFileSupported(judgedPath(f)));
    if (!byFile && compiler.shouldCopyNonSupportedFiles) {
      for (const f of files.filter((x) => !compiler.isFileSupported(judgedPath(x)))) {
        write(f.relative, f.contents);
        written.add(path.normalize(f.relative));
        copied += 1;
      }
    }
    if (toCompile.length) {
      const fsys = { files, byGlob: (patterns) => files.filter((f) => patterns.some((p) => globMatch(p, f.relative))) };
      const id = componentIdOf(job.componentId);
      const component = { id, filesystem: fsys, state: { filesystem: fsys, _consumer: { files } } };
      const outDist = path.join(job.packageDir, distDir);
      const started = Date.now() - 1000;
      try {
        await compiler.transpileComponent({ component, componentDir: job.componentDir, outputDir: job.packageDir, initiator });
      } catch (e) {
        errors.push(`${(e && e.message) || e}`);
      }
      // what it wrote this time, unless a file's transpileFile output says otherwise (legacy writes those last)
      const walk = (dir) => (fs.existsSync(dir) ? fs.readdirSync(dir, { withFileTypes: true }).flatMap((d) => (d.isDirectory() ? walk(path.join(dir, d.name)) : [path.join(dir, d.name)])) : []);
      for (const p of walk(outDist)) {
        const rel = path.relative(outDist, p);
        if (written.has(rel) || fs.statSync(p).mtimeMs < started) continue;
        write(rel, fs.readFileSync(p));
      }
      transpiled += toCompile.length;
    }
  }
  if (errors.length) throw new Error(`the env's compiler failed:\n${errors.join('\n')}`);
  return { transpiled, copied, distDir };
}
/** `scope/name@version` as a ComponentID: what a compiler reads of one */
function componentIdOf(str) {
  const at = str.indexOf('@', 1);
  const name = at > 0 ? str.slice(0, at) : str;
  const version = at > 0 ? str.slice(at + 1) : undefined;
  const slash = name.indexOf('/');
  const fullName = name.slice(slash + 1);
  return {
    scope: name.slice(0, slash),
    fullName,
    name: fullName,
    version,
    hasVersion: () => !!version,
    toString: () => str,
    toStringWithoutVersion: () => name,
    isEqual: (other) => String(other) === str,
    isEqualWithoutVersion: (other) => String(other).split('@')[0] === name,
    _legacy: { name: fullName, scope: name.slice(0, slash), version },
  };
}
/** a glob as a component's byGlob matches its files' relative paths: `*` within a path segment, `**` across them */
function globMatch(pattern, rel) {
  const re = pattern.replace(/[.+^${}()|[\]\\]/g, '\\$&').replace(/\*\*\/?/g, '\u0000').replace(/\*/g, '[^/]*').replace(/\?/g, '[^/]').replace(/\u0000/g, '.*');
  return new RegExp(`^${re}$`).test(rel.replace(/\\/g, '/'));
}

function run(job) {
  if (job.type === 'env-compiler-probe') return envCompilerProbe(job);
  if (job.type === 'env-compile') return envCompile(job);
  if (job.type === 'mdx') {
    const { babel, mdx } = mdxCompilers(job.envDir);
    const opts = { filePath: job.file, componentDir: job.componentDir };
    let out = null;
    if (babel.isFileSupported(job.file)) out = babel.transpileFile(job.content, opts);
    else if (mdx.isFileSupported(job.file)) out = mdx.transpileFile(job.content, opts);
    if (!out) return { copy: true };
    return { outputs: out.map(compiledOutput) };
  }
  if (job.type === 'babel') {
    const babel = babelCompiler(job.envDir, job.babelConfig, job.babelOptionsFrom, job.babelFallbackDir);
    if (!babel.isFileSupported(job.file)) return { copy: true };
    const out = babel.transpileFile(job.content, { filePath: job.file, componentDir: job.componentDir });
    if (!out) return { copy: true };
    return { outputs: out.map(compiledOutput) };
  }
  if (job.type === 'ts') {
    const ts = typescriptFor(job.envDir, job.tsFallbackDir, job.tsDir, job.tsOwn);
    const conv = ts.convertCompilerOptionsFromJson(job.options || {}, '.');
    // an option this TypeScript doesn't know (react-jsx before 4.1) would be dropped silently: fail instead
    if (conv.errors && conv.errors.length) {
      throw new Error(`TypeScript ${ts.version} can't take the env's compiler options: ${conv.errors.map((e) => ts.flattenDiagnosticMessageText(e.messageText, ' ')).join('; ')}`);
    }
    const compilerOptions = conv.options;
    compilerOptions.sourceRoot = job.componentDir.replace(/\\/g, '/'); // a URL in the map: forward slashes on Windows too
    compilerOptions.rootDir = '.';
    const r = ts.transpileModule(job.content, { compilerOptions, fileName: job.file, reportDiagnostics: false });
    const jsPath = job.file.replace(/\.([cm]?)[tj]sx?$/, (_, m) => `.${m}js`);
    const outputs = [{ path: jsPath, text: r.outputText }];
    if (r.sourceMapText) outputs.push({ path: `${jsPath}.map`, text: r.sourceMapText });
    return { outputs };
  }
  // workspace config writers (legacy's workspace-config-files): bitx lays the files out, the env's
  // own writers compute them
  if (job.type === 'ws-writers') {
    const { writers } = envWriters(job.envId, job.envMain);
    return {
      writers: writers.map((w) => ({ id: w.id, name: w.name, hasMerge: typeof w.mergeConfigFiles === 'function', patterns: w.patterns || [] })),
    };
  }
  if (job.type === 'ws-calc') {
    const { env, writer } = writerOf(job);
    const files = writer.calcConfigFiles(undefined, envMapValue(job, env), job.configsRootDir, job.workspaceDir) || [];
    return { files: files.filter(Boolean).map((f) => ({ name: f.name, content: f.content, hash: f.hash })) };
  }
  if (job.type === 'ws-merge') {
    const { writer } = writerOf(job);
    return { content: writer.mergeConfigFiles(job.a, job.b) };
  }
  if (job.type === 'ws-extending') {
    const { env, writer } = writerOf(job);
    const f = writer.generateExtendingFile({
      workspaceDir: job.workspaceDir,
      configsRootDir: job.configsRootDir,
      writtenConfigFiles: job.writtenConfigFiles,
      envMapValue: envMapValue(job, env),
    });
    return { file: f ? { name: f.name, content: f.content, hash: f.hash, useAbsPaths: !!f.useAbsPaths, extendingTarget: f.extendingTarget } : null };
  }
  if (job.type === 'ws-postprocess') {
    const { env, writer } = writerOf(job);
    if (typeof writer.postProcessExtendingConfigFiles !== 'function') return { result: null };
    // legacy awaits it (the typescript writer's is async)
    return Promise.resolve(writer.postProcessExtendingConfigFiles({
      configsRootDir: job.configsRootDir,
      extendingConfigFile: job.extendingConfigFile,
      envMapValue: envMapValue(job, env),
      workspaceDir: job.workspaceDir,
      paths: job.paths,
      supportSpecificPathChange: true,
    })).then((r) => ({ result: r ?? null }));
  }
  if (job.type === 'ws-is-bit-generated') {
    const { writer } = writerOf(job);
    if (typeof writer.isBitGenerated !== 'function') return { known: false };
    return { known: true, generated: !!writer.isBitGenerated(job.filePath) };
  }
  // the env's scripts (legacy's teambit.workspace/scripts): names with their shell commands (null: a function)
  if (job.type === 'scripts') {
    const map = envScripts(job);
    return { scripts: map ? Object.entries(map).map(([name, h]) => ({ name, command: typeof h === 'function' ? null : String(h) })) : null };
  }
  if (job.type === 'script-run') return runScriptFunction(job);
  if (job.type === 'lint' || job.type === 'format') return defender(job);
  if (job.type === 'build-tasks') return buildTasks(job);
  if (job.type === 'snippet-formatter') return snippetFormatter(job);
  if (job.type === 'docs') return docs(job);
  if (job.type === 'dev-patterns') return devPatterns(job);
  if (job.type === 'load-aspects') return loadAspects(job);
  if (job.type === 'aspect-command') return aspectCommand(job);
  throw new Error(`unknown job type ${job.type}`);
}

/**
 * the workspace's configured aspects' main runtimes, as Harmony runs them when legacy loads the workspace: each
 * configured aspect's package (its main exports the aspect, its dist/*.main.runtime.js registers the runtime) is
 * required, then every aspect with a main runtime is provided, its dependencies first - a dependency without one
 * (an aspect never configured: its runtime file was never required) is undefined, as in Harmony, and Bit's own
 * aspects are stand-ins (the CLI's records the commands registered). Each provider gets its default config merged
 * with workspace.jsonc's and its slots. What the aspects print is returned, in order, with their commands.
 * job.aspects: [{id, dir, config}] in workspace.jsonc order
 */
let loadedAspects = null;
async function loadAspects(job) {
  const logs = [];
  const print = (...a) => logs.push(a.map((x) => (typeof x === 'string' ? x : require('util').inspect(x))).join(' '));
  const saved = { log: console.log, info: console.info, warn: console.warn };
  console.log = console.info = console.warn = print;
  try {
    loadedAspects = await provideAspects(job.aspects);
  } finally {
    console.log = saved.log;
    console.info = saved.info;
    console.warn = saved.warn;
  }
  const commands = loadedAspects.commands.map(({ aspect, cmd }) => ({ aspect, name: String(cmd.name || '').split(' ')[0], usage: cmd.name, description: cmd.description || '', alias: cmd.alias || '' }));
  return { logs, commands };
}

async function provideAspects(configured) {
  const commands = [];
  const noop = new Proxy(function () {}, { get: () => noop, apply: () => noop });
  // Bit's own aspects: the CLI's keeps what's registered on it, the rest do nothing
  const coreStub = (id) => {
    if (id === 'teambit.harmony/cli') {
      const cli = { register: (...cmds) => cmds.forEach((cmd) => commands.push({ aspect: current, cmd })) };
      return new Proxy(cli, { get: (t, k) => (k in t ? t[k] : noop) });
    }
    return noop;
  };
  const byAspect = new Map();
  const configOf = new Map();
  for (const a of configured) {
    const pkg = require(a.dir);
    const aspect = [pkg.default, ...Object.values(pkg)].find((v) => v && typeof v.getRuntimes === 'function' && typeof v.id === 'string');
    if (!aspect) continue;
    const dist = path.join(a.dir, 'dist');
    for (const f of fs.existsSync(dist) ? fs.readdirSync(dist).filter((f) => /\.main\.runtime\.js$/.test(f)) : []) require(path.join(dist, f));
    configOf.set(aspect, { id: a.id, config: a.config || {} });
  }
  const mainOf = (aspect) => (aspect.getRuntimes ? aspect.getRuntimes() : []).find((r) => (r.runtime && (r.runtime.name || r.runtime)) === 'main');
  let current = null;
  const provide = async (aspect, seen = new Set()) => {
    if (byAspect.has(aspect)) return byAspect.get(aspect);
    const manifest = mainOf(aspect);
    if (!manifest || seen.has(aspect)) return undefined;
    seen.add(aspect);
    const deps = [];
    for (const d of manifest.dependencies || aspect.dependencies || []) {
      if (!d) deps.push(undefined);
      else if (typeof d.id === 'string' && d.id.startsWith('teambit.')) deps.push(coreStub(d.id));
      else deps.push(await provide(d, seen));
    }
    const own = configOf.get(aspect);
    const config = Object.assign({}, manifest.defaultConfig || aspect.defaultConfig || {}, (own && own.config) || {});
    const id = (own && own.id) || aspect.id;
    const slots = (manifest.slots || aspect.slots || []).map((s) => (typeof s === 'function' ? s(() => id) : noop));
    current = id;
    const instance = manifest.provider ? await manifest.provider(deps, config, slots, noop) : new manifest(...deps);
    byAspect.set(aspect, instance);
    return instance;
  };
  for (const aspect of configOf.keys()) await provide(aspect);
  return { commands, byAspect };
}

/** a command an aspect registered on the CLI, run as legacy's CLI runs it: `report` (or `json` with --json) with
 * the positional arguments and the flags; its output and what it printed */
async function aspectCommand(job) {
  if (!loadedAspects) await loadAspects(job);
  const found = loadedAspects.commands.find(({ cmd }) => String(cmd.name || '').split(' ')[0] === job.name || cmd.alias === job.name);
  if (!found) throw new Error(`no configured aspect registers the command "${job.name}"`);
  const { cmd } = found;
  const flags = {};
  const args = [];
  // the command's options: [alias, 'name <value>' | 'name', description]
  const options = (cmd.options || []).map(([alias, spec]) => ({ alias, name: String(spec).split(' ')[0], takesValue: /[<[]/.test(String(spec)) }));
  const camel = (s) => s.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
  for (let i = 0; i < job.args.length; i++) {
    const a = job.args[i];
    const opt = a.startsWith('--') ? options.find((o) => o.name === a.slice(2).split('=')[0]) : a.startsWith('-') && a.length === 2 ? options.find((o) => o.alias === a.slice(1)) : null;
    if (!a.startsWith('-')) args.push(a);
    else if (a.includes('=')) flags[camel(a.replace(/^-+/, '').split('=')[0])] = a.split('=').slice(1).join('=');
    else if (opt && opt.takesValue) flags[camel(opt.name)] = job.args[++i];
    else flags[camel(opt ? opt.name : a.replace(/^-+/, ''))] = true;
  }
  const logs = [];
  const saved = { log: console.log, info: console.info, warn: console.warn };
  console.log = console.info = console.warn = (...a) => logs.push(a.join(' '));
  try {
    let out;
    if (flags.json && typeof cmd.json === 'function') out = JSON.stringify(await cmd.json(args, flags), null, 2);
    else if (typeof cmd.report === 'function') out = await cmd.report(args, flags);
    else if (typeof cmd.wait === 'function') out = await cmd.wait(args, flags);
    else throw new Error(`the command "${job.name}" has nothing to run`);
    const text = out && typeof out === 'object' && 'data' in out ? out.data : out;
    return { logs, output: text == null ? '' : String(text), code: (out && out.code) || 0 };
  } finally {
    console.log = saved.log;
    console.info = saved.info;
    console.warn = saved.warn;
  }
}

/**
 * the dev patterns an env defines itself, as legacy's dev-files slot asks it: the tester, compositions and docs
 * aspects call getTestsDevPatterns / getCompositionsDevPatterns / getDocsDevPatterns, computeDevPatternsFromEnv calls
 * getDevPatterns - each with the component (its main file). null for a method the env doesn't have
 */
async function devPatterns(job) {
  let env = {};
  if (job.aspectEnvDir) env = await aspectEnv(job);
  else if (!job.coreReactDir) env = envWriters(job.envId, job.envMain).env;
  const component = { mainFile: { relative: job.mainFile }, id: { toString: () => job.envId } };
  const ask = (method) => (typeof env[method] === 'function' ? env[method](component) || [] : null);
  // an aspect-based env stands on Bit's core envs, whose package.json props aren't here: unknown (null)
  const plugin = !(job.aspectEnvDir || job.coreReactDir);
  const packageJson = plugin ? packageJsonProps(env, job.envId) : null;
  // whether the env has package.json props at all (`{}` above either way): legacy's RemoveTypesTask tells them apart
  const packageJsonDefined = plugin ? typeof env.package === 'function' || typeof env.getPackageJsonProps === 'function' : null;
  // a *.bit-env's descriptor as legacy's EnvPlugin gives it (transformToLegacyEnv: `type` the env's type, else its name)
  const descriptor = plugin ? JSON.parse(JSON.stringify({ type: env.type || env.name, name: env.name, icon: env.icon, description: env.description })) : null;
  return { tests: ask('getTestsDevPatterns'), compositions: ask('getCompositionsDevPatterns'), docs: ask('getDocsDevPatterns'), env: ask('getDevPatterns'), packageJson, packageJsonDefined, descriptor, previewConfig: plugin ? previewConfig(env, job.envId) : null };
}

/** the env's preview config as legacy's preview aspect reads it (PreviewService.transform: `env.preview()(context)`'s
 * getPreviewConfig()): `{}` for an env without a preview, null when it can't be read here */
function previewConfig(env, envId) {
  if (typeof env.preview !== 'function') return {};
  try {
    const noop = new Proxy(function () {}, { get: () => noop, apply: () => noop });
    const context = new Proxy({ envId, createLogger: () => logger, getAspect: () => noop }, { get: (t, k) => (k in t ? t[k] : noop) });
    let preview = env.preview();
    if (typeof preview === 'function') preview = preview(context);
    if (!preview || typeof preview.getPreviewConfig !== 'function') return null;
    return JSON.parse(JSON.stringify(preview.getPreviewConfig() || {}));
  } catch (e) {
    return null;
  }
}

/** the env's package.json props as legacy's pkg aspect reads them (PkgService.transform: `env.package()(context)`'s
 * packageJsonProps, else an older env's own getPackageJsonProps; none: `{}`, what mergePackageJsonProps records) */
function packageJsonProps(env, envId) {
  if (typeof env.package === 'function') {
    let generator = env.package();
    if (typeof generator === 'function') generator = generator({ envId, createLogger: () => logger, getAspect: () => undefined });
    const props = generator && generator.packageJsonProps;
    return props && typeof props === 'object' ? JSON.parse(JSON.stringify(props)) : {};
  }
  if (typeof env.getPackageJsonProps === 'function') return JSON.parse(JSON.stringify(env.getPackageJsonProps() || {}));
  return {};
}

// legacy's code docs (consumer-component: each non-test file through @teambit/semantics.doc-parser, react-docgen
// else JSDoc), from the Bit runtime installed in the workspace; per file, in the order given
async function docs(job) {
  // from the runtime's own dependencies (its real path, not the workspace's hoisted copies)
  const runtime = fs.realpathSync(job.bitDir);
  const consumer = require.resolve('@teambit/legacy.consumer-component', { paths: [runtime] });
  const { parser } = require(require.resolve('@teambit/semantics.doc-parser', { paths: [path.dirname(consumer)] }));
  // older parsers always go through the docs cache: one that never has an entry parses every file
  const noCache = { getDocsFromCache: async () => null, saveDocsInCache: async () => {} };
  const results = [];
  for (const f of job.files) {
    try {
      results.push((await parser({ contents: Buffer.from(f.content, 'utf8'), relative: f.relative, path: f.path }, noCache)) || []);
    } catch {
      results.push([]);
    }
  }
  // .md/.mdx docs files as legacy's MDXDocReader reads them: compiled with MDX (v3 options), the frontmatter,
  // or null when the file doesn't compile (legacy records no doc then)
  let mdx = [];
  if (job.mdx && job.mdx.length) {
    const reader = require.resolve('@teambit/mdx/dist/mdx.doc-reader.js', { paths: [runtime] });
    const { compileSync } = require(require.resolve('@mdx-js/mdx', { paths: [path.dirname(reader)] }));
    const { mdxOptions } = require(require.resolve('@teambit/mdx.modules.mdx-v3-options', { paths: [path.dirname(reader)] }));
    mdx = job.mdx.map((content) => {
      try {
        const out = compileSync(content, mdxOptions);
        return (out.data && out.data.frontmatter) || {};
      } catch {
        return null;
      }
    });
  }
  return { results, mdx };
}

// the env's own code may print: keep the protocol stream clean
const protocol = process.stdout.write.bind(process.stdout);
process.stdout.write = process.stderr.write.bind(process.stderr);
console.log = console.info = console.warn = console.debug = (...a) => process.stderr.write(a.join(' ') + '\n');

const HEARTBEAT_MS = Number(process.env.BITX_ENV_HOST_HEARTBEAT_MS) || 5000;
const rl = readline.createInterface({ input: process.stdin });
// one job at a time, in order; a job may return a promise (async writer methods)
let queue = Promise.resolve();
rl.on('line', (line) => {
  queue = queue.then(async () => {
    let job;
    // alive while the job runs: bitx stops a host that stays silent (an env's code stuck in a loop), never one
    // whose event loop is free (the env's code awaiting its own work)
    let beat;
    try {
      job = JSON.parse(line);
      beat = setInterval(() => protocol(JSON.stringify({ alive: job.id }) + '\n'), HEARTBEAT_MS);
      const result = await run(job);
      protocol(JSON.stringify({ id: job.id, ...result }) + '\n');
    } catch (e) {
      protocol(JSON.stringify({ id: job && job.id, error: String((e && e.stack) || e) }) + '\n');
    } finally {
      clearInterval(beat);
    }
  });
});
// bitx closes the input when it has every answer it asked for: end once the jobs read are done. An env's linter or
// compiler leaves handles open (timers, watchers, workers), so waiting for the event loop to drain kept every host
// alive until bitx killed it 5 s later - on the run's critical path for the last host.
rl.on('close', () => {
  queue.then(() => process.exit(0));
});
