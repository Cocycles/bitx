// bitx's guard on Bit's dependencies cache, appended to every script that loads Bit's runtime on a workspace (bitx run,
// env get, the build pipeline host, the env data probes): guardDependenciesCache(<bit package dir>) before loadBit.
// fetchMissingSources(<bit package dir>) before loadBit: a local Version's missing files fetched as Bit loads it (ModelComponent.toConsumerComponent).
// Also what those scripts and the env host share for old aspect envs: shimBabelCreateTask() before loadBit, and the
// Babel plugin and preset names such an env passes (`resolveBabelName`, `withEnvBabelNames`), and
// tolerateChownRefusal() first, for a sandbox that runs as root but may not chown.
/**
 * Bit's dependencies cache (`.bit/cache/components/deps`) is kept per workspace, not per Bit version: any Bit that
 * loads the workspace writes it, splitting each component's imports between its own core aspects and component
 * dependencies. Another version's core aspects differ: Bit 2.3 (bvm's, run in the workspace by an IDE) no longer has
 * teambit.dependencies/yarn, so it recorded an aspect's `@teambit/yarn` import as a component dependency, at the
 * version bitx's runtime links. Bit trusts an entry until a component file or node_modules changes. So the next `bitx
 * run` put yarn and its own dependencies in the app's aspects graph (8 aspects became 76). It loaded
 * @teambit/dependency-resolver from the workspace and required its *.main.runtime.spec.js ("describe is not
 * defined"). That load gave the core aspect a versioned id, so linking core aspects into the aspect capsules failed
 * ("unable to find component@1.0.1241"). Only `bitx install` fixed it, because it changes node_modules.
 * An entry that doesn't match this runtime's core aspects is recomputed, and Bit writes it again. That is an entry
 * listing one of them (its package) as a component dependency, or one naming a core aspect this runtime doesn't have.
 * An entry for a core aspect itself is kept: Bit records its dependencies on the other core aspects as components (in
 * Bit's own workspace).
 */
function guardDependenciesCache(bitDir) {
  const path = require('path');
  const Module = require('module');
  let core;
  const coreIds = () => {
    if (core === undefined) {
      try {
        const ids = require(path.join(bitDir, 'dist', 'manifests.js')).getAllCoreAspectsIds();
        core = Array.isArray(ids) && ids.length ? new Set(ids) : null;
      } catch {
        core = null;
      }
    }
    return core;
  };
  const stale = (idStr, data) => {
    const ids = coreIds();
    if (!ids || ids.has(String(idStr).split('@')[0])) return false;
    let deps;
    try { deps = JSON.parse(data); } catch { return false; }
    const all = (deps && deps.allDependencies) || {};
    // (a core aspect's package, `@teambit/<name>`: an old component of the same id published under another package
    // name, `@teambit/scope.objects` for teambit.scope/objects, is a component dependency)
    const coreAsComponent = ['dependencies', 'devDependencies', 'peerDependencies'].some((kind) =>
      (all[kind] || []).some(
        (d) => d && d.id && ids.has(`${d.id.scope}/${d.id.name}`) && (!d.packageName || d.packageName === `@teambit/${String(d.id.name).split('/').join('.')}`)
      )
    );
    const unknownCore = ((deps && deps.coreAspects) || []).some((id) => !ids.has(String(id).split('@')[0]));
    return coreAsComponent || unknownCore;
  };
  const guarded = new WeakSet();
  const guard = (mod) => {
    const proto = mod && mod.FsCache && mod.FsCache.prototype;
    if (!proto || guarded.has(proto) || typeof proto.getDependenciesDataFromCache !== 'function') return;
    guarded.add(proto);
    const get = proto.getDependenciesDataFromCache;
    proto.getDependenciesDataFromCache = async function (idStr) {
      const cached = await get.call(this, idStr);
      return cached && stale(idStr, cached.data) ? null : cached;
    };
  };
  const load = Module._load;
  Module._load = function (request) {
    const exported = load.apply(this, arguments);
    if (request === '@teambit/workspace.modules.fs-cache') guard(exported);
    return exported;
  };
}

/**
 * The env data probes, offline (bitx found the registries unreachable: BITX_PROBE_OFFLINE=1): a capsule Bit would
 * have to install - an env (or its dependency, or an env it composes) loaded from a scope capsule that isn't there
 * yet, or never got its packages - is refused, named, instead: offline that install never ends (the probe waited, at
 * 0% CPU). Capsules already installed (Bit's isolator skips them: their package.json is there) load as always, so an
 * env whose capsules were built before loads offline too. The refusal is an error inside Bit's own loading of the
 * aspects (it reports it as the env not loading), for the env that needs the install only; bitx then sees that env
 * as unavailable, never as an answer.
 */
