// bitx's harness for running Bit's framework from the workspace's node_modules (bitx run, bitx start): Bit's
// runtime as libraries, with what bitx already did (install, compile) not redone.
'use strict';
const path = require('path');
const Module = require('module');

// requiring @babel/register installs a process-wide Babel hook as a side effect (its nodeWrapper calls
// register()): Bit's own mocha aspect requires it while the framework loads, and from then on every module
// is transpiled by Babel - a server's startup goes from seconds to minutes. Compiled code needs no hook, so
// requiring it gives the register function without the side effect; an explicit register(...) still works.
{
  const load = Module._load;
  Module._load = function (request, parent, isMain) {
    // Bit's UI root generator requires each aspect's runtime file only to name its export (the default, or the only
    // one); when the require throws - a runtime's compiled code imports .scss, ESM-only packages - it falls back to a
    // default import, which webpack's strictExportPresence turns into an error per aspect. The names, read from the
    // compiled file's export declarations, without running it
    if (parent && parent.filename && parent.filename.includes('harmony-root-generator') && path.isAbsolute(request) && /\.runtime\.js$/.test(request)) {
      const names = runtimeExportNames(request);
      if (names) return Object.fromEntries(names.map((n) => [n, true]));
    }
    // the React env's react-refresh loader (@pmmmwh/react-refresh-webpack-plugin 0.5.4, pinned by Bit's runtime) tells
    // ESM from CommonJS by the first package.json "type" it finds, kept for the whole process: once a "type": "module"
    // component goes through it (an ESM component in a CommonJS app), every CommonJS component rebuilt after that gets
    // an ESM `import` of the refresh runtime, webpack stops seeing its `exports.X =`, and each importer fails with
    // "export 'X' was not found (possible exports: __esModule)" until the dev server restarts. Each module's own
    // nearest package.json decides instead (as the plugin does since 0.5.17)
    if (request === './getModuleSystem' && parent && parent.filename && /[\\/]react-refresh-webpack-plugin[\\/]loader[\\/]utils[\\/]index\.js$/.test(parent.filename)) {
      return reactRefreshModuleSystem;
    }
    if (request === '@babel/register') {
      let node;
      try {
        node = load.call(this, '@babel/register/lib/node', parent, isMain);
      } catch {
        return load.apply(this, arguments);
      }
      const register = (...args) => node.default(...args);
      return Object.assign(register, node, { __esModule: true, default: register });
    }
    return load.apply(this, arguments);
  };
}

/** react-refresh-webpack-plugin's getModuleSystem, by the module's nearest package.json (its "type", CommonJS when
 * it has none) - not the first one any module found. Cached per directory. */
const packageTypeByDir = new Map();
async function reactRefreshModuleSystem(ModuleFilenameHelpers, options) {
  const esModule = options && options.esModule;
  if (typeof esModule === 'boolean') return esModule ? 'esm' : 'cjs';
  if (esModule && typeof esModule === 'object') {
    if (esModule.include && ModuleFilenameHelpers.matchPart(this.resourcePath, esModule.include)) return 'esm';
    if (esModule.exclude && ModuleFilenameHelpers.matchPart(this.resourcePath, esModule.exclude)) return 'cjs';
  }
  if (/\.mjs$/.test(this.resourcePath)) return 'esm';
  if (/\.cjs$/.test(this.resourcePath)) return 'cjs';
  const fs = require('fs');
  const walked = [];
  let type = '';
  for (let dir = path.dirname(this.resourcePath); ; dir = path.dirname(dir)) {
    if (packageTypeByDir.has(dir)) {
      type = packageTypeByDir.get(dir);
      break;
    }
    walked.push(dir);
    let pkg = null;
    try {
      pkg = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'));
    } catch {}
    if (pkg) {
      type = typeof pkg.type === 'string' ? pkg.type : '';
      break;
    }
    if (path.dirname(dir) === dir) break;
  }
  for (const dir of walked) packageTypeByDir.set(dir, type);
  return type === 'module' ? 'esm' : 'cjs';
}

/** A compiled (CommonJS) module's export names, from `exports.X =` / `Object.defineProperty(exports, "X"`; null when
 * it declares none that way */
