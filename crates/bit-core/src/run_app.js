// bitx run: start one app in the installed Bit runtime. bitx already found the app and compiled the
// workspace, so this skips what legacy `bit run` does first (loading every workspace component to find
// apps by file pattern): only the app's component is loaded as an aspect, then its app type runs it.
// argv: <bit package dir> <workspace root> <app component id> <app name> [port]
// (runtime_harness.js and deps_cache_guard.js are prepended: path, Module, redirectEnvRoots, redirectAspectCapsules,
// guardDependenciesCache, skipCompileCascade)

// the command name bitx runs as (`bit` or `bitx`), for the commands a message tells to run
const BIT_CMD = process.env.BITX_COMMAND_NAME === 'bit' ? 'bit' : 'bitx';

async function main() {
  const [bitDir, wsRoot, appId, appName, port] = process.argv.slice(2);
  // (a sandbox running as root that may not chown: Bit's object writes keep working)
  tolerateChownRefusal();
  process.chdir(wsRoot);
  // Bit loads an env from node_modules/.bit_roots/<env>@<version>/node_modules/<package> (legacy install's
  // per-env roots). bitx installs each env version once, in node_modules/.pnpm: those paths resolve there.
  redirectEnvRoots(path.join(wsRoot, 'node_modules'));
  redirectAspectCapsules(path.join(wsRoot, 'node_modules'));
  guardDependenciesCache(bitDir);
  fetchMissingSources(bitDir);
  shimBabelCreateTask();
  skipCompileCascade(bitDir);
  skipStoreInPollingWatch();
  const t0 = Date.now();
  process.stderr.write(`bitx: loading Bit's framework and ${appName}…\n`);
  const took = () => `${((Date.now() - t0) / 1000).toFixed(1)}s`;
  logLine(`run: loading Bit's framework (${bitDir})`);
  const { loadBit } = require(path.join(bitDir, 'dist', 'load-bit.js'));
  const harmony = await loadBit(wsRoot);
  logLine(`run: Bit's framework and the workspace loaded (${took()})`);
  const workspace = harmony.get('teambit.workspace/workspace');
  const application = harmony.get('teambit.harmony/application');
  const id = await workspace.resolveComponentId(appId);
  // an app type registered by an installed aspect (not a workspace component, not in workspace.jsonc): Bit knows
  // only the types of aspects it loaded, so the app's file matches no type until that aspect is loaded. (An app
  // configuring that aspect on itself gets it loaded with its extensions below anyway; one that only imports it
  // doesn't.) bitx passes it at its installed version (`scope/name@version`): a bare id of a component outside the
  // workspace stays versionless through resolveComponentId, so Bit would load the scope's latest, importing it from
  // the remote. A failure here is logged: loading the app reports what is wrong.
  const typeAspect = process.env.BITX_RUN_TYPE_ASPECT;
  if (typeAspect) {
    try {
      await workspace.loadAspects([typeAspect], true, 'bitx run');
      logLine(`run: ${typeAspect}, which registers ${appName}'s app type, loaded (${took()})`);
    } catch (e) {
      logLine(`run: ${typeAspect}, which registers ${appName}'s app type, failed to load: ${(e && e.message) || e}`);
    }
  }
  // only this app, not every component (ApplicationMain.listAppsComponents' poolIds)
  const loaded = await application.loadAllAppsAsAspects([id]);
  if (!loaded.length) throw new Error(`${appId} could not be loaded as an app (its env may not be installed: run ${BIT_CMD} install)`);
  logLine(`run: ${appName} and its aspects loaded (${took()})`);
  process.stderr.write(`bitx: ${appName} loaded in ${((Date.now() - t0) / 1000).toFixed(1)}s, preparing its env…\n`);
  // build the app context from the component we already know (ApplicationMain.runApp looks the app up
  // through its slots, which picks the wrong component when only this app is loaded)
  const app = application.listApps().find((a) => a.name === appName);
  if (!app) throw new Error(await whyNotRegistered(workspace, application, id, appId, appName));
  await setComponentPathsRegExps(workspace, bitDir);
  const component = await workspace.get(id);
  const envs = harmony.get('teambit.envs/envs');
  const env = await envs.createEnvironment([component]);
  const res = await env.run(application.appService);
  const envContext = res.results[0].data;
  logLine(`run: ${appName}'s env ready (${took()})`);
  const { AppContext } = require(path.join(path.dirname(require.resolve('@teambit/application', { paths: [bitDir] })), 'app-context.js'));
  const context = new AppContext(
    appName,
    harmony,
    true,
    component,
    workspace.path,
    envContext,
    await workspace.getComponentPackagePath(component),
    // like legacy's `bit run` (port: +exactPort): NaN without --port, so the app type picks from its range
    port ? Number(port) : NaN,
    // `--args`: the arguments passed to the app
    process.env.BITX_RUN_ARGS || undefined,
    workspace.componentDir(component.id)
  );
  process.stderr.write(`bitx: ${appName} ready in ${((Date.now() - t0) / 1000).toFixed(1)}s, starting its dev server…\n`);
  logLine(`run: starting ${appName}'s dev server (${took()})`);
  const listened = recordListeningPorts();
  let instance;
  try {
    instance = await app.run(context);
  } finally {
    listened.stop();
  }
  const asked = typeof instance === 'number' ? instance : instance && instance.port;
  const p = servedPort(asked, listened.ports);
  if (p !== asked) logLine(`run: ${appName}'s app type asked for port ${asked}; its server listens on ${p} (the port was taken)`);
  logLine(`run: ${appName} ${p ? `is running on port ${p}` : 'started'} (${took()})`);
  if (p) process.stderr.write(`bitx: ${appName} is running on http://localhost:${p} (${((Date.now() - t0) / 1000).toFixed(1)}s)\n`);
  // like legacy `bit run`: the browser opens on the app (unless --no-browser)
  if (p && process.env.BITX_RUN_OPEN === '1') {
    const url = `http://localhost:${p}`;
    const [cmd, args] = process.platform === 'darwin' ? ['open', [url]] : process.platform === 'win32' ? ['cmd', ['/c', 'start', '', url]] : ['xdg-open', [url]];
    // (no browser - a container without xdg-open: spawn reports it as an 'error' event, which crashed the app when
    // nothing listened; legacy's `open` package turns it into a handled rejection)
    try {
      const child = require('child_process').spawn(cmd, args, { stdio: 'ignore', detached: true });
      child.on('error', () => {});
      child.unref();
    } catch {}
  }
}