function refuseScopeCapsulesOffline(bitDir) {
  if (process.env.BITX_PROBE_OFFLINE !== '1') return;
  try {
    const m = require(require.resolve('@teambit/isolator/dist/isolator.main.runtime.js', { paths: [bitDir] }));
    const Isolator = m.IsolatorMain || m.default;
    const original = Isolator && Isolator.prototype.installInCapsules;
    if (typeof original !== 'function') return;
    // (called with the capsules that need their packages - nested installs: one at a time; otherwise the whole list,
    // installed ones too: those without node_modules are the ones that need the registry)
    Isolator.prototype.installInCapsules = async function (capsulesDir, capsuleList, ...rest) {
      const fs = require('fs');
      const path = require('path');
      const all = Array.from(capsuleList || []);
      const installed = (c) => Boolean(c && c.path && fs.existsSync(path.join(c.path, 'node_modules')));
      const missing = all.filter((c) => !installed(c));
      if (all.length) {
        const named = (missing.length ? missing : all).map((c) => (c && c.component && c.component.id ? c.component.id.toString() : String((c && c.path) || '')));
        // the isolator wrote their package.json before asking for the install: removed, so the next run (online)
        // doesn't take them for installed capsules and fail requiring them
        for (const c of missing) {
          try { fs.rmSync(path.join(c.path, 'package.json'), { force: true }); } catch {}
        }
        const why = `offline: ${named.join(', ')} would be loaded from a scope capsule not installed yet, which installs its packages from the registry`;
        (global.__bitxOfflineRefusals = global.__bitxOfflineRefusals || []).push(why);
        throw new Error(why);
      }
      return original.call(this, capsulesDir, capsuleList, ...rest);
    };
  } catch {}
}

/**
 * A Version in the local scope whose files (Source objects) aren't there: Bit loads a component's files with its
 * Version and, the Version being local, fetches nothing - "failed loading file … The Source object is missing from the
 * local scope", and the command fails (an env bitx 0.1.0-beta.5 moved to its latest wrote its Version alone; every
 * `bitx run` of an app on that env failed). bitx fetches the files of the versions it knows Bit will load before it
 * starts the runtime (version_sources.rs); this is the fallback for any other. Every load of a component's files from
 * a Version goes through @teambit/objects' ModelComponent.toConsumerComponent (legacy Scope.getConsumerComponent,
 * ScopeComponentLoader.createStateFromVersion, the aspect loader's scope.getMany, checkout, component-compare), so
 * that's where it's caught. The files missing are fetched from the component's scope with the importer of the legacy
 * scope whose repository it was given (ScopeComponentsImporter, one per scope), once per component version, and the
 * load is tried again once. Before loadBit; any other error is Bit's as it was.
 * (Resolved from Bit's own package: a package's `package.json` isn't resolvable when its `exports` don't list it,
 * as @teambit/scope's don't - the hook that asked for it was never installed.)
 */