function runtimeExportNames(file) {
  let src;
  try { src = require('fs').readFileSync(file, 'utf8'); } catch { return null; }
  const names = new Set();
  for (const m of src.matchAll(/Object\.defineProperty\(exports,\s*["']([\w$]+)["']/g)) names.add(m[1]);
  for (const m of src.matchAll(/\bexports\.([\w$]+)\s*=(?!=)/g)) names.add(m[1]);
  names.delete('__esModule');
  return names.size ? [...names] : null;
}

/** `.bit_roots/<dir>/node_modules/<pkg>/<rest>` → `<pkg>@<version>` as bitx installed it (.pnpm), with its build */
function redirectEnvRoots(nm) {
  const marker = `${path.sep}node_modules${path.sep}.bit_roots${path.sep}`;
  const fs = require('fs');
  let pnpmDirs;
  const found = new Map();
  const locate = (pkg, version) => {
    const key = `${pkg}@${version}`;
    if (found.has(key)) return found.get(key);
    if (!pnpmDirs) {
      try { pnpmDirs = fs.readdirSync(path.join(nm, '.pnpm')); } catch { pnpmDirs = []; }
    }
    const prefix = `${pkg.replace('/', '+')}@${version}`;
    const dirs = pnpmDirs.filter((d) => d === prefix || d.startsWith(`${prefix}_`)).map((d) => path.join(nm, '.pnpm', d, 'node_modules', pkg));
    // a built copy first (the env's dist is what Bit requires)
    const dir = dirs.find((d) => fs.existsSync(path.join(d, 'dist'))) || dirs[0] || null;
    found.set(key, dir);
    return dir;
  };
  const resolve = Module._resolveFilename;
  Module._resolveFilename = function (request, ...rest) {
    const i = typeof request === 'string' ? request.indexOf(marker) : -1;
    if (i !== -1) {
      // <dir>/node_modules/<@scope/name or name>/<rest>
      const parts = request.slice(i + marker.length).split(path.sep);
      const [dirName, nmDir] = parts;
      const scoped = parts[2] && parts[2].startsWith('@');
      const pkg = scoped ? `${parts[2]}/${parts[3]}` : parts[2];
      const version = dirName && dirName.slice(dirName.lastIndexOf('@') + 1);
      const dir = nmDir === 'node_modules' && pkg && version && locate(pkg, version);
      if (dir) request = path.join(dir, ...parts.slice(scoped ? 4 : 3));
    }
    return resolve.call(this, request, ...rest);
  };
}

/**
 * An aspect Bit loads from its scope capsules (`<cache>/capsules/<hash>/<scope_name@version>`: one it can't resolve
 * from the workspace's installed aspects) is resolved at the workspace's installed copy of the same package and
 * version instead - the one bitx installed in node_modules/.pnpm, with its dependencies. Legacy installs each such
 * capsule's dependencies with its package manager; bitx's capsules get none, so the aspect's own requires (an env's
 * eslint config requiring eslint-plugin-mdx) failed there. A package no install of the workspace has stays as it is.
 */
function redirectAspectCapsules(nm) {
  const fs = require('fs');
  const capsule = new RegExp(`^(.*\\${path.sep}capsules\\${path.sep}[^\\${path.sep}]+\\${path.sep}[^\\${path.sep}]+@[^\\${path.sep}]+)\\${path.sep}(.+)$`);
  let pnpmDirs;
  const installed = new Map();
  // a capsule dir → the workspace's copy of its package (the same name and version), or null
  const copyOf = (dir) => {
    if (installed.has(dir)) return installed.get(dir);
    let copy = null;
    try {
      const { name, version } = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'));
      if (!pnpmDirs) {
        try { pnpmDirs = fs.readdirSync(path.join(nm, '.pnpm')); } catch { pnpmDirs = []; }
      }
      const prefix = `${String(name).replace('/', '+')}@${version}`;
      const dirs = pnpmDirs.filter((d) => d === prefix || d.startsWith(`${prefix}_`)).map((d) => path.join(nm, '.pnpm', d, 'node_modules', name));
      copy = dirs.find((d) => fs.existsSync(path.join(d, 'package.json'))) || null;
    } catch {}
    installed.set(dir, copy);
    return copy;
  };
  const resolve = Module._resolveFilename;
  Module._resolveFilename = function (...args) {
    const file = resolve.apply(this, args);
    const m = typeof file === 'string' && file.match(capsule);
    if (!m) return file;
    const copy = copyOf(m[1]);
    const target = copy && path.join(copy, m[2]);
    return target && fs.existsSync(target) ? target : file;
  };
}

/** A line in the bitx command's log (`~/.bitx/logs/bitx.log`, with the milliseconds it counts from) when bitx asked for
 * it (BITX_LOG_FILE, BITX_LOG_ORIGIN_MS); not passed on to what the process starts. */
const logLine = (() => {
  const file = process.env.BITX_LOG_FILE;
  const origin = Number(process.env.BITX_LOG_ORIGIN_MS);
  const pid = process.env.BITX_LOG_PID || String(process.ppid);
  delete process.env.BITX_LOG_FILE;
  delete process.env.BITX_LOG_ORIGIN_MS;
  delete process.env.BITX_LOG_PID;
  return (line) => {
    if (!file || !origin) return;
    try {
      require('fs').appendFileSync(file, `${String(Date.now() - origin).padStart(8)} ms [${pid}]  ${line}\n`);
    } catch {}
  };
})();
// (Node's version in bitx's log, from a process bitx runs anyway: bitx never starts one just to ask)
logLine(`node ${process.version} (${process.execPath})`);

/** What to do about an error that is a request failing on the network's proxy - refused by the proxy bitx sent it
 * through (node_env.rs' preload), or a TLS connection answered in plain HTTP (a network that only lets a proxy out) -
 * naming the proxy settings; null: an error of another kind. `cmd`: the command name (`bit`, `bitx`). */
function networkHint(err, cmd) {
  const text = String((err && (err.stack || err.message)) || err);
  // (the preload took the settings out of the environment: what it kept for this, no credentials)
  const proxy = process[Symbol.for('bitx.httpsProxy')];
  const source = (proxy && proxy.source) || 'HTTPS_PROXY';
  const set = `${cmd} config set https_proxy http://user:password@host:port (credentials percent-encoded), or HTTPS_PROXY`;
  if (proxy && /the proxy \S+ \(.*\) (refused|closed|didn't answer|sent no valid)|couldn't reach the proxy/.test(text)) {
    return `the request went through the proxy from ${source} and the proxy failed it: check its address and credentials (${set}); a host that should go direct goes in NO_PROXY or ${cmd} config set proxy.no_proxy`;
  }
  if (!/EPROTO|wrong version number|packet length too long|unknown protocol/i.test(text)) return null;
  if (proxy) {
    const direct = proxy.noProxy ? ` (the hosts that go direct: ${proxy.noProxy})` : '';
    return `a TLS connection was answered in plain HTTP: the request didn't go through the proxy from ${source} - is its host in NO_PROXY or proxy.no_proxy${direct}?`;
  }
  const named = ['HTTPS_PROXY', 'https_proxy', 'ALL_PROXY', 'all_proxy', 'HTTP_PROXY', 'http_proxy'].filter((k) => process.env[k]);
  if (named.length) {
    return `a TLS connection was answered in plain HTTP: ${named.join(', ')} ${named.length > 1 ? 'are' : 'is'} set but wasn't used (a SOCKS proxy, or BITX_NODE_PROXY=off): set an http:// proxy with ${set}`;
  }
  // (no proxy anywhere: nothing to say about one - the error and its stack as they are)
  return null;
}

/** What to do about an error that reads as bit.cloud refusing a request - "the remote scope … was not found" is how
 * its denial shows, or a 401 / 403 (bitx passes its saved login on as BIT_CONFIG_USER_TOKEN: an expired one is
 * refused); null: an error of another kind. The same test as remote.rs' `runtime_auth_hint`. */
function authHint(err, cmd) {
  const text = String((err && (err.stack || err.message)) || err);
  if (!/remote scope .* was not found|unauthori[sz]ed|forbidden|(^|[^a-z0-9])40[13]([^a-z0-9]|$)/i.test(text)) return null;
  return `bit.cloud may have refused access (an expired or missing login): try ${cmd} login --refresh-token`;
}

/** A failed aspect load makes Bit recompile the aspect and its env's whole graph with its own compiler,
 * overwriting bitx's output: bitx compiled the workspace already. */
function skipCompileCascade(bitDir) {
  try {
    const wc = require(require.resolve('@teambit/compiler/dist/workspace-compiler.js', { paths: [bitDir] }));
    (wc.WorkspaceCompiler || wc.default).prototype.onAspectLoadFail = async () => false;
  } catch {}
}
