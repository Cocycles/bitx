// bitx generator host: component templates and workspace starters, as legacy's generator lists and runs them.
// One job as JSON on stdin, one result as JSON on stdout:
//   {"mode": "list", "runtime", "sources": [...]}                 → {"templates": [...]}
//   {"mode": "generate", "runtime", "source", "template", "components": [...]} → {"components": [...], "template": {...}}
// A source is {"kind": "core"} (the templates Bit's core aspects register, from bitx's generators runtime),
// {"kind": "core-starters"} (the workspace starters `bit new` lists), or {"kind": "env", "envId", "envMain"}
// (an env's own generators() / starters()).
'use strict';
const { createRequire } = require('module');
const path = require('path');

const logger = new Proxy({}, { get: () => () => logger });

// Bit's core aspects (`@teambit/workspace`, `@teambit/react`: no dot in the name, unlike components such as
// `@teambit/vite.vitest-tester`) that an env's code imports without declaring them - its tester, its templates: legacy
// loads envs inside Bit, which always has them. Not found from the env - a pnpm install gives each package only what
// it declares - they resolve from Bit's installed runtime (BITX_BIT_RUNTIME_NM), as the env host and the preview host
// do: for require and for ES-module imports (an env's ESM files) alike.
if (process.env.BITX_BIT_RUNTIME_NM) {
  const Module = require('module');
  const { pathToFileURL } = require('url');
  const runtimeParent = path.join(process.env.BITX_BIT_RUNTIME_NM, '..', 'package.json');
  const runtimeRequire = createRequire(runtimeParent);
  const core = /^@teambit\/[^/.]+(\/.*)?$/;
  const resolveFilename = Module._resolveFilename;
  Module._resolveFilename = function (request, parent, isMain, options) {
    try {
      return resolveFilename.call(this, request, parent, isMain, options);
    } catch (e) {
      if (e && e.code === 'MODULE_NOT_FOUND' && core.test(request)) {
        try { return runtimeRequire.resolve(request); } catch {}
      }
      throw e;
    }
  };
  const parentURL = pathToFileURL(runtimeParent).href;
  const missing = (e) => e && (e.code === 'ERR_MODULE_NOT_FOUND' || e.code === 'MODULE_NOT_FOUND');
  if (typeof Module.registerHooks === 'function') {
    // (synchronous hooks, Node 22.15+: they also reach an ES module loaded with require)
    Module.registerHooks({
      resolve(spec, ctx, next) {
        try {
          return next(spec, ctx);
        } catch (e) {
          if (missing(e) && core.test(spec)) return next(spec, { ...ctx, parentURL });
          throw e;
        }
      },
    });
  } else if (typeof Module.register === 'function') {
    const src = `const core = ${core}; export async function resolve(s, c, n) { try { return await n(s, c); } catch (e) { if (e && e.code === 'ERR_MODULE_NOT_FOUND' && core.test(s)) return n(s, { ...c, parentURL: ${JSON.stringify(parentURL)} }); throw e; } }`;
    Module.register('data:text/javascript,' + encodeURIComponent(src));
  }
}

// legacy's TemplateList / StarterList (@teambit/generator): handlers that take the env context and compute the list
class TemplateList {
  constructor(name, templates, context) {
    Object.assign(this, { name, templates, context });
  }
  compute() {
    return this.templates.map((t) => t(this.context));
  }
  static from(templates, options = {}) {
    return (context) => new TemplateList(options.name || 'template-list', templates, context);
  }
}
class StarterList {
  constructor(name, starters, context) {
    Object.assign(this, { name, starters, context });
  }
  compute() {
    return this.starters.map((s) => s(this.context));
  }
  static from(starters, options = {}) {
    return (context) => new StarterList(options.name || 'starter-list', starters, context);
  }
}