function fetchMissingSources(bitDir) {
  const path = require('path');
  const resolveFrom = (request, from) => {
    for (const base of from) {
      try {
        return require.resolve(request, { paths: [base] });
      } catch {}
    }
    return undefined;
  };
  let ModelComponent;
  let ScopeComponentsImporter;
  try {
    const scopeMain = resolveFrom('@teambit/scope', [bitDir]);
    const legacyScopeMain = resolveFrom('@teambit/legacy.scope', [scopeMain && path.dirname(scopeMain), bitDir].filter(Boolean));
    const objectsMain = resolveFrom('@teambit/objects', [legacyScopeMain && path.dirname(legacyScopeMain), scopeMain && path.dirname(scopeMain), bitDir].filter(Boolean));
    if (!objectsMain) return;
    ModelComponent = require(objectsMain).ModelComponent;
    if (legacyScopeMain) ScopeComponentsImporter = require(legacyScopeMain).ScopeComponentsImporter;
  } catch {
    return;
  }
  const proto = ModelComponent && ModelComponent.prototype;
  if (!proto || typeof proto.toConsumerComponent !== 'function' || proto.__bitxFetchesMissingSources) return;
  proto.__bitxFetchesMissingSources = true;
  // component version → the promise of whether its missing files came: one fetch per version, however many loads of
  // it fail at once (the aspect loader loads in parallel)
  const fetches = new Map();
  const missingSources = (err) => /The Source object is missing from the local scope/.test(String((err && err.message) || ''));
  // the legacy scope's importer whose repository is `repo` (each legacy Scope makes one, ScopeComponentsImporter
  // .getInstance, which keeps it per scope name)
  const importerOf = (repo) => {
    const all = Object.values((ScopeComponentsImporter && ScopeComponentsImporter.instancePerScope) || {}).filter((i) => i && typeof i.importManyObjects === 'function');
    return all.find((i) => i.repo === repo || (i.scope && i.scope.objects === repo)) || (all.length === 1 ? all[0] : undefined);
  };
  // the workspace's lane (its scope and id), when it's on one: where a lane snap's files are when its component's
  // scope doesn't have them
  const laneOf = (importer) => {
    try {
      const lane = importer.scope && typeof importer.scope.getCurrentLaneId === 'function' ? importer.scope.getCurrentLaneId() : undefined;
      return lane && lane.scope && !(typeof lane.isDefault === 'function' && lane.isDefault()) ? lane : undefined;
    } catch {
      return undefined;
    }
  };
  const missingOf = async (model, versionStr, repo) => {
    const version = await model.toComponentVersion(versionStr).getVersion(repo);
    const missing = [];
    for (const f of (version && version.files) || []) {
      if (f && f.file && !(await repo.has(f.file))) missing.push(f.file.toString());
    }
    return missing;
  };
  // whether the files of `model`'s `versionStr` missing locally came: fetched from the component's scope, then the
  // lane's
  const fetchSources = async (model, versionStr, repo, key) => {
    try {
      const importer = importerOf(repo);
      if (!importer) return false;
      let missing = await missingOf(model, versionStr, repo);
      const remote = model.scope;
      if (!missing.length || !remote) return false;
      process.stderr.write(`bitx: ${key}: ${missing.length} of its files missing from the local scope, fetching them from ${remote}\n`);
      try {
        await importer.importManyObjects({ [remote]: missing }, `${key}'s files, missing from the local scope`);
      } catch (e) {
        process.stderr.write(`bitx: ${remote} didn't return ${key}'s files: ${(e && e.message) || e}\n`);
      }
      missing = await missingOf(model, versionStr, repo);
      const lane = missing.length ? laneOf(importer) : undefined;
      if (lane && lane.scope !== remote) {
        process.stderr.write(`bitx: ${key}: fetching its ${missing.length} missing files from lane ${lane.toString()}\n`);
        try {
          await importer.importManyObjects({ [lane.scope]: missing }, `${key}'s files, missing from the local scope`);
        } catch (e) {
          process.stderr.write(`bitx: ${lane.scope} didn't return ${key}'s files: ${(e && e.message) || e}\n`);
        }
        missing = await missingOf(model, versionStr, repo);
      }
      return !missing.length;
    } catch (e) {
      process.stderr.write(`bitx: fetching ${key}'s missing files failed: ${(e && e.message) || e}\n`);
      return false;
    }
  };
  const original = proto.toConsumerComponent;
  proto.toConsumerComponent = async function (versionStr, scopeName, repository) {
    try {
      return await original.apply(this, arguments);
    } catch (err) {
      if (!missingSources(err) || !repository) throw err;
      const key = `${this.id()}@${versionStr}`;
      if (!fetches.has(key)) fetches.set(key, fetchSources(this, versionStr, repository, key));
      if (!(await fetches.get(key))) throw err;
      return original.apply(this, arguments);
    }
  };
}

/**
 * A chown the system refuses (EPERM, EINVAL, ENOSYS) taken as done. Bit writes an object over an existing one keeping
 * its owner: write-file-atomic (legacy.utils' writeFile) and Repository.writeObjectFile chown the temp file to the
 * existing file's uid and gid. Both ignore a refusal only when the process isn't root, as graceful-fs's chownFix does:
 * a root process is expected to be able to chown. A sandbox that runs as root without CAP_CHOWN (a container with the
 * capability dropped, a user namespace, a seccomp filter on chown) refuses it, and the write failed, so `bitx run`
 * failed writing objects. The file keeps the owner it was written with, which is what a non-root user gets. Any other
 * error is thrown as it was. Patched: `fs` (its callback, Sync and promises chown, fchown, lchown) before anything
 * copies them, and the graceful-fs and fs-extra this process already loaded (they copy fs's methods when they load).
 */
