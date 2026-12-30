// bitx: what an env records on a component's snap (env type and icon, dev patterns, schema, package.json
// changes, preview settings, planned build tasks), asked from the env itself through the installed Bit
// runtime. bitx runs this once per env version, the first time a component on that env is snapped, and
// caches the answer.
// A throwaway workspace holds one probe component on the env; the real workspace's node_modules
// provides the runtime and the env, and its scope's objects the env's component (not fetched from its remote).
// argv: <bit package dir> <node_modules dir> <env id@version> <probe main file name> [the workspace's scope objects dir]
'use strict';
const fs = require('fs');
const os = require('os');
const path = require('path');

const WANTED = ['teambit.envs/envs', 'teambit.component/dev-files', 'teambit.semantics/schema', 'teambit.pkg/pkg', 'teambit.preview/preview'];

async function main() {
  const [bitDir, nodeModules, env, mainFile, scopeObjects] = process.argv.slice(2);
  // (deps_cache_guard.js is appended: a sandbox running as root that may not chown keeps writing Bit's objects)
  tolerateChownRefusal();
  const startDir = process.cwd();
  const envBare = env.split('@').slice(0, env.startsWith('@') ? 2 : 1).join('@');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'bitx-env-'));
  try {
    fs.writeFileSync(
      path.join(dir, 'workspace.jsonc'),
      JSON.stringify({
        'teambit.workspace/workspace': { name: 'probe', defaultScope: 'probe.scope' },
        'teambit.dependencies/dependency-resolver': { packageManager: 'teambit.dependencies/pnpm', rootComponents: false, policy: {} },
      })
    );
    fs.writeFileSync(
      path.join(dir, '.bitmap'),
      JSON.stringify({
        probe: {
          name: 'probe',
          scope: '',
          version: '',
          defaultScope: 'probe.scope',
          mainFile,
          rootDir: 'probe',
          config: { [env]: {}, 'teambit.envs/envs': { env: envBare } },
        },
        '$schema-version': '17.0.0',
      })
    );
    fs.mkdirSync(path.join(dir, 'probe'));
    fs.writeFileSync(path.join(dir, 'probe', mainFile), 'export const probe = 1;\n');
    fs.mkdirSync(path.join(dir, '.bit'), { recursive: true });
    if (scopeObjects && fs.existsSync(scopeObjects)) fs.symlinkSync(scopeObjects, path.join(dir, '.bit', 'objects'), 'junction');
    else fs.mkdirSync(path.join(dir, '.bit', 'objects'));
    // (with their index: without one Bit reads every object in the scope to build it)
    if (scopeObjects) {
      try { fs.copyFileSync(path.join(scopeObjects, '..', 'index.json'), path.join(dir, '.bit', 'index.json')); } catch {}
    }
    // (and the workspace's remotes: a self-hosted scope it names)
    let remotes = {};
    try { remotes = JSON.parse(fs.readFileSync(path.join(scopeObjects, '..', 'scope.json'), 'utf8')).remotes || {}; } catch {}
    fs.writeFileSync(
      path.join(dir, '.bit', 'scope.json'),
      JSON.stringify({ name: 'probe-local', remotes, lanes: { current: 'main', tracking: [], new: [] } })
    );
    fs.symlinkSync(nodeModules, path.join(dir, 'node_modules'), 'junction');
    process.chdir(dir);

    // (deps_cache_guard.js is appended: Bit's dependencies cache as this runtime would write it)
    guardDependenciesCache(bitDir);
    // (a local Version's missing files: fetched as Bit loads it, not a failed load)
    fetchMissingSources(bitDir);
    // (an old aspect env's `babelCompiler.createTask()`: it loads, so its data is its own, not NonLoadedEnv)
    shimBabelCreateTask();
    refuseScopeCapsulesOffline(bitDir);
    const { loadBit } = require(path.join(bitDir, 'dist', 'load-bit.js'));
    const harmony = await loadBit(dir);
    const workspace = harmony.get('teambit.workspace/workspace');
    const builder = harmony.get('teambit.pipelines/builder');
    // (by its full id: a name alone isn't a component id to every env's code)
    const id = await workspace.resolveComponentId('probe.scope/probe');
    const component = await workspace.get(id);
    // an env that didn't load leaves the component on Bit's default env: not an answer about this one
    const loaded = String(harmony.get('teambit.envs/envs').getEnvId(component) || '');
    if (loaded !== envBare && !loaded.startsWith(`${envBare}@`)) throw new Error(`${env} didn't load (Bit fell back to ${loaded || 'no env'})`);
    const out = { aspects: {}, plannedTasks: [] };
    for (const entry of component.state.aspects.entries) {
      const name = entry.id.toStringWithoutVersion();
      if (WANTED.includes(name)) out.aspects[name] = entry.data || {};
    }
    const planned = builder.getPlannedTasks([component], 'snap').get(id.toString()) || [];
    out.plannedTasks = planned.map((t) => ({ taskId: t.taskId, taskName: t.taskName, taskDescription: t.taskDescription }));
    process.stdout.write(JSON.stringify(out));
  } finally {
    // (out of the probe first: Windows can't remove a process's current directory; and its links - node_modules, the
    // scope's objects - unlinked, never descended into)
    try { process.chdir(startDir); } catch { process.chdir(os.tmpdir()); }
    for (const link of [path.join(dir, 'node_modules'), path.join(dir, '.bit', 'objects')]) {
      try { if (fs.lstatSync(link).isSymbolicLink()) fs.unlinkSync(link); } catch {}
    }
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

main().catch((err) => {
  process.stderr.write(`${(err && err.stack) || err}\n`);
  process.exit(1);
});
