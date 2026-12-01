// bitx start's preview host: an env's own preview (its dev server), run from its package without Bit's runtime.
// argv: <mode probe|serve|build> <workspace root> <job json file>
//   probe: [{ id, dir }] → one JSON line per env: { id, devEnvId, mounter, docsTemplate, hostDependencies, previewConfig } | { id, error }
//   serve: { id, related, dir, entry, port, hostDependencies } → JSON lines { event: listening|compiling|done, … }
// What the env's code reaches for is what Bit's ServiceHandlerContext gives it: envId, createLogger,
// getAspect(workspace | pubsub).

const fs = require('fs');
const path = require('path');

const [mode, wsRoot, jobFile] = process.argv.slice(2);
const out = (o) => process.stdout.write(JSON.stringify(o) + '\n');

// Env dev servers reach into two Bit aspect packages they don't declare: @teambit/logger (a Logger) and
// @teambit/webpack (WebpackBitReporterPlugin, reporting compiles to Bit's pubsub). Small stand-ins answer
// both, and the reporter tells bitx directly.
const Module = require('module');
// Bit's core aspects (`@teambit/typescript`, `@teambit/builder`: no dot in the name, unlike components such as
// `@teambit/compilation.babel-compiler`) that an env's code imports without declaring them: legacy runs env code
// inside Bit, which always has them. Not found from the env - a pnpm install gives each package only what it declares
// - they resolve from Bit's installed runtime (BITX_BIT_RUNTIME_NM), as the env host does (env_host.js): for require
// and for ES-module imports (an env's ESM *.bit-env.js) alike.
if (process.env.BITX_BIT_RUNTIME_NM) {
  const { pathToFileURL } = require('url');
  const runtimeParent = path.join(process.env.BITX_BIT_RUNTIME_NM, '..', 'package.json');
  const runtimeRequire = Module.createRequire(runtimeParent);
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
class Logger {
  constructor(name) {
    this.name = name;
  }
  log(...a) {
    process.stderr.write(`[${this.name}] ${a.map(String).join(' ')}\n`);
  }
  info(...a) { this.log(...a); }
  warn(...a) { this.log(...a); }
  error(...a) { this.log(...a); }
  console(...a) { this.log(...a); }
  consoleSuccess(...a) { this.log(...a); }
  consoleFailure(...a) { this.log(...a); }
  consoleWarning(...a) { this.log(...a); }
  debug() {}
  trace() {}
  setStatusLine() {}
  clearStatusLine() {}
}
/**
 * MDX v3 reads a code block's meta (```jsx live=true) as JSX attributes, and reports a bad one at the meta's own
 * position ("file.docs.mdx:1:11 … before attribute value"), not the file's: the line to fix, and how.
 */
function mdxHint(e, context) {
  const msg = String(e.message || e);
  if (!/\.mdx?:1:\d+:.*attribute (value|name)/.test(msg)) return msg;
  const id = String(e.moduleIdentifier || e.moduleName || '').split('!').pop();
  const file = id && (path.isAbsolute(id) ? id : path.join(context || process.cwd(), id));
  let lines;
  try {
    lines = fs.readFileSync(file, 'utf8').split('\n');
  } catch (_) {
    return msg;
  }
  const at = lines.findIndex((l) => /^\s*(```|~~~)\S*\s+.*[A-Za-z-]+=[^"'{\s]/.test(l));
  if (at < 0) return msg;
  return `${msg}\n  → ${path.basename(file)} line ${at + 1}: ${lines[at].trim()}\n    code-block attributes are read as JSX: quote the value (live="true") or drop it (live)`;
}
class WebpackBitReporterPlugin {
  apply(compiler) {
    compiler.hooks.invalid.tap('bitx', () => out({ event: 'compiling' }));
    compiler.hooks.done.tap('bitx', (stats) => {
      const info = stats.toJson({ all: false, errors: true, warnings: true, moduleTrace: false });
      const context = compiler.context;
      const messages = (info.errors || []).map((e) => mdxHint(e, context));
      // every error, in full, to the log (the terminal shows the first)
      for (const m of messages) process.stderr.write(`[compile error] ${m}\n\n`);
      out({ event: 'done', ms: stats.endTime - stats.startTime, errors: messages.length, warnings: (info.warnings || []).length, message: messages[0] ? messages[0].slice(0, 400) : undefined });
    });
  }
}
const stand_ins = {
  '@teambit/logger': { Logger, LoggerAspect: { id: 'teambit.harmony/logger' } },
  '@teambit/webpack': { WebpackBitReporterPlugin, WebpackAspect: { id: 'teambit.webpack/webpack' } },
};
// Previews hot-update a changed component in place: React Refresh needs each component module on its own, so
// module concatenation (some envs' preview configs turn it on, for build speed) is off for dev servers.
// React Refresh for every local component: some envs' configs refresh only ES-module packages ("type":
// "module"), so a CommonJS component's change reloaded the page instead of updating in place
function refreshAllLocal(rules) {
  for (const r of rules || []) {
    if (!r || typeof r !== 'object') continue;
    if (Array.isArray(r.oneOf)) refreshAllLocal(r.oneOf);
    if (Array.isArray(r.rules)) refreshAllLocal(r.rules);
    const d = r.descriptionData;
    const uses = JSON.stringify(r.use || r.loader || '');
    if (d && d._bit_local && d.type === 'module' && /react-refresh/.test(uses)) delete d.type;
  }
}

// rspack's persistent cache for a dev server, per env (node_modules/.cache/bitx/rspack/<env>): a restart's first
// build reads the modules unchanged since the last one instead of building them all again - most of a preview's
// wait. Its own when the env's config sets one; BITX_PREVIEW_CACHE=0 turns it off.
// webpack envs (the mdx env) get webpack's filesystem cache the same way (node_modules/.cache/bitx/webpack/<env>):
// their first build otherwise takes most of a minute on every start.
function persistentCache(c, i, rspack) {
  if (process.env.BITX_PREVIEW_CACHE === '0') return;
  // (turned off, or the env's own - a webpack env asking for its in-memory cache, webpack's default, gets this one)
  if (c.cache === false || (c.cache && typeof c.cache === 'object' && (rspack || c.cache.type !== 'memory'))) return;
  const id = String(job.id || 'preview');
  // (named by bitx, which clears it: see clear_build_cache)
  const name = `${job.cacheName || 'preview'}-${i}`;
  const version = `${id}|2`; // (bumped: a cache from before the snapshot below kept components as they were)
  c.cache = rspack
    ? { type: 'persistent', name, version, storage: { type: 'filesystem', directory: path.join(wsRoot, 'node_modules', '.cache', 'bitx', 'rspack') } }
    : { type: 'filesystem', name, version, cacheDirectory: path.join(wsRoot, 'node_modules', '.cache', 'bitx', 'webpack') };
  // only pnpm's store is the package manager's (a package there changes only with its version): the workspace's
  // components compile into node_modules/<package>/dist, and by rspack's default (all of node_modules managed) a
  // component changed while no dev server ran was served from the cache as it was
  // (webpack takes the managed directory from the regex's first group)
  c.snapshot = { ...(c.snapshot || {}), managedPaths: [/^(.+?[\\/]node_modules[\\/]\.pnpm[\\/][^\\/]+[\\/]node_modules[\\/])/] };
}

function devConfig(config, rspack) {
  const all = Array.isArray(config) ? config : [config];
  for (const [i, c] of all.entries()) {
    if (c && typeof c === 'object') {
      persistentCache(c, i, rspack);
      c.optimization = { ...(c.optimization || {}), concatenateModules: false };
      if (c.module) refreshAllLocal(c.module.rules);
      // React Refresh's error overlay: an env's overlay module can predate the plugin's interface (refresh
      // plugin 0.5 calls clearRuntimeErrors, which @bitdev/react.webpack.refresh-overlay 0.0.6 lacks): a shim
      // adds what's missing, so applying an update doesn't throw. The shim is an ES module (.mjs): rspack bundled a
      // CommonJS one as an ES module, its `require` left as is ("require is not defined": no preview rendered). It
      // sits in a node_modules dir, like the module it wraps, so the refresh loader and the env's Babel rule skip it
      for (const p of c.plugins || []) {
        const ov = p && p.constructor && /ReactRefresh/i.test(p.constructor.name) && p.options && p.options.overlay;
        if (ov && typeof ov === 'object' && ov.module && !String(ov.module).includes('bitx-refresh-overlay')) {
          const dir = path.join(require('os').tmpdir(), `bitx-refresh-overlay-${process.pid}`, 'node_modules');
          fs.mkdirSync(dir, { recursive: true });
          const shim = path.join(dir, 'overlay.mjs');
          const fns = ['showCompileError', 'clearCompileError', 'handleRuntimeError', 'clearRuntimeErrors'];
          // a relative specifier: an absolute Windows path (`C:\…`) isn't a valid ES module specifier (Node reads
          // `c:` as a URL scheme). On another drive there's no relative path: the absolute one, which bundlers take.
          // Between real paths: Node and bundlers resolve from the shim's real path (macOS's tmpdir /var is a link
          // to /private/var, and a path relative to the link's side resolved under /private/private)
          const real = (p) => { try { return fs.realpathSync(p); } catch { return p; } };
          const rel = path.relative(real(dir), real(String(ov.module)));
          const spec = path.isAbsolute(rel) ? String(ov.module) : (rel.startsWith('.') ? rel : `./${rel}`).split(path.sep).join('/');
          fs.writeFileSync(
            shim,
            `import * as ns from ${JSON.stringify(spec)};\n` +
              `const m = Object.assign({}, ns.default && typeof ns.default === 'object' ? ns.default : {}, ns);\n` +
              `const noop = () => {};\n` +
              fns.map((f) => `export const ${f} = typeof m.${f} === 'function' ? m.${f} : noop;\n`).join('') +
              `export default { ${fns.join(', ')} };\n`
          );
          ov.module = shim;
        }
      }
      // the host dependencies' aliases, for the log
      const alias = (c.resolve && c.resolve.alias) || {};
      const shown = Object.keys(alias).filter((k) => /^(react|react-dom|@mdx-js\/react)\b/.test(k)).map((k) => `${k} -> ${alias[k]}`);
      if (shown.length) process.stderr.write(`[aliases] ${shown.join('\n          ')}\n`);
    }
  }
  return config;
}
const wrapped = new WeakMap();
// the rspack dev servers' compilers: bitx says which files a compile wrote (a line `{ "invalidate": [paths] }` on
// stdin), and they rebuild with those as changed - their own watchers saw a recompile's dist late, or (Windows) not
// at all. (webpack has no call taking the changed files: its own watcher sees them, and invalidating built twice.)
// Only the files a compiler's last build read: one it hasn't built (a lazily compiled import nobody opened yet) isn't
// its change - rspack panicked rebuilding with it ("should have connection") and the dev server died.
const compilers = [];
const fileKey = (f) => (process.platform === 'win32' ? String(f).replace(/\//g, '\\').toLowerCase() : String(f));
function track(c) {
  if (!c) return;
  if (Array.isArray(c.compilers)) return c.compilers.forEach(track);
  compilers.push(c);
  // (the build's files, keyed only when bitx next sends files: most builds are followed by none)
  c.hooks.done.tap('bitx-deps', (stats) => {
    c.__bitxDeps = stats.compilation.fileDependencies;
    c.__bitxFiles = null;
  });
}
function invalidate(files) {
  for (const c of compilers) {
    const w = c.watching;
    if (!w || !c.__bitxDeps) continue;
    c.__bitxFiles = c.__bitxFiles || new Set([...c.__bitxDeps].map(fileKey));
    const mine = files.filter((f) => c.__bitxFiles.has(fileKey(f)));
    if (mine.length) w.invalidateWithChangesAndRemovals(new Set(mine), new Set());
  }
}
function listenForChanges() {
  require('readline')
    .createInterface({ input: process.stdin })
    .on('line', (line) => {
      try {
        const m = JSON.parse(line);
        if (Array.isArray(m.invalidate)) invalidate(m.invalidate);
      } catch (e) {
        process.stderr.write(`[bitx] ${e}
`);
      }
    });
}
function wrapRspack(core, rspack) {
  if (wrapped.has(core)) return wrapped.get(core);
  const orig = typeof core === 'function' ? core : core.rspack;
  if (typeof orig !== 'function') return core;
  const fn = function (config, ...rest) {
    const compiler = orig.call(this, devConfig(config, rspack), ...rest);
    if (rspack) track(compiler);
    return compiler;
  };
  Object.assign(fn, core);
  fn.rspack = fn;
  fn.default = fn;
  wrapped.set(core, fn);
  return fn;
}
const load = Module._load;
const proxies = {};
Module._load = function (request, ...rest) {
  if (Object.prototype.hasOwnProperty.call(stand_ins, request)) {
    // the package itself for everything else it exports (webpack envs use @teambit/webpack's transformers),
    // loaded only if something asks for more than the stand-in; the stand-in alone when it isn't installed
    if (!proxies[request]) {
      let real;
      const parent = this;
      const getReal = () => {
        if (real === undefined) {
          try {
            real = load.call(parent, request, ...rest);
          } catch {
            real = null;
          }
        }
        return real;
      };
      const own = stand_ins[request];
      proxies[request] = new Proxy(own, {
        get: (target, prop) => (prop in target ? target[prop] : getReal()?.[prop]),
        has: (target, prop) => prop in target || (getReal() != null && prop in getReal()),
      });
    }
    return proxies[request];
  }
  const m = load.call(this, request, ...rest);
  if (mode === 'serve' && /(^|[\\/])@rspack[\\/]core([\\/](dist[\\/]index\.js)?)?$/.test(request)) return wrapRspack(m, true);
  // webpack envs: the same dev-only adjustments (webpack's module function, as `webpack` or its lib path)
  if (mode === 'serve' && (request === 'webpack' || /[\\/]webpack[\\/]lib[\\/]index\.js$/.test(request))) return wrapRspack(m);
  return m;
};
process.chdir(wsRoot);
const job = JSON.parse(fs.readFileSync(jobFile, 'utf8'));

// bitx's default preview, for components whose env runs only on Bit's runtime (core envs, older aspect envs):
// the rspack React preview modern envs use, set up the way bitdev's node env sets it up
function defaultEnv(dir) {
  const { ReactPreview: RspackReactPreview } = require(dir);
  const rspackTransformer = (configMutator) => {
    configMutator.merge({
      resolve: {
        extensions: ['.ts', '.tsx', '.js', '.jsx', '.mjs', '.json'],
        extensionAlias: { '.js': ['.ts', '.tsx', '.js'], '.jsx': ['.tsx', '.jsx'], '.mjs': ['.mts', '.mjs'] },
        fallback: { ...((configMutator.raw.resolve && configMutator.raw.resolve.fallback) || {}), events: false },
      },
    });
    return configMutator;
  };
  return {
    preview: () => RspackReactPreview.from({ previewConfig: { splitComponentBundle: false, strategyName: 'component' }, transformers: [rspackTransformer] }),
  };
}

function loadEnv(dir, isDefault) {
  if (isDefault) return defaultEnv(dir);
  const dist = path.join(dir, 'dist');
  const file = fs.readdirSync(dist).find((f) => /\.bit-env\.(c?js)$/.test(f));
  if (!file) throw new Error(`no *.bit-env.js in ${dist}`);
  const m = require(path.join(dist, file));
  const env = m.default || m;
  return typeof env === 'function' ? new env() : env;
}

function envContext(id, pub) {
  const logger = (name) => {
    const log = (...a) => process.stderr.write(`[${name}] ${a.map(String).join(' ')}\n`);
    return { info: log, warn: log, error: log, debug: () => {}, trace: () => {}, console: log, consoleSuccess: log, consoleFailure: log, consoleWarning: log, setStatusLine: () => {}, clearStatusLine: () => {}, off: () => {}, on: () => {}, createLongProcessLogger: () => ({ logProgress: () => {}, end: () => {} }) };
  };
  // node_modules paths webpack may treat as immutable: everything but the workspace's component packages
  // (Bit's generateNodeModulesPattern for webpack, pnpm layout)
  const packages = (job && job.packages) || [];
  const managed = packages.length
    ? [new RegExp(`^(.+?[\\/]node_modules[\\/]\\.pnpm[\\/][^\\/]+[\\/]node_modules[\\/](?!(${packages.map((p) => p.replace(/\//g, '[\\/]')).join('|')}))).+`)]
    : [];
  const workspace = { path: wsRoot, getComponentPathsRegExps: () => managed };
  const pubsub = { pub: pub || (() => {}), sub: () => {} };
  const aspects = { 'teambit.workspace/workspace': workspace, 'teambit.harmony/pubsub': pubsub };
  return {
    envId: { toString: () => id, toStringWithoutVersion: () => id.split('@')[0] },
    createLogger: logger,
    getAspect: (aspectId) => aspects[aspectId],
    harmony: { get: (aspectId) => aspects[aspectId] },
  };
}

async function probe() {
  for (const { id, dir, isDefault } of job) {
    try {
      const env = loadEnv(dir, isDefault);
      if (typeof env.preview !== 'function') {
        out({ id, error: 'no preview' });
        continue;
      }
      const preview = env.preview()(envContext(id));
      const call = (f, ...a) => (typeof preview[f] === 'function' ? preview[f](...a) : undefined);
      out({
        id,
        devEnvId: call('getDevEnvId'),
        mounter: call('getMounter'),
        docsTemplate: call('getDocsTemplate'),
        hostDependencies: (await call('getHostDependencies')) || null,
        previewConfig: call('getPreviewConfig') || {},
      });
    } catch (e) {
      out({ id, error: String((e && e.stack) || e).split('\n').slice(0, 4).join('\n') });
    }
  }
}

async function serve() {
  // from the start, not once listening: its first build can take minutes, and a bitx gone meanwhile (a closed
  // terminal, a kill) left the server building - and serving - on its own
  exitWithParent();
  listenForChanges();
  const { id, related, dir, entry, port, hostDependencies, isDefault, hostRootDir } = job;
  const ctx = envContext(id);
  const env = loadEnv(dir, isDefault);
  const preview = env.preview()(ctx);
  const devServerContext = {
    id,
    entry,
    rootPath: `preview/${id}`,
    publicPath: `${path.sep}public`,
    hostRootDir: hostRootDir || dir,
    hostDependencies: hostDependencies || ['@teambit/mdx.ui.mdx-scope-context', '@mdx-js/react', 'react', 'react-dom'],
    aliasHostDependencies: true,
    components: [],
    relatedContexts: related || [],
    componentDirectoryMap: {},
    envRuntime: { id, components: [] },
  };
  // the port was free when bitx picked it, but another process (another bitx start) can take it before the dev
  // server listens: then the next one in bitx's range, on a fresh dev server - or, outside the range (bitx found it
  // full), whatever port the OS gives
  const next = (p) => (p === 0 || p < 3300 || p > 3399 ? 0 : p >= 3399 ? 3300 : p + 1);
  for (let p = port, tries = 0; ; p = next(p), tries++) {
    try {
      const server = await listenOnce(() => preview.getDevServer(devServerContext)(ctx), p);
      out({ event: 'listening', port: (server && server.address && server.address() && server.address().port) || p });
      return;
    } catch (e) {
      if (!(e && e.code === 'EADDRINUSE') || tries >= 20) throw e;
    }
  }
}

// a preview server lives as long as the bitx that started it: when bitx is gone (killed, crashed - it can't stop
// its servers then), so is the server, instead of holding its port forever
let watchingParent = false;
function exitWithParent() {
  if (watchingParent) return;
  watchingParent = true;
  const parent = process.ppid;
  process.stdout.on('error', () => process.exit(0));
  setInterval(() => {
    try {
      process.kill(parent, 0);
    } catch {
      process.exit(0);
    }
  }, 2000).unref();
}

// a dev server listening on `port`; rejects with EADDRINUSE when it's taken - dev servers throw it from a callback
// (rspack's, a plain http server's 'error' event) as often as they reject with it
function listenOnce(makeDevServer, port) {
  return new Promise((resolve, reject) => {
    const settle = (f) => (v) => {
      process.off('uncaughtException', inUse);
      f(v);
    };
    const inUse = (e) => {
      if (e && e.code === 'EADDRINUSE' && e.port === port) return settle(reject)(e);
      // anything else stays fatal, as it is without this handler
      console.error(e);
      process.exit(1);
    };
    process.on('uncaughtException', inUse);
    Promise.resolve()
      .then(() => makeDevServer().listen(port))
      .then(settle(resolve), settle(reject));
  });
}

// build (bitx sign's preview step, legacy's GeneratePreview with its component strategy): the env's own bundler in
// production on legacy's targets - one UMD entry per component (`<id>-preview-chunk`, library `<id>-preview`, file
// `<fs id>-preview.js`) importing the component's link file; host dependencies aliased and externalized.
// job: { id, dir, isDefault, hostRootDir, hostDependencies, outputPath, components: [{ id, link, main }] }
//   → one JSON line { event: 'built', assets: { <component id>: [file paths] }, errors: [text], warnings: [text] }
async function build() {
  const { id, dir, isDefault, hostRootDir, hostDependencies, outputPath, components } = job;
  const ctx = envContext(id);
  const env = loadEnv(dir, isDefault);
  const preview = env.preview()(ctx);
  const fs_ = (s) => s.replace(/\//g, '_').replace(/\./g, '_').replace(/-/g, '_');
  // the env's preview config decides whether the component is its own chunk (legacy's splitComponentBundle)
  const previewConfig = (typeof preview.getPreviewConfig === 'function' && preview.getPreviewConfig()) || {};
  const split = !!previewConfig.splitComponentBundle;
  const entries = {};
  for (const c of components) {
    entries[`${c.id}-preview-chunk`] = { filename: `${fs_(c.id)}-preview.js`, import: c.link, dependOn: split ? `${c.id}-component-chunk` : undefined, library: { name: `${c.id}-preview`, type: 'umd' } };
    if (split) entries[`${c.id}-component-chunk`] = { filename: `${fs_(c.id)}-component.js`, dependOn: undefined, import: c.main, library: { name: c.id, type: 'umd' } };
  }
  const comps = components.map((c) => ({ id: { toString: () => c.id, toStringWithoutVersion: () => c.id } }));
  const target = {
    entries,
    components: comps,
    componentDirectoryMap: {},
    outputPath,
    hostRootDir: hostRootDir || dir,
    hostDependencies: hostDependencies || (typeof preview.getHostDependencies === 'function' ? await preview.getHostDependencies() : []),
    aliasHostDependencies: true,
    externalizeHostDependencies: true,
  };
  const bundlerContext = {
    targets: [target],
    entry: [],
    publicPath: `${path.sep}public`,
    rootPath: '',
    development: false,
    metaData: { initiator: 'GeneratePreview task', envId: id },
    envRuntime: { id, components: [] },
    components: comps,
  };
  const bundler = preview.getBundler(bundlerContext)(ctx);
  const results = await bundler.run();
  const assets = {};
  const errors = [];
  const warnings = [];
  for (const r of results || []) {
    for (const e of r.errors || []) errors.push(String((e && (e.message || e.stack)) || e));
    for (const w of r.warnings || []) warnings.push(String((w && w.message) || w));
    for (const c of components) {
      for (const chunk of [`${c.id}-component-chunk`, `${c.id}-preview-chunk`]) {
        const m = r.entriesAssetsMap && r.entriesAssetsMap[chunk];
        if (!m) continue;
        assets[c.id] = (assets[c.id] || []).concat([...(m.assets || []), ...(m.auxiliaryAssets || [])].map((a) => path.join(r.outputPath || path.join(outputPath, 'public'), a.name)));
      }
    }
  }
  out({ event: 'built', assets, errors, warnings, previewConfig });
}

(mode === 'probe' ? probe() : mode === 'build' ? build() : serve()).catch((e) => {
  out({ event: 'failed', error: String((e && e.stack) || e).split('\n').slice(0, 6).join('\n') });
  process.exit(1);
});