function tolerateChownRefusal() {
  const fs = require('fs');
  const Module = require('module');
  const WRAPPED = Symbol.for('bitx.tolerateChownRefusal');
  const refused = (err) => Boolean(err) && (err.code === 'EPERM' || err.code === 'EINVAL' || err.code === 'ENOSYS');
  const mark = (fn) => {
    Object.defineProperty(fn, WRAPPED, { value: true });
    return fn;
  };
  // (a callback last, or none: fs-extra's universalified methods return a promise then)
  const callbackStyle = (original) =>
    mark(function (...args) {
      const cb = args[args.length - 1];
      if (typeof cb === 'function') {
        args[args.length - 1] = function (err, ...rest) {
          return cb.call(this, refused(err) ? null : err, ...rest);
        };
        return original.apply(this, args);
      }
      const out = original.apply(this, args);
      return out && typeof out.then === 'function' ? out.catch((err) => { if (!refused(err)) throw err; }) : out;
    });
  const syncStyle = (original) =>
    mark(function (...args) {
      try {
        return original.apply(this, args);
      } catch (err) {
        if (!refused(err)) throw err;
      }
    });
  const promiseStyle = (original) =>
    mark(function (...args) {
      return original.apply(this, args).catch((err) => { if (!refused(err)) throw err; });
    });
  const patch = (target, promises) => {
    if (!target || (typeof target !== 'object' && typeof target !== 'function')) return;
    for (const name of ['chown', 'fchown', 'lchown']) {
      const keys = promises ? [[name, promiseStyle]] : [[name, callbackStyle], [`${name}Sync`, syncStyle]];
      for (const [key, wrap] of keys) {
        const original = target[key];
        if (typeof original !== 'function' || original[WRAPPED]) continue;
        try {
          target[key] = wrap(original);
        } catch {}
      }
    }
  };
  patch(fs, false);
  patch(fs.promises, true);
  // (graceful-fs and fs-extra loaded before this: their own copies)
  const copies = /[\\/]node_modules[\\/](graceful-fs[\\/]graceful-fs|fs-extra[\\/]lib[\\/](index|fs[\\/]index))\.js$/;
  for (const [file, mod] of Object.entries(Module._cache || {})) {
    if (mod && copies.test(file)) patch(mod.exports, false);
  }
}

/**
 * Old aspect envs (a `*.main.runtime.js` provider, from before env classes) ask the compiler BabelMain creates for its
 * build task: `react.overrideCompilerTasks([babelCompiler.createTask()])`. Bit's compilers no longer have createTask
 * (Bit 2.2.164's BabelCompiler doesn't), so the provider threw and the env never loaded: its components fell back to
 * teambit.harmony/node (legacy's NonLoadedEnv), compiled and tested as Node TypeScript. The compiler gets the method
 * back as what it did: CompilerMain's createTask(name, compiler), which Bit still has. Every BabelMain this process
 * loads is patched, before loadBit creates any.
 */
function shimBabelCreateTask() {
  const Module = require('module');
  const patched = new WeakSet();
  const patch = (BabelMain) => {
    const proto = BabelMain && BabelMain.prototype;
    if (!proto || patched.has(proto) || typeof proto.createCompiler !== 'function') return;
    patched.add(proto);
    const createCompiler = proto.createCompiler;
    proto.createCompiler = function (...args) {
      const compiler = createCompiler.apply(this, args);
      const compilerMain = this.compiler;
      if (compiler && typeof compiler === 'object' && typeof compiler.createTask !== 'function' && compilerMain && typeof compilerMain.createTask === 'function') {
        // (not enumerable: nothing that lists the compiler's own fields sees it)
        Object.defineProperty(compiler, 'createTask', { value: (name = 'BabelCompiler') => compilerMain.createTask(name, compiler), configurable: true, writable: true });
      }
      return compiler;
    };
  };
  const load = Module._load;
  Module._load = function (request) {
    const exported = load.apply(this, arguments);
    // (`@teambit/babel`'s babel.main.runtime.js, which the aspect loader requires by its path)
    if (typeof request === 'string' && request.includes('babel')) {
      let BabelMain;
      try {
        BabelMain = exported && exported.BabelMain;
      } catch {}
      if (typeof BabelMain === 'function') patch(BabelMain);
    }
    return exported;
  };
}

/**
 * The file Babel loads for a plugin or preset named `name` (`type`: `plugin` or `preset`) in options whose dirname
 * is `from` (the dir Bit runs in, for the options a compiler passes it), resolved as Babel does: a path as it is,
 * else its standardized name only (Babel's standardizeName: `x` → `babel-plugin-x`, `@babel/x` → `@babel/plugin-x`,
 * `@scope/x` → `@scope/babel-plugin-x`, `@scope` → `@scope/babel-plugin`, `module:x` → `x`; a name with a path in it,
 * `styled-jsx/babel`, as it is). Undefined when it doesn't resolve.
 */