// templates and starters import what Bit itself provides at runtime: @teambit/generator's lists, and
// @teambit/config's workspace.jsonc template (legacy's own text, from the job) with comment-json
function provideBitModules(job) {
  const Module = require('module');
  const load = Module._load;
  let config;
  Module._load = function (request, parent, isMain) {
    if (request === '@teambit/generator') return { TemplateList, StarterList };
    if (request === '@teambit/config') {
      if (!config) {
        const cj = requireFrom(job.runtime, 'comment-json');
        config = {
          getWorkspaceConfigTemplateParsed: async () => cj.parse(job.workspaceTemplate || '{}'),
          stringifyWorkspaceConfig: (c) => cj.stringify(c, undefined, 2),
        };
      }
      return config;
    }
    return load.apply(this, arguments);
  };
}

function requireFrom(dir, spec) {
  return createRequire(path.join(dir, 'package.json'))(spec);
}

// legacy's TemplateList / StarterList: handlers that take the env context and compute the list
function computeList(list, context) {
  if (!list) return [];
  if (typeof list === 'function') list = list(context);
  if (list && typeof list.compute === 'function') return list.compute();
  return Array.isArray(list) ? list.map((t) => (typeof t === 'function' ? t(context) : t)) : [];
}

function context(envId) {
  return {
    envId: { toString: () => envId, toStringWithoutVersion: () => envId.split('@')[0] },
    createLogger: () => logger,
    getAspect: () => {
      throw new Error('bitx: a template needing other aspects is not supported');
    },
  };
}

// the component templates of Bit's core aspects (Bit 2.2.164's react/node/aspect/mdx .templates.js)
function coreTemplates(runtime, bitRuntime) {
  const react = requireFrom(runtime, '@bitdev/react.generators.react-templates');
  const node = requireFrom(runtime, '@bitdev/node.generators.node-templates');
  const symphony = requireFrom(runtime, '@bitdev/symphony.generators.symphony-templates');
  const mdx = requireFrom(runtime, '@teambit/mdx.generator.mdx-templates');
  const groups = [
    ['teambit.react/react', [
      react.ReactComponentTemplate.from({ env: 'bitdev.react/react-env' }),
      react.ReactViteTemplate.from({ env: 'bitdev.react/react-env' }),
      react.ReactHookTemplate.from({ env: 'bitdev.react/react-env' }),
      react.ThemeTemplate.from({ env: 'bitdev.react/react-env' }),
      react.ReactJSComponentTemplate.from({ env: 'bitdev.react/react-env' }),
      react.ReactEnvTemplate.from(),
    ]],
    ['teambit.harmony/node', [
      node.NodeModuleTemplate.from({ env: 'bitdev.node/node-env' }),
      node.GraphQLServerTemplate.from({ env: 'bitdev.node/node-env' }),
      node.EntityTemplate.from({ env: 'bitdev.node/node-env' }),
      node.ExpressAppTemplate.from({ env: 'bitdev.node/node-env' }),
      node.BitAppTemplate.from({ env: 'bitdev.node/node-env' }),
      node.PlatformTemplate.from({ env: 'bitdev.node/node-env' }),
      node.NodeAppTemplate.from({ env: 'bitdev.node/node-env' }),
      node.NodeEnvTemplate.from({}),
    ]],
    ['teambit.harmony/aspect', symphony.SymphonyTemplates({ symphonyEnvId: 'bitdev.symphony/envs/symphony-env' })],
    ['teambit.mdx/mdx', [mdx.MdxComponentTemplate.from({ env: 'teambit.mdx/mdx-env' }), mdx.MdxEnvTemplate.from({})]],
  ];
  // the generator's own (hidden) component-generator template, from Bit's runtime when it's installed
  if (bitRuntime) {
    const { componentGeneratorTemplate } = requireFrom(bitRuntime, '@teambit/generator/dist/templates/component-generator/index.js');
    groups.unshift(['teambit.generator/generator', [componentGeneratorTemplate]]);
  }
  return groups.flatMap(([aspectId, list]) =>
    computeList(Array.isArray(list) ? list : list, context(aspectId)).map((template) => ({ aspectId, template })),
  );
}