/**
 * The servers this process starts listening with until `stop()`, and the ports of those still listening then: what an
 * app type's dev server serves on. Vite, its port taken, listens on the next free one - while the app type returns
 * the port it asked for. (Still listening: Vite probes each port with servers it closes right away, one of them
 * succeeding on the taken port when only another address family has it.)
 */
function recordListeningPorts() {
  const net = require('net');
  const listen = net.Server.prototype.listen;
  const servers = new Set();
  net.Server.prototype.listen = function (...args) {
    servers.add(this);
    return listen.apply(this, args);
  };
  const out = { ports: [] };
  out.stop = () => {
    net.Server.prototype.listen = listen;
    for (const s of servers) {
      try {
        const a = s.listening && s.address();
        if (a && typeof a === 'object' && !out.ports.includes(a.port)) out.ports.push(a.port);
      } catch {}
    }
  };
  return out;
}

/**
 * The port the app is served on: the one its app type returned, unless no server of the run listens there and one
 * does just above it (Vite moving off a taken port: the next free one, a few ports up) - then that one. A server on an
 * unrelated port (an HMR socket of its own) is never taken for the app's.
 */
function servedPort(asked, ports) {
  if (!asked || ports.includes(asked)) return asked;
  const moved = ports.filter((p) => p > asked && p <= asked + 100).sort((a, b) => a - b);
  return moved.length ? moved[0] : asked;
}

