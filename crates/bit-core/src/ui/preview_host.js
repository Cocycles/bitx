// bitx start's preview host: an env's own preview (its dev server), run from its package without Bit's runtime.
// argv: <mode probe|serve|build> <workspace root> <job: a JSON file, or JSON itself>
//   probe: [{ id, dir }] → one JSON line per env: { id, devEnvId, mounter, docsTemplate, hostDependencies, previewConfig } | { id, error }
//   serve: { id, dir, isDefault } → loads the env, then reads the rest of its job as the first line on stdin
//     ({ id, related, dir, entry, port, hostDependencies, … }) → JSON lines { event: listening|compiling|done, … }.
//     bitx starts it before it has loaded the workspace (the env's code takes seconds to load), and sends the job
//     once it knows the server's entries and port.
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
class Logger {
  constructor(name) {
    this.name = name;
  }
  log(...a) {
    process.stderr.write(`[${this.name}] ${a.map(String).join(' ')}\n`);
  }
  info(...a) { this.log(...a); }
  // (a level bitx's log picks out: warnings and errors go into bitx.log too)
  warn(...a) { this.log('warn:', ...a); }
  error(...a) { this.log('error:', ...a); }
  console(...a) { this.log(...a); }
  consoleSuccess(...a) { this.log(...a); }
  consoleFailure(...a) { this.log('error:', ...a); }
  consoleWarning(...a) { this.log('warn:', ...a); }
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
let reported = false;
class WebpackBitReporterPlugin {
  apply(compiler) {
    compiler.hooks.invalid.tap('bitx', () => out({ event: 'compiling' }));
    compiler.hooks.done.tap('bitx', (stats) => {
      const info = stats.toJson({ all: false, errors: true, warnings: true, moduleTrace: false });
      const context = compiler.context;
      const messages = (info.errors || []).map((e) => mdxHint(e, context));
      // every error, in full, to the log (the terminal shows the first)
      for (const m of messages) process.stderr.write(`[compile error] ${m}\n\n`);
      if (!reported) process.stderr.write(`[preview] ${job && job.id}: first build ${stats.endTime - stats.startTime} ms (${Math.round(process.uptime() * 1000)} ms after the process started)\n`);
      reported = true;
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

// The bundler's persistent cache for a dev server, per env (node_modules/.cache/bitx/<bundler>/<env>-<n>): a
// restart's first build reads the modules unchanged since the last one instead of building them all again - most of
// a preview's wait. Its own when the env's config sets one; BITX_PREVIEW_CACHE=0 turns it off.
// rspack 1.x keeps it under `experiments.cache` (from 1.2; its top-level `cache` is only a boolean - an object there
// was a memory cache, so every start built everything again), rspack 2 under `cache`; webpack envs (the mdx env) get
// webpack's filesystem cache.
// What decides a cached module beyond its own files - the config's loaders, rules, aliases and plugins, this host,
// the bundler's version - is the cache's version: a config built differently (an env upgraded, a dependency
// reinstalled with other options) starts a fresh cache instead of reusing modules built another way.
function persistentCache(c, i, bundler) {
  if (process.env.BITX_PREVIEW_CACHE === '0') return;
  const { rspack, version: bundlerVersion } = bundler;
  // (turned off, or the env's own - a webpack env asking for its in-memory cache, webpack's default, gets this one)
  if (c.cache === false || (c.cache && typeof c.cache === 'object' && (rspack || c.cache.type !== 'memory'))) return;
  const [major, minor] = String(bundlerVersion || '').split('.').map((n) => parseInt(n, 10));
  // rspack before 1.2 has no persistent cache
  if (rspack && !(major >= 2 || (major === 1 && minor >= 2))) return;
  if (rspack && major < 2 && c.experiments && c.experiments.cache !== undefined && c.experiments.cache !== true) return;
  const id = String(job.id || 'preview');
  // (named by bitx, which clears it: see clear_build_cache)
  const name = `${job.cacheName || 'preview'}-${i}`;
  const version = `${id}|3|${configHash(c, bundlerVersion)}`;
  const dir = path.join(wsRoot, 'node_modules', '.cache', 'bitx', rspack ? 'rspack' : 'webpack');
  // only pnpm's store is the package manager's (a package there changes only with its version): the workspace's
  // components compile into node_modules/<package>/dist, and by the bundlers' default (all of node_modules managed) a
  // component changed while no dev server ran was served from the cache as it was
  // (webpack takes the managed directory from the regex's first group)
  const managedPaths = [/^(.+?[\\/]node_modules[\\/]\.pnpm[\\/][^\\/]+[\\/]node_modules[\\/])/];
  if (rspack) cacheDirs.push(path.join(dir, name));
  if (rspack && major < 2) {
    c.cache = true;
    c.experiments = { ...(c.experiments || {}), cache: { type: 'persistent', version, snapshot: { managedPaths }, storage: { type: 'filesystem', directory: path.join(dir, name) } } };
  } else if (rspack) {
    c.cache = { type: 'persistent', version, snapshot: { managedPaths }, storage: { type: 'filesystem', directory: path.join(dir, name) } };
  } else {
    c.cache = { type: 'filesystem', name, version, cacheDirectory: dir };
    c.snapshot = { ...(c.snapshot || {}), managedPaths };
  }
}

// rspack keeps each cache version in a directory of its own (<cache dir>/<version digest>) and never removes one: a
// config built differently since (an env upgraded) left the old one behind, hundreds of MB. Once a dev server's
// first build is done, the versions there unused for a day go - not the newest (this one), nor one another start
// may be using.
const cacheDirs = [];
function pruneCacheVersions() {
  const DAY = 24 * 60 * 60 * 1000;
  for (const dir of cacheDirs.splice(0)) {
    // (a version's last use: its newest entry - rspack rewrites its storage_meta on every save, and a directory's
    // own time changes only when an entry is added or removed)
    const used = (p) => Math.max(fs.statSync(p).mtimeMs, ...fs.readdirSync(p).map((n) => fs.statSync(path.join(p, n)).mtimeMs));
    let versions;
    try {
      versions = fs.readdirSync(dir, { withFileTypes: true }).filter((e) => e.isDirectory() && !e.name.startsWith('.')).map((e) => ({ p: path.join(dir, e.name), t: used(path.join(dir, e.name)) }));
    } catch {
      continue;
    }
    const newest = Math.max(...versions.map((v) => v.t));
    for (const v of versions) {
      if (v.t < newest && Date.now() - v.t > DAY) fs.rm(v.p, { recursive: true, force: true }, () => {});
    }
  }
}

// A digest of what in a bundler config decides how modules build: every option but those that only say where the
// build starts and how it's served (entries - files, which the cache tracks itself - the dev server, logging, the
// cache), with functions by their source, regular expressions by theirs and plugins by their class and options.
// Nothing here may change between two starts of the same config (a port, a process id): the cache would never hit.
function configHash(c, bundlerVersion) {
  const seen = new WeakSet();
  const skip = new Set(['entry', 'devServer', 'infrastructureLogging', 'cache', 'stats', 'watchOptions']);
  const walk = (v, depth) => {
    if (v === null || v === undefined) return v === null ? null : '[undefined]';
    if (typeof v === 'function') return `[fn ${v.name || ''} ${String(v).slice(0, 2000)}]`;
    if (typeof v !== 'object') return v;
    if (v instanceof RegExp) return `[re ${String(v)}]`;
    if (seen.has(v) || depth > 8) return '[seen]';
    seen.add(v);
    if (Array.isArray(v)) return v.map((x) => walk(x, depth + 1));
    const out = {};
    const cls = v.constructor && v.constructor !== Object ? v.constructor.name : undefined;
    if (cls) out['[class]'] = cls;
    for (const k of Object.keys(v).sort()) {
      if (depth === 0 && skip.has(k)) continue;
      out[k] = walk(v[k], depth + 1);
    }
    return out;
  };
  let text;
  try {
    text = JSON.stringify(walk(c, 0));
  } catch (e) {
    // (unreadable: a cache that holds only for this start)
    text = `${Date.now()}-${Math.random()}`;
  }
  let host = '';
  try {
    host = fs.readFileSync(__filename, 'utf8');
  } catch {}
  return require('crypto').createHash('sha1').update(`${bundlerVersion}\n${process.version}\n${host}\n${text}`).digest('hex').slice(0, 16);
}

// A dev server watching by polling (@teambit/webpack's dev config sets `watchOptions.poll: true`) stats every module
// it built every few seconds, most of them in the package store (node_modules/.pnpm, Bit's runtime), which doesn't
// change while it runs: a polling watch leaves the store out. The workspace's component packages
// (node_modules/<package>, the .bit_roots copies), sources and the entries (node_modules/.cache/bitx) are polled as
// before. (run_app.js has the same, for bitx run's app)
const STORE = /[\\/]node_modules[\\/]\.pnpm[\\/]|[\\/]\.bitx[\\/]runtime[\\/]/;
const STORE_GLOBS = ['**/node_modules/.pnpm/**', '**/.bitx/runtime/**'];
function watchOptionsSkippingStore(o) {
  if (!o || !o.poll) return o;
  const ig = o.ignored;
  let ignored;
  if (ig === undefined || ig === null || (Array.isArray(ig) && !ig.length)) ignored = STORE;
  else if (ig instanceof RegExp) ignored = new RegExp(`(?:${ig.source})|(?:${STORE.source})`, ig.flags.replace(/[gy]/g, ''));
  else if (typeof ig === 'string' || (Array.isArray(ig) && ig.every((g) => typeof g === 'string'))) ignored = [].concat(ig, STORE_GLOBS);
  // (a function or a mix: the env's own, left as it is)
  else return o;
  return { ...o, ignored };
}

function devConfig(config, bundler) {
  const all = Array.isArray(config) ? config : [config];
  for (const [i, c] of all.entries()) {
    if (c && typeof c === 'object') {
      c.optimization = { ...(c.optimization || {}), concatenateModules: false };
      if (c.watchOptions) c.watchOptions = watchOptionsSkippingStore(c.watchOptions);
      if (c.module) refreshAllLocal(c.module.rules);
      // React Refresh's error overlay: an env's overlay module can predate the plugin's interface (refresh
      // plugin 0.5 calls clearRuntimeErrors, which @bitdev/react.webpack.refresh-overlay 0.0.6 lacks): a shim
      // adds what's missing, so applying an update doesn't throw. The shim is an ES module (.mjs): rspack bundled a
      // CommonJS one as an ES module, its `require` left as is ("require is not defined": no preview rendered). It
      // sits in a node_modules dir, like the module it wraps, so the refresh loader and the env's Babel rule skip it
      for (const p of c.plugins || []) {
        const ov = p && p.constructor && /ReactRefresh/i.test(p.constructor.name) && p.options && p.options.overlay;
        if (ov && typeof ov === 'object' && ov.module && !String(ov.module).includes('bitx-refresh-overlay')) {
          // (named by the module it wraps, not this process: the shim's path is part of the config the persistent
          // cache is keyed on)
          const tag = require('crypto').createHash('sha1').update(String(ov.module)).digest('hex').slice(0, 12);
          const dir = path.join(require('os').tmpdir(), `bitx-refresh-overlay-${tag}`, 'node_modules');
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
          const src =
            `import * as ns from ${JSON.stringify(spec)};\n` +
            `const m = Object.assign({}, ns.default && typeof ns.default === 'object' ? ns.default : {}, ns);\n` +
            `const noop = () => {};\n` +
            fns.map((f) => `export const ${f} = typeof m.${f} === 'function' ? m.${f} : noop;\n`).join('') +
            `export default { ${fns.join(', ')} };\n`;
          // (shared by dev servers starting together: written whole, by a rename, and only when it differs)
          let had;
          try { had = fs.readFileSync(shim, 'utf8'); } catch {}
          if (had !== src) {
            const tmp = `${shim}.${process.pid}.tmp`;
            fs.writeFileSync(tmp, src);
            fs.renameSync(tmp, shim);
          }
          ov.module = shim;
        }
      }
      // the host dependencies' aliases, for the log
      const alias = (c.resolve && c.resolve.alias) || {};
      const shown = Object.keys(alias).filter((k) => /^(react|react-dom|@mdx-js\/react)\b/.test(k)).map((k) => `${k} -> ${alias[k]}`);
      if (shown.length) process.stderr.write(`[aliases] ${shown.join('\n          ')}\n`);
      // last: the cache is keyed on the config as it builds
      persistentCache(c, i, bundler);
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
// stdin's lines: the first is the dev server's job (serve), the rest bitx's word that files changed
let onJob = null;
function listenForChanges() {
  require('readline')
    .createInterface({ input: process.stdin })
    .on('line', (line) => {
      try {
        const m = JSON.parse(line);
        if (onJob) {
          const f = onJob;
          onJob = null;
          f(m);
          return;
        }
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
    const compiler = orig.call(this, devConfig(config, { rspack: !!rspack, version: core.rspackVersion || core.version || '' }), ...rest);
    if (rspack) track(compiler);
    if (rspack && compiler && compiler.hooks && compiler.hooks.done) {
      let pruned = false;
      compiler.hooks.done.tap('bitx-cache-prune', () => {
        if (pruned) return;
        pruned = true;
        setTimeout(pruneCacheVersions, 5000).unref();
      });
    }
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
let job = /^\s*[[{]/.test(jobFile) ? JSON.parse(jobFile) : JSON.parse(fs.readFileSync(jobFile, 'utf8'));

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
    const warn = (...a) => log('warn:', ...a);
    const error = (...a) => log('error:', ...a);
    return { info: log, warn, error, debug: () => {}, trace: () => {}, console: log, consoleSuccess: log, consoleFailure: error, consoleWarning: warn, setStatusLine: () => {}, clearStatusLine: () => {}, off: () => {}, on: () => {}, createLongProcessLogger: () => ({ logProgress: () => {}, end: () => {} }) };
  };
  // node_modules paths webpack may treat as immutable: everything but the workspace's component packages
  // (Bit's generateNodeModulesPattern for webpack, pnpm layout) - the job's when asked (a dev server's job comes
  // after its env is loaded)
  const managed = () => {
    const packages = (job && job.packages) || [];
    return packages.length
      ? [new RegExp(`^(.+?[\\/]node_modules[\\/]\\.pnpm[\\/][^\\/]+[\\/]node_modules[\\/](?!(${packages.map((p) => p.replace(/\//g, '[\\/]')).join('|')}))).+`)]
      : [];
  };
  const workspace = { path: wsRoot, getComponentPathsRegExps: () => managed() };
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
  const t0 = Date.now();
  const ctx = envContext(job.id);
  const env = loadEnv(job.dir, job.isDefault);
  const preview = env.preview()(ctx);
  const loaded = Date.now();
  // the rest of the job, from bitx: the env it was started for (bitx sends a job only to a process loading its env)
  const pre = job;
  job = await new Promise((resolve) => {
    onJob = resolve;
    listenForChanges();
  });
  if (job.id !== pre.id || job.dir !== pre.dir || !!job.isDefault !== !!pre.isDefault) throw new Error(`a job for ${job.id} sent to the dev server loading ${pre.id}`);
  // started before bitx compiled (`recompiled`: the component packages it rewrote since, real paths): code loaded from
  // one of them - a workspace env, a component it imports - may be the old build. Said, and bitx starts a new process
  const recompiled = (job.recompiled || []).filter(Boolean);
  if (recompiled.length) {
    const within = (f) => recompiled.some((d) => f === d || f.startsWith(d.endsWith(path.sep) ? d : d + path.sep));
    let envReal = job.dir;
    try { envReal = fs.realpathSync(job.dir); } catch {}
    const hit = within(envReal) ? envReal : Object.keys(require.cache).find(within);
    if (hit) {
      // (exiting once it's written: a pipe's write is asynchronous on macOS)
      process.stdout.write(JSON.stringify({ event: 'stale', file: hit }) + '\n', () => process.exit(0));
      return;
    }
  }
  // (the log says where a server's start went: loading the env, waiting for bitx, building)
  process.stderr.write(`[preview] ${job.id}: env loaded in ${loaded - t0} ms, job ${Date.now() - loaded} ms later\n`);
  const { id, related, dir, entry, port, hostDependencies, hostRootDir } = job;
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
  listenOnLoopback();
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

// The dev server listens on this machine only: bitx start proxies it (connecting to 127.0.0.1), and `start --host`
// opens bitx's own port, never these. A listen on a port with no address, or on every interface (`0.0.0.0`, `::`,
// as a dev server's config may ask), is made a listen on 127.0.0.1; an explicit other address is kept.
function listenOnLoopback() {
  const net = require('net');
  const listen = net.Server.prototype.listen;
  const any = (h) => h === undefined || h === null || h === '' || h === '0.0.0.0' || h === '::';
  const isPort = (p) => typeof p === 'number' || (typeof p === 'string' && /^\d+$/.test(p));
  net.Server.prototype.listen = function (...args) {
    // listen() / listen(cb): any port
    if (args.length === 0 || typeof args[0] === 'function') args.unshift(0);
    if (isPort(args[0]) && (args.length === 1 || typeof args[1] !== 'string' || any(args[1]))) {
      // listen(port[, host][, backlog][, cb])
      if (typeof args[1] === 'string' || args[1] === undefined) args[1] = '127.0.0.1';
      else args.splice(1, 0, '127.0.0.1');
    } else if (args[0] && typeof args[0] === 'object' && !(args[0] instanceof net.Server) && args[0].path === undefined && args[0].handle === undefined && args[0].fd === undefined && any(args[0].host)) {
      args[0] = { ...args[0], host: '127.0.0.1' };
    }
    return listen.apply(this, args);
  };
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