// the workspace starters Bit's core aspects register (`bit new`), in legacy's order: the generator's own
// basic one, then React, Node, Aspect (Bit 2.2.164's react/node/aspect .starters.js)
function coreStarters(runtime) {
  const via = path.dirname(createRequire(path.join(runtime, 'package.json')).resolve('@bitdev/react.generators.react-starters/package.json'));
  const react = requireFrom(runtime, '@bitdev/react.generators.react-starters');
  const node = requireFrom(runtime, '@bitdev/node.generators.node-starters');
  const symphony = requireFrom(runtime, '@bitdev/symphony.generators.symphony-starters');
  const groups = [
    ['teambit.generator/generator', [() => basicStarter(runtime, via)]],
    ['teambit.react/react', [react.ReactWorkspaceStarter.from({ env: 'bitdev.react/react-env' })]],
    ['teambit.harmony/node', [node.NodeWorkspaceStarter.from({ env: 'bitdev.node/node-env' })]],
    ['teambit.harmony/aspect', [symphony.HarmonyWorkspaceStarter.from({ env: 'bitdev.symphony/symphony-env' })]],
  ];
  return groups.flatMap(([aspectId, list]) => computeList(list, context(aspectId)).map((template) => ({ aspectId, template })));
}

// @teambit/generator's BasicWorkspaceStarter (templates/basic)
function basicStarter(runtime, via) {
  return {
    name: 'basic',
    description: 'a basic workspace',
    generateFiles: async ({ name, defaultScope }) => {
      const { getWorkspaceConfigTemplateParsed, stringifyWorkspaceConfig } = require('@teambit/config');
      const config = await getWorkspaceConfigTemplateParsed();
      const pm = config['teambit.dependencies/dependency-resolver'];
      config['teambit.workspace/workspace'].name = name;
      config['teambit.workspace/workspace'].defaultScope = defaultScope || 'org.scope';
      config['teambit.dependencies/dependency-resolver'] = { ...pm, policy: { dependencies: { '@types/node': '22.10.5', '@types/jest': '29.5.4' } } };
      const { gitIgnoreTemplate } = requireFrom(via, '@teambit/git.modules.git-ignore');
      return [
        { relativePath: 'workspace.jsonc', content: stringifyWorkspaceConfig(config) },
        { relativePath: '.gitignore', content: gitIgnoreTemplate() },
        { relativePath: 'package.json', content: '{\n  "type": "module"\n}\n' },
      ];
    },
  };
}

function loadEnv(envMain) {
  const mod = require(envMain);
  let env = mod && mod.__esModule && mod.default ? mod.default : mod.default || mod;
  if (typeof env === 'function') env = new env();
  return env;
}

function envTemplates(src, starters) {
  const env = loadEnv(src.envMain);
  const fn = starters ? env.starters : env.generators;
  if (typeof fn !== 'function') return [];
  return computeList(fn.call(env), context(src.envId)).map((template) => ({
    aspectId: src.envId.split('@')[0],
    titlePrefix: env.name,
    envId: src.envId,
    template,
  }));
}

function templatesOf(job, src) {
  if (src.kind === 'core') return coreTemplates(job.runtime, job.bitRuntime);
  if (src.kind === 'core-starters') return coreStarters(job.runtime);
  return envTemplates(src, src.starters);
}

// legacy findTemplateByAspectIdAndName: the aspect asked for, with or without a version, as the template's aspect is
// listed (an env's id without its version)
function aspectMatches(id, aspect) {
  const noVersion = (s) => String(s).split('@')[0];
  return !aspect || id === aspect || noVersion(id) === noVersion(aspect);
}

function describe(t) {
  return {
    aspectId: t.aspectId,
    titlePrefix: t.titlePrefix,
    name: t.template.name,
    description: t.template.description,
    hidden: Boolean(t.template.hidden),
    env: t.template.env,
    envId: t.envId,
    // legacy spreads an env's template object (templates --json has the key when it's set); core templates go
    // through getTemplateDescriptor, which leaves it out
    installMissingDependencies: t.envId ? t.template.installMissingDependencies : undefined,
  };
}