/**
 * The workspace components' packages, left out of the dev server's webpack snapshot (managedPaths): their dist
 * changes while the app runs. Bit's Workspace.setComponentPathsRegExps gets their names by loading every workspace
 * component - 11s of a 21s start on a workspace of 528 components, the whole of what bitx logged as the env getting
 * ready. bitx passes the names instead (BITX_RUN_PACKAGES: a JSON file), and the pattern is built the way Bit
 * builds it. Without the file or Bit's pattern helper, Bit's own method.
 */
async function setComponentPathsRegExps(workspace, bitDir) {
  let packages = null;
  let excluder = null;
  try {
    packages = JSON.parse(require('fs').readFileSync(process.env.BITX_RUN_PACKAGES, 'utf8'));
    const ws = path.dirname(require.resolve('@teambit/workspace', { paths: [bitDir] }));
    excluder = require(require.resolve('@teambit/dependencies.modules.packages-excluder', { paths: [ws] }));
  } catch {}
  if (!Array.isArray(packages) || !excluder || typeof excluder.generateNodeModulesPattern !== 'function' || !excluder.PatternTarget) {
    return workspace.setComponentPathsRegExps();
  }
  if (!packages.length) {
    workspace.componentPathsRegExps = [];
    return;
  }
  const pm = workspace.dependencyResolver && workspace.dependencyResolver.packageManagerName;
  const isPnpmEnabled = typeof pm === 'undefined' || pm.includes('pnpm');
  const pattern = excluder.generateNodeModulesPattern({ packages, target: excluder.PatternTarget.WEBPACK, isPnpmEnabled });
  workspace.componentPathsRegExps = [new RegExp(pattern)];
}

/**
 * The app's dev server watching by polling (@teambit/webpack.webpack-dev-server's dev config sets
 * `watchOptions.poll: true`) stats every module it built every few seconds - most of them in the package store
 * (node_modules/.pnpm, Bit's runtime in ~/.bitx/runtime), which doesn't change while the app runs: ~55% of a core
 * idle on a 528-component workspace. A polling watch leaves the store out (`watchOptions.ignored`); the workspace's
 * component packages (node_modules/<package>, the .bit_roots copies) and sources are polled as before. Every
 * webpack the app loads: its Compiler's watch (webpack-dev-middleware passes the config's watchOptions there).
 */
function skipStoreInPollingWatch() {
  const patched = new WeakSet();
  const load = Module._load;
  Module._load = function () {
    const exported = load.apply(this, arguments);
    const proto = exported && typeof exported === 'function' && exported.Compiler && exported.Compiler.prototype;
    if (proto && typeof proto.watch === 'function' && !patched.has(proto)) {
      patched.add(proto);
      const watch = proto.watch;
      proto.watch = function (watchOptions, handler) {
        return watch.call(this, watchOptionsSkippingStore(watchOptions), handler);
      };
    }
    return exported;
  };
}

// (preview_host.js has the same, for bitx start's dev servers)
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
  return Object.assign({}, o, { ignored });
}

/**
 * why the app didn't register: Bit loads app plugins with throwOnError off and only logs a failure (a missing
 * dist/x.bit-app.js, an import that throws), so the plugin is loaded again with errors on to get the real one. Else
 * the names it does register (a name that isn't the one bitx found).
 */
