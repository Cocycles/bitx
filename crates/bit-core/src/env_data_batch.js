// bitx: env_data.js for many envs at once - one throwaway workspace with a probe component per env, Bit's
// runtime loaded once, each env asked what it records on a snap (env data, dev patterns, schema, package.json
// changes, preview settings, planned build tasks). An env given without a version loads from the workspace's
// node_modules (a workspace env, as compiled there).
// The probe loads each env the way the real workspace does, offline: from the workspace's node_modules (Bit's
// root-components layout, redirected to where bitx installed it) with the workspace's own scope objects, so Bit
// never fetches the env from its remote (its dists, or the component itself when the probe's scope is empty).
// The workspace's components are the probe's too (their directories linked): a workspace env loads as a workspace
// component, as in the workspace, with the workspace components it extends or depends on - a new env, or one at a
// snap no scope has, can't be loaded from a scope.
// argv: <bit package dir> <node_modules dir> <jobs json file: [{ key, env, mainFile, package? }]> [probe workspace dir]
// [the workspace's scope objects dir, or ""] [workspace json file: { root, entries: { <.bitmap key>: entry }, variants }]
// [answers file]; writes a line `{ key, data }` per job (data: what the env records, or { error }) to the answers file
// (appended synchronously, so a process that dies or exits early keeps what it answered), else to stdout.
// `package`: a workspace env's package name - installed as a link to its compiled directory, not in .pnpm
'use strict';
const fs = require('fs');
const os = require('os');
const path = require('path');

const WANTED = ['teambit.envs/envs', 'teambit.component/dev-files', 'teambit.semantics/schema', 'teambit.pkg/pkg', 'teambit.preview/preview'];

const Module = require('module');

// the same harness as run_app.js: Bit looks for envs under node_modules/.bit_roots (legacy's per-env roots),
// which bitx doesn't create - those requires resolve to where bitx installed each env (a root that exists, from
// legacy's install, stays); and a failed aspect load must not make Bit recompile the workspace
/** `.bit_roots/<dir>/node_modules/<pkg>/<rest>` → `<pkg>@<version>` as bitx installed it (.pnpm), with its build */
function redirectEnvRoots(nm, workspacePackages = new Set()) {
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
    // (a workspace env: the workspace's own build, at whatever version it's installed)
    const linked = workspacePackages.has(pkg) && fs.existsSync(path.join(nm, pkg)) ? path.join(nm, pkg) : null;
    const dir = dirs.find((d) => fs.existsSync(path.join(d, 'dist'))) || dirs[0] || linked;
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
      // a root legacy's install laid out is loaded as it is, as legacy does (getRuntimeModulePath): through its link
      // to the package's injected copy, whose dependencies its config resolves from
      const laidOut = nmDir === 'node_modules' && pkg && fs.existsSync(path.join(request.slice(0, i + marker.length), dirName, 'node_modules', pkg, 'package.json'));
      const dir = !laidOut && nmDir === 'node_modules' && pkg && version && locate(pkg, version);
      if (dir) request = path.join(dir, ...parts.slice(scoped ? 4 : 3));
    }
    return resolve.call(this, request, ...rest);
  };
}

/**
 * Removes the probe workspace. Its links (node_modules, the scope's objects, the workspace's component directories -
 * junctions on Windows) are unlinked first, never descended into: what they point at is the user's workspace.
 */
function removeProbe(dir) {
  const unlinkLinks = (d) => {
    let entries;
    try { entries = fs.readdirSync(d, { withFileTypes: true }); } catch { return; }
    for (const e of entries) {
      const p = path.join(d, e.name);
      let st;
      try { st = fs.lstatSync(p); } catch { continue; }
      if (st.isSymbolicLink()) fs.unlinkSync(p);
      else if (st.isDirectory()) unlinkLinks(p);
    }
  };
  unlinkLinks(dir);
  fs.rmSync(dir, { recursive: true, force: true });
}

// the envs' own code may print: keep stdout for the answers
const protocol = process.stdout.write.bind(process.stdout);
process.stdout.write = process.stderr.write.bind(process.stderr);
console.log = console.info = console.warn = console.debug = (...a) => process.stderr.write(a.join(' ') + '\n');

// where a probe's time goes (ms since the process started), sent with each answer: `setup` (the probe workspace
// written), `boot` (Bit's runtime and the probe workspace loaded), then per env `get` (the probe component loaded,
// with its env) and `done`
const timings = { setup: 0, boot: 0 };
const T0 = Date.now();
const since = () => Date.now() - T0;