function resolveBabelName(name, type, from) {
  const fs = require('fs');
  const path = require('path');
  let id;
  if (path.isAbsolute(name) || /^\.\.?([\\/]|$)/.test(name)) id = path.resolve(from, name);
  else {
    const preset = type === 'preset';
    id = name
      .replace(preset ? /^(?!@|module:|[^/]+\/|babel-preset-)/ : /^(?!@|module:|[^/]+\/|babel-plugin-)/, `babel-${type}-`)
      .replace(preset ? /^(@babel\/)(?!preset-|[^/]+\/)/ : /^(@babel\/)(?!plugin-|[^/]+\/)/, `$1${type}-`)
      .replace(preset ? /^(@(?!babel\/)[^/]+\/)(?![^/]*babel-preset(?:-|\/|$)|[^/]+\/)/ : /^(@(?!babel\/)[^/]+\/)(?![^/]*babel-plugin(?:-|\/|$)|[^/]+\/)/, `$1babel-${type}-`)
      .replace(/^(@(?!babel$)[^/]+)$/, `$1/babel-${type}`)
      .replace(/^module:/, '');
  }
  try {
    return fs.realpathSync(require.resolve(id, { paths: [from] }));
  } catch {
    return undefined;
  }
}

/**
 * Where an env's Babel names resolve when Babel can't find them from the dir it runs in: the env package's own dir
 * (`envDir`, its real one: in a pnpm install, the virtual store's copy, beside its dependencies), then pnpm's hidden
 * hoist (the `.pnpm/node_modules` of the store the env is in, and the workspace's).
 */
function envBabelNameDirs(envDir) {
  const fs = require('fs');
  const path = require('path');
  const dirs = [];
  if (envDir) {
    let real = envDir;
    try {
      real = fs.realpathSync(envDir);
    } catch {}
    dirs.push(real);
    const parts = real.split(path.sep);
    const store = parts.lastIndexOf('.pnpm');
    if (store > 0) dirs.push(path.join(parts.slice(0, store + 1).join(path.sep), 'node_modules'));
  }
  dirs.push(path.join(process.cwd(), 'node_modules', '.pnpm', 'node_modules'));
  return [...new Set(dirs)].filter((d) => fs.existsSync(d));
}

/**
 * An old env's Babel options (`options`, an object it passes `babel.createCompiler({ babelTransformOptions })`, or its
 * config file's) with each plugin and preset name that doesn't resolve from the dir Babel runs in (`from`) replaced by
 * the file it resolves to from the env's package (`envBabelNameDirs`): Babel resolves an options object's names from
 * its cwd, the workspace root, where an env's own dependencies (its presets, `styled-jsx/babel`) aren't - Bit used to
 * hoist them there. Names that resolve today stay as they are (their output and the task cache's key don't change);
 * one that doesn't resolve anywhere too, for Babel to report. The same object when nothing changes; else a copy (the
 * env's object, a config file `require` caches, isn't changed). Its `env` sections and `overrides` too.
 */
function withEnvBabelNames(options, envDir, from = process.cwd()) {
  if (!options || typeof options !== 'object' || Array.isArray(options)) return options;
  let dirs;
  let changed = false;
  const fix = (list, type) => {
    if (!Array.isArray(list)) return list;
    return list.map((p) => {
      const name = Array.isArray(p) ? p[0] : p;
      if (typeof name !== 'string' || resolveBabelName(name, type, from)) return p;
      if (dirs === undefined) dirs = envBabelNameDirs(envDir);
      for (const d of dirs) {
        const file = resolveBabelName(name, type, d);
        if (!file) continue;
        changed = true;
        return Array.isArray(p) ? [file, ...p.slice(1)] : file;
      }
      return p;
    });
  };
  const out = { ...options };
  if (options.presets !== undefined) out.presets = fix(options.presets, 'preset');
  if (options.plugins !== undefined) out.plugins = fix(options.plugins, 'plugin');
  if (options.env && typeof options.env === 'object') {
    out.env = {};
    for (const [k, v] of Object.entries(options.env)) {
      out.env[k] = withEnvBabelNames(v, envDir, from);
      if (out.env[k] !== v) changed = true;
    }
  }
  if (Array.isArray(options.overrides)) {
    out.overrides = options.overrides.map((o) => {
      const fixed = withEnvBabelNames(o, envDir, from);
      if (fixed !== o) changed = true;
      return fixed;
    });
  }
  return changed ? out : options;
}