async function whyNotRegistered(workspace, application, id, appId, appName) {
  let cause = null;
  try {
    await workspace.loadAspects([id.toString()], true, 'bitx run');
  } catch (e) {
    cause = e;
  }
  // (Bit remembers a plugin that failed and doesn't load it again: its compiled app files are imported here instead)
  if (!cause) {
    try {
      const component = await workspace.get(id);
      const dist = path.join(await workspace.getComponentPackagePath(component), 'dist');
      const fs = require('fs');
      const plugins = fs.existsSync(dist) ? fs.readdirSync(dist).filter((f) => /\.[a-z0-9-]+-app\.[cm]?js$/.test(f)) : [];
      if (!plugins.length) cause = new Error(`${path.relative(workspace.path, dist)} has no compiled app file (*.bit-app.js)`);
      for (const f of plugins) {
        if (cause) break;
        try {
          await import(require('url').pathToFileURL(path.join(dist, f)).href);
        } catch (e) {
          cause = e;
        }
      }
    } catch (e) {
      cause = e;
    }
  }
  if (cause) {
    const msg = String((cause && cause.message) || cause).trim();
    const missing = (cause && /MODULE_NOT_FOUND/.test(String(cause.code))) || /Cannot find (module|package)|no compiled app file|dist[\\/]/.test(msg);
    return `app ${appName} (${appId}) failed to load: ${msg}${missing ? `\n(compiled output is missing: run ${BIT_CMD} compile, and fix what it reports)` : ''}`;
  }
  const names = application.listApps().map((a) => a.name).filter(Boolean);
  const own = typeof application.listAppsById === 'function' ? (application.listAppsById(id) || []).map((a) => a.name) : [];
  if (own.length) return `${appId} registers its app as ${own.map((n) => `"${n}"`).join(', ')}, not "${appName}"`;
  return `app ${appName} isn't registered by ${appId}: its plugin loaded without registering an app${names.length ? ` (apps registered: ${names.join(', ')})` : ''} - run ${BIT_CMD} compile ${appId} if its dist is stale`;
}

// whatever the app forked goes with it, however this process exits: an app type's own 'exit' hooks stop its server
// runner, but not every one has them, and a dev server's workers would serve on, reparented. Its descendants get a
// SIGTERM (Unix: ps lists them; synchronous, as 'exit' listeners must be)
process.on('exit', () => {
  if (process.platform === 'win32') return;
  try {
    const rows = require('child_process').execFileSync('ps', ['-A', '-o', 'pid=,ppid='], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] });
    const children = new Map();
    for (const row of rows.split('\n')) {
      const [pid, ppid] = row.trim().split(/\s+/).map(Number);
      if (pid && ppid) children.set(ppid, [...(children.get(ppid) || []), pid]);
    }
    const all = [];
    const walk = (pid) => (children.get(pid) || []).forEach((c) => { all.push(c); walk(c); });
    walk(process.pid);
    for (const pid of all) {
      try { process.kill(pid, 'SIGTERM'); } catch {}
    }
  } catch {}
});

// the process that started this one (bitx) gone - killed with SIGKILL, or its own parent died with it - and the
// app would serve on its own, reparented: exit, so the app type's 'exit' hooks stop what it forked
{
  const parent = process.ppid;
  const watchdog = setInterval(() => {
    let gone = process.ppid !== parent;
    if (!gone) {
      try {
        process.kill(parent, 0);
      } catch (e) {
        gone = !e || e.code !== 'EPERM';
      }
    }
    if (gone) process.exit(129);
  }, 1000);
  watchdog.unref();
}

// stopped by a signal (bitx forwards a kill; a closed terminal): exit through process.exit, so the app type's 'exit'
// hooks run - they stop the processes it forked (a node app's server runner), which a signal's default action skips
for (const [sig, code] of [['SIGTERM', 143], ['SIGHUP', 129], ['SIGINT', 130]]) process.once(sig, () => process.exit(code));

main().catch((err) => {
  const first = String((err && err.message) || err).split('\n')[0];
  logLine(`run: failed: ${first}`);
  // a request failing on the network's proxy, or refused by bit.cloud: what to do, not Bit's stack (in bitx.log)
  const hint = networkHint(err, BIT_CMD) || authHint(err, BIT_CMD);
  if (hint) {
    logLine(`run: ${(err && err.stack) || err}`);
    process.stderr.write(`${BIT_CMD} run failed: ${first}\n  hint: ${hint}\n`);
  } else {
    process.stderr.write(`${BIT_CMD} run failed: ${(err && err.stack) || err}\n`);
  }
  process.exit(1);
});