async function generate(job) {
  const found = templatesOf(job, job.source).filter((t) => t.template.name === job.template && aspectMatches(t.aspectId, job.aspect));
  if (!found.length) throw new Error(`template "${job.template}" was not found`);
  const { template, aspectId } = found[0];
  if (typeof template.promptOptions === 'function' && (template.promptOptions() || []).length) {
    throw new Error(`template "${job.template}" asks questions while generating, which bitx doesn't support yet`);
  }
  const camelcase = requireFrom(job.runtime, 'camelcase');
  const { ComponentID } = requireFrom(job.runtime, '@teambit/component-id');
  const aspect = ComponentID.fromString(aspectId);
  const envId = job.envId ? ComponentID.fromString(job.envId) : undefined;
  const components = [];
  for (const c of job.components) {
    const componentId = ComponentID.fromObject({ name: c.name }, c.scope);
    const name = componentId.name;
    const files = await template.generateFiles({
      name,
      namePascalCase: camelcase(name, { pascalCase: true }),
      nameCamelCase: camelcase(name),
      componentId,
      aspectId: aspect,
      envId,
      promptResults: undefined,
    });
    let config = template.config;
    if (typeof config === 'function') config = config.call(template, { aspectId });
    components.push({
      files: (files || []).map((f) => ({ relativePath: f.relativePath, content: f.content, isMain: Boolean(f.isMain) })),
      config: config || null,
    });
  }
  return {
    components,
    template: {
      aspectId,
      env: template.env || null,
      isEnv: Boolean(template.isEnv),
      isApp: Boolean(template.isApp),
      dependencies: template.dependencies || [],
      installMissingDependencies: Boolean(template.installMissingDependencies),
    },
  };
}

// `bit new`: the starter's files and the components it forks, imports and creates (legacy WorkspaceGenerator)
async function starter(job) {
  const found = templatesOf(job, job.source).filter((t) => t.template.name === job.template && aspectMatches(t.aspectId, job.aspect));
  if (!found.length) throw new Error(`template "${job.template}" was not found`);
  const { template } = found[0];
  // legacy's workspace context: the env's component when the starter is an env's (its starters read its id)
  let aspectComponent;
  if (job.source.kind === 'env') {
    const { ComponentID } = requireFrom(job.runtime, '@teambit/component-id');
    aspectComponent = { id: ComponentID.fromString(job.source.componentId || job.source.envId) };
  }
  const ctx = { name: job.name, defaultScope: job.defaultScope, empty: Boolean(job.empty), aspectComponent, template, skipGit: Boolean(job.skipGit) };
  const files = await template.generateFiles(ctx);
  const list = (f) => (typeof template[f] === 'function' ? template[f](ctx) || [] : []);
  return {
    files: files.map((f) => ({ relativePath: f.relativePath, content: f.content })),
    fork: job.empty ? [] : list('importComponents').length ? list('importComponents') : list('fork'),
    import: job.empty ? [] : list('import'),
    create: job.empty ? [] : list('create'),
    appName: template.appName || null,
  };
}

// the templates' own code may print: keep stdout for the result
const out = process.stdout.write.bind(process.stdout);
process.stdout.write = process.stderr.write.bind(process.stderr);
console.log = console.info = console.warn = console.debug = (...a) => process.stderr.write(a.join(' ') + '\n');

let input = '';
process.stdin.on('data', (d) => (input += d));
process.stdin.on('end', async () => {
  try {
    const job = JSON.parse(input);
    provideBitModules(job);
    let result;
    if (job.mode === 'list') {
      result = { templates: job.sources.flatMap((s) => templatesOf(job, s).map(describe)) };
    } else if (job.mode === 'starter') {
      result = await starter(job);
    } else if (job.mode === 'generate') {
      result = await generate(job);
    } else {
      throw new Error(`unknown mode ${job.mode}`);
    }
    out(JSON.stringify(result));
  } catch (e) {
    out(JSON.stringify({ error: String((e && e.message) || e) }));
    process.exitCode = 1;
  }
});