async function main() {
  const [bitDir, nodeModules, jobsFile, probeDir, scopeObjects, workspaceFile, answersFile] = process.argv.slice(2);
  // (deps_cache_guard.js is appended: a sandbox running as root that may not chown keeps writing Bit's objects)
  tolerateChownRefusal();
  // (the probe workspace is the cwd while Bit loads; it's left before the probe is removed - Windows can't remove a
  // process's current directory)
  const startDir = process.cwd();
  const jobs = JSON.parse(fs.readFileSync(jobsFile, 'utf8'));
  redirectEnvRoots(nodeModules, new Set(jobs.map((j) => j.package).filter(Boolean)));
  refuseScopeCapsulesOffline(bitDir);
  try {
    const wc = require(require.resolve('@teambit/compiler/dist/workspace-compiler.js', { paths: [bitDir] }));
    (wc.WorkspaceCompiler || wc.default).prototype.onAspectLoadFail = async () => false;
  } catch {}
  // Bit keeps the capsules it loads workspace envs from per workspace path: a stable probe dir reuses them
  // (a fresh temp dir installs every env's capsule again)
  let dir;
  if (probeDir) {
    removeProbe(probeDir);
    fs.mkdirSync(probeDir, { recursive: true });
    dir = probeDir;
  } else {
    dir = fs.mkdtempSync(path.join(os.tmpdir(), 'bitx-envs-'));
  }
  try {
    const ws = workspaceFile ? JSON.parse(fs.readFileSync(workspaceFile, 'utf8')) : {};
    const config = {
      // envs from the root components' dirs (node_modules), not from scope capsules built from their dists
      'teambit.workspace/workspace': { name: 'probe', defaultScope: 'probe.scope', resolveEnvsFromRoots: true },
      'teambit.dependencies/dependency-resolver': { packageManager: 'teambit.dependencies/pnpm', rootComponents: true, policy: {} },
    };
    // the workspace's variants: what configures its components - a workspace env is one by its variant
    // (`"<env dir>": { "teambit.envs/env": {} }`, what `env set` writes), as legacy loads it
    if (ws.variants && typeof ws.variants === 'object') config['teambit.workspace/variants'] = ws.variants;
    fs.writeFileSync(path.join(dir, 'workspace.jsonc'), JSON.stringify(config));
    const bitmap = { '$schema-version': '17.0.0' };
    const workspaceIds = new Set();
    if (ws.entries) {
      // shallowest first: a component nested in another's directory is reached through that one's link
      const linked = new Set();
      for (const [key, entry] of Object.entries(ws.entries || {}).sort((a, b) => String(a[1].rootDir).length - String(b[1].rootDir).length)) {
        const rootDir = String(entry.rootDir || '');
        if (!rootDir || rootDir === '.' || path.isAbsolute(rootDir) || rootDir.split(/[\\/]/).includes('..') || /^probe\d+$/.test(rootDir)) continue;
        // (a directory nested in a linked one - `x/y` under `x` - is there through that link: linking it again would
        // write into the workspace, or fail)
        const parts = rootDir.split(/[\\/]/).filter((p) => p && p !== '.');
        const viaLink = parts.some((_, n) => n < parts.length - 1 && linked.has(parts.slice(0, n + 1).join('/')));
        if (!viaLink && !linked.has(parts.join('/'))) {
          fs.mkdirSync(path.dirname(path.join(dir, ...parts)), { recursive: true });
          try {
            fs.symlinkSync(path.join(ws.root, ...parts), path.join(dir, ...parts), 'junction');
            linked.add(parts.join('/'));
          } catch (err) {
            // (there already - through a link this check didn't see: the component is reachable)
            if (!err || err.code !== 'EEXIST') throw err;
            linked.add(parts.join('/'));
          }
        }
        bitmap[key] = entry;
        workspaceIds.add(`${entry.scope || entry.defaultScope}/${entry.name || key}`);
      }
    }
    jobs.forEach((job, i) => {
      const name = `probe${i}`;
      const envBare = job.env.split('@').slice(0, job.env.startsWith('@') ? 2 : 1).join('@');
      // (a workspace env is configured by its id, as the workspace's components have it)
      const envKey = workspaceIds.has(envBare) ? envBare : job.env;
      bitmap[name] = { name, scope: '', version: '', defaultScope: 'probe.scope', mainFile: job.mainFile, rootDir: name, config: { [envKey]: {}, 'teambit.envs/envs': { env: envBare } } };
      fs.mkdirSync(path.join(dir, name));
      fs.writeFileSync(path.join(dir, name, job.mainFile), 'export const probe = 1;\n');
    });
    fs.writeFileSync(path.join(dir, '.bitmap'), JSON.stringify(bitmap));
    // the workspace's objects: the envs' components as the workspace has them (an empty scope fetches each env from
    // its remote, which fails offline). Read only - anything missing Bit would import, as in the workspace itself
    fs.mkdirSync(path.join(dir, '.bit'), { recursive: true });
    if (scopeObjects && fs.existsSync(scopeObjects)) fs.symlinkSync(scopeObjects, path.join(dir, '.bit', 'objects'), 'junction');
    else fs.mkdirSync(path.join(dir, '.bit', 'objects'));
    // ...with its index of those objects: without one Bit builds it by reading every object in the scope (minutes in
    // a big workspace's scope, and in every probe). A copy: Bit rewrites it as it imports
    if (scopeObjects) {
      try { fs.copyFileSync(path.join(scopeObjects, '..', 'index.json'), path.join(dir, '.bit', 'index.json')); } catch {}
    }
    // (and its remotes: a scope the workspace names - a self-hosted one - is where its envs' missing objects are)
    let remotes = {};
    try { remotes = JSON.parse(fs.readFileSync(path.join(scopeObjects, '..', 'scope.json'), 'utf8')).remotes || {}; } catch {}
    fs.writeFileSync(path.join(dir, '.bit', 'scope.json'), JSON.stringify({ name: 'probe-local', remotes, lanes: { current: 'main', tracking: [], new: [] } }));
    fs.symlinkSync(nodeModules, path.join(dir, 'node_modules'), 'junction');
    process.chdir(dir);

    // (deps_cache_guard.js is appended: Bit's dependencies cache as this runtime would write it)
    guardDependenciesCache(bitDir);
    // (a local Version's missing files: fetched as Bit loads it, not a failed load)
    fetchMissingSources(bitDir);
    // (an old aspect env's `babelCompiler.createTask()`: it loads, so its data is its own, not NonLoadedEnv)
    shimBabelCreateTask();
    timings.setup = since();
    const { loadBit } = require(path.join(bitDir, 'dist', 'load-bit.js'));
    const harmony = await loadBit(dir);
    timings.boot = since();
    const workspace = harmony.get('teambit.workspace/workspace');
    const builder = harmony.get('teambit.pipelines/builder');
    const envs = harmony.get('teambit.envs/envs');
    // each answer on its own line as soon as it's known: a later probe crashing the process loses nothing
    const started = Date.now();
    let jobTimings = {};
    const answer = (key, data) => {
      const line = `${JSON.stringify({ key, ms: Date.now() - started, t: { ...timings, ...jobTimings, done: since() }, data })}\n`;
      if (answersFile) fs.appendFileSync(answersFile, line);
      else protocol(line);
    };
    for (let i = 0; i < jobs.length; i += 1) {
      try {
        // (by its full id: a name alone isn't a component id to every env's code)
        jobTimings = { start: since() };
        const id = await workspace.resolveComponentId(`probe.scope/probe${i}`);
        const component = await workspace.get(id);
        jobTimings.get = since();
        // an env that didn't load leaves the component on Bit's default env: its answer would be that env's
        const envBare = jobs[i].env.split('@').slice(0, jobs[i].env.startsWith('@') ? 2 : 1).join('@');
        const loaded = String(envs.getEnvId(component) || '');
        if (loaded !== envBare && !loaded.startsWith(`${envBare}@`)) {
          const failures = (component.state.issues.toObjectIncludeDataAsString?.() || [])
            .filter((issue) => ['NonLoadedEnv', 'LoadFailures'].includes(issue.type))
            .map((issue) => (issue.dataAsString || '').trim())
            .filter(Boolean);
          throw new Error(`the env didn't load (Bit fell back to ${loaded || 'no env'})${failures.length ? `: ${failures.join('; ')}` : ''}`);
        }
        const out = { aspects: {}, plannedTasks: [] };
        for (const entry of component.state.aspects.entries) {
          const name = entry.id.toStringWithoutVersion();
          if (WANTED.includes(name)) out.aspects[name] = entry.data || {};
        }
        const planned = builder.getPlannedTasks([component], 'snap').get(id.toString()) || [];
        out.plannedTasks = planned.map((t) => ({ taskId: t.taskId, taskName: t.taskName, taskDescription: t.taskDescription }));
        // what an env component records about itself (envs' getEnvSelfDescriptor): its descriptor and services
        try {
          const envDef = envs.getEnvFromComponent(component) || envs.calculateEnv(component);
          const descriptor = envDef && (await envs.getEnvDescriptorFromEnvDef(envDef));
          if (descriptor) out.self = { ...descriptor, services: await (await envs.getServices(envDef)).toObject() };
        } catch {}
        answer(jobs[i].key, out);
      } catch (err) {
        // (offline: a capsule install refused in this process is what kept the env from loading - Bit reports it as
        // the env not loading, without the reason: said, so bitx knows the env was unavailable, not that it failed)
        const refused = Array.from(new Set(global.__bitxOfflineRefusals || []));
        answer(jobs[i].key, { error: String((err && err.message) || err) + (refused.length ? ` (${refused.join('; ')})` : '') });
      }
    }
  } finally {
    try { process.chdir(startDir); } catch { process.chdir(os.tmpdir()); }
    // (a probe dir left behind is removed by the next probe of the env; the answers are what matter)
    try { removeProbe(dir); } catch (err) { process.stderr.write(`bitx: removing the probe workspace ${dir}: ${err && err.message}\n`); }
  }
}

main().catch((err) => {
  process.stderr.write(`${(err && err.stack) || err}\n`);
  process.exit(1);
});
