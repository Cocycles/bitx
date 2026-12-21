// @bit-no-check - runs inside Bit's runtime (required from its install): not bit-core's own dependencies
// bitx build pipeline host: runs legacy's build pipeline (Bit's own builder: the env's build/snap/tag pipelines,
// their order and phases, pre-build and post-build, skips after a failed dependency, the artifacts) on bitx's
// capsules - per-component dirs bitx prepared (the component's files and package.json, its dependencies resolved
// from the workspace's install) - instead of isolating and installing capsules. bitx runs the tasks it has native
// implementations of itself: the host asks it per task (`plan`), and each native task's execute calls back into
// bitx (`native`).
// Protocol: JSON lines. bitx sends {"type":"run", …}; the host may send {"type":"plan"|"native", …} and reads one
// answer line for each; it ends with {"type":"result", …} (or {"type":"error"}, with the tasks that completed before
// the throw and the task that threw).
'use strict';
const fs = require('fs');
const path = require('path');
const readline = require('readline');

// legacy's hookRequire, for what aspects load: their UI code requires styles (legacy returns {})
{
  const Module = require('module');
  const origRequire = Module.prototype.require;
  Module.prototype.require = function (id) {
    if (typeof id === 'string' && (id.endsWith('.scss') || id.endsWith('.css') || id.endsWith('.less') || id === 'reset-css')) return {};
    return origRequire.call(this, id);
  };
}

// stdout carries the protocol: whatever Bit and the tasks print goes to stderr (the user's terminal). A process a
// task runs with inherited stdio (npm publish) still writes to stdout: each message starts on a line of its own, and
// bitx passes the other lines through
const protocol = process.stdout.write.bind(process.stdout);
process.stdout.write = process.stderr.write.bind(process.stderr);
const send = (msg) => protocol('\n' + JSON.stringify(msg).replace(/\u2028/g, '\\u2028').replace(/\u2029/g, '\\u2029') + '\n');
const flushThenExit = (msg, code) => {
  // Node's compile cache (bitx turns it on) is written at exit: written first, bitx stops the host once it has the result
  try {
    require('module').flushCompileCache?.();
  } catch {}
  protocol('\n' + JSON.stringify(msg).replace(/\u2028/g, '\\u2028').replace(/\u2029/g, '\\u2029') + '\n', () => exit(code));
};

// stdin carries bitx's lines: a process a task runs never gets it (npm publish runs with stdio 'inherit'). It would
// read bitx's answers away from the host; and on Windows a child sharing the pipe the host is reading hangs as it
// starts (npm publish never got past its startup). An inherited stdin becomes 'ignore'.
{
  const childProcess = require('child_process');
  const noStdin = (options) => {
    if (!options || options.stdio === undefined) return options;
    if (options.stdio === 'inherit') return { ...options, stdio: ['ignore', 'inherit', 'inherit'] };
    if (Array.isArray(options.stdio) && (options.stdio[0] === 'inherit' || options.stdio[0] === 0 || options.stdio[0] === process.stdin)) {
      return { ...options, stdio: ['ignore', ...options.stdio.slice(1)] };
    }
    return options;
  };
  for (const name of ['spawn', 'spawnSync']) {
    const orig = childProcess[name];
    childProcess[name] = function (command, args, options) {
      if (Array.isArray(args)) return orig.call(this, command, args, noStdin(options));
      return orig.call(this, command, noStdin(args), options);
    };
  }
}

// incoming lines: the first is the job, the rest answer the host's questions in order
const waiting = [];
const lines = [];
readline.createInterface({ input: process.stdin }).on('line', (line) => {
  const next = waiting.shift();
  if (next) next(line);
  else lines.push(line);
});
function nextLine() {
  if (lines.length) return Promise.resolve(lines.shift());
  return new Promise((resolve) => waiting.push(resolve));
}
async function ask(msg) {
  send(msg);
  return JSON.parse(await nextLine());
}

// an error with no text still fails its component (the builder counts it): it must say something, or the build
// reports a failure nobody can see
const NO_MESSAGE = "bitx: the task failed this component without an error message (the build's output log may say why)";
function errorText(e) {
  let text;
  if (typeof e === 'string') text = e;
  else if (e instanceof Error || (e && typeof e.message === 'string')) text = e.message;
  else if (e && typeof e === 'object') {
    try {
      text = JSON.stringify(e);
    } catch {}
    if (text === '{}') text = undefined;
  } else if (e !== undefined && e !== null) text = String(e);
  return text && text.trim() ? text : NO_MESSAGE;
}
const TESTER = 'teambit.defender/tester';
// why a tester task didn't run for an env (`job.scriptTested`)
const SCRIPT_TESTED = "its components' own test scripts run instead";
const bare = (id) => id.toStringWithoutVersion();

// what ran before a task threw (legacy's builder rethrows it: the pipeline stops, and its results are lost): the
// pipes the builder ran, which tasks bitx ran natively, and the task that threw - reported with the error. And each
// task the builder judged failed (its "has failed" line, the skips after it), by env: `taskRow` makes sure its
// results say so. And the dependencies outside the build compiled only for their declarations (`compileOnly`, by bare
// id; `compilingDependencies` while their compile runs), their compile errors and env by id (`dependencyErrors`,
// `dependencyEnvs`), and the
// compile tasks of theirs that failed (`dependencyFailures`: each task's env and rows), failed in the build as legacy's
const ran = { pipes: [], planned: new Map(), threw: undefined, failed: new Map(), compileOnly: new Set(), compilingDependencies: false, dependencyErrors: new Map(), dependencyEnvs: new Map(), dependencyFailures: [] };

/** `run` (the builder's executeTask of `task` for `env`), recording whether the builder judged the task failed */
async function judged(pipe, task, env, run) {
  const before = (pipe.failedTasks || []).length;
  try {
    return await run();
  } finally {
    if ((pipe.failedTasks || []).length > before) {
      if (!ran.failed.has(task)) ran.failed.set(task, new Set());
      ran.failed.get(task).add(env.id);
    }
  }
}

/** a task's results as bitx reads them */
function taskRow(t) {
  const components = t.componentsResults.map((r) => ({
    id: bare(r.component.id),
    errors: (r.errors || []).map(errorText),
    warnings: r.warnings || [],
    status: r.status,
  }));
  // a task the builder failed (it printed "has failed" and skipped what depends on it) whose results carry no error -
  // they were moved or dropped on the way - would count as passed: the env summary, the totals and the exit code
  // green while its dependents never ran. Each of its components fails it, saying so
  const failed = ran.failed.has(t.task) && ran.failed.get(t.task).has(t.env.id);
  if (failed && !components.some((c) => c.errors.length)) {
    const why = `bitx: Bit's builder failed the task "${t.task.aspectId}:${t.task.name}" but its results name no error (the build's output log may say why)`;
    if (components.length) for (const c of components) c.errors.push(why);
    else {
      const pipe = ran.pipes.find((p) => p.envsBuildContext && p.envsBuildContext[t.env.id]);
      const seeders = pipe ? [...pipe.envsBuildContext[t.env.id].capsuleNetwork.seedersCapsules] : [];
      for (const c of seeders) components.push({ id: bare(c.component.id), errors: [why], warnings: [], status: undefined });
    }
  }
  return {
    aspectId: t.task.aspectId,
    name: t.task.name,
    description: t.task.description || '',
    env: t.env.id,
    native: !!ran.planned.get(t.task),
    failed,
    notRun: t.notRun,
    startTime: t.startTime,
    endTime: t.endTime,
    components,
  };
}

/**
 * legacy's isolator installs each capsule's dependencies, the env's own among them (a core env's @types/jest): bitx's
 * capsules resolve the workspace's install, so a package dependency it lacks resolves from Bit's runtime instead,
 * linked into the capsules root's node_modules (bitx's own dir: nothing is written into an install)
 */
function linkMissingDependencies(harmony, components, job, bitDir) {
  const depResolver = harmony.get('teambit.dependencies/dependency-resolver');
  const nm = path.join(job.capsulesRootDir, 'node_modules');
  const resolveDir = (name, from) => {
    for (const spec of [`${name}/package.json`, name]) {
      try {
        const file = require.resolve(spec, { paths: [from] });
        let dir = path.dirname(file);
        while (dir !== path.dirname(dir) && !fs.existsSync(path.join(dir, 'package.json'))) dir = path.dirname(dir);
        return dir;
      } catch {}
    }
    return undefined;
  };
  for (const c of components) {
    const capsuleDir = job.capsules[bare(c.id)];
    for (const dep of depResolver.getDependencies(c).toTypeArray('package')) {
      const name = dep.getPackageName ? dep.getPackageName() : dep.id;
      const at = path.join(nm, name);
      if (!name || fs.existsSync(at) || resolveDir(name, capsuleDir)) continue;
      const dir = resolveDir(name, bitDir);
      if (!dir) continue;
      fs.mkdirSync(path.dirname(at), { recursive: true });
      fs.symlinkSync(dir, at, 'junction');
    }
  }
}

/**
 * an env bitx resolves for a component that Bit's runtime couldn't load leaves the component on Bit's default env
 * (teambit.harmony/node): its tasks then fail by the thousand for the wrong reason (a React component compiled as
 * Node). Said once per env, before the pipeline runs, with what to do about it.
 */
function warnUnloadedEnvs(envs, components, expected) {
  const DEFAULT_ENV = 'teambit.harmony/node';
  const noVersion = (id) => String(id).split('@')[0];
  const unloaded = new Map();
  for (const c of components) {
    const want = expected && expected[bare(c.id)];
    if (!want || noVersion(want) === DEFAULT_ENV) continue;
    let got;
    try {
      got = noVersion(envs.getEnv(c).id);
    } catch {}
    if (got && got !== DEFAULT_ENV) continue;
    const env = noVersion(want);
    if (!unloaded.has(env)) unloaded.set(env, []);
    unloaded.get(env).push(bare(c.id));
  }
  for (const [env, ids] of unloaded) {
    const some = ids.slice(0, 3).join(', ') + (ids.length > 3 ? `, and ${ids.length - 3} more` : '');
    const one = ids.length === 1;
    process.stderr.write(
      `⚠ Bit couldn't load the env ${env}, so ${ids.length} component${one ? '' : 's'} (${some}) build${one ? 's' : ''} with ${DEFAULT_ENV} instead and ${one ? 'its' : 'their'} tasks will likely fail for it.\n` +
        `  The env's package is probably missing or out of date in node_modules: run \`${process.env.BITX_COMMAND_NAME === 'bit' ? 'bit' : 'bitx'} install\`, then build again.\n`
    );
  }
}

/**
 * The strongly connected components of a graph, dependencies first (Tarjan's: a node's component is complete once
 * every node it reaches is placed), in `nodes`' order where the graph leaves it open. `edges(n)` lists what n
 * depends on.
 */
function dependenciesFirst(nodes, edges) {
  const index = new Map();
  const low = new Map();
  const stack = [];
  const onStack = new Set();
  const out = [];
  const position = new Map(nodes.map((n, i) => [n, i]));
  const visit = (n) => {
    index.set(n, index.size);
    low.set(n, index.get(n));
    stack.push(n);
    onStack.add(n);
    for (const d of edges(n)) {
      if (!index.has(d)) {
        visit(d);
        low.set(n, Math.min(low.get(n), low.get(d)));
      } else if (onStack.has(d)) {
        low.set(n, Math.min(low.get(n), index.get(d)));
      }
    }
    if (low.get(n) !== index.get(n)) return;
    const scc = [];
    let m;
    do {
      m = stack.pop();
      onStack.delete(m);
      scc.push(m);
    } while (m !== n);
    out.push(scc.sort((a, b) => position.get(a) - position.get(b)));
  };
  for (const n of nodes) if (!index.has(n)) visit(n);
  return out;
}

/**
 * Each component's dependencies on the other components of this build (runtime, dev and peer), by bare id.
 */
function buildDependencies(depResolver, components) {
  const inBuild = new Set(components.map((c) => bare(c.id)));
  const deps = new Map();
  for (const c of components) {
    const ids = depResolver.getDependencies(c).toTypeArray('component').map((d) => bare(d.componentId));
    deps.set(bare(c.id), [...new Set(ids)].filter((id) => id !== bare(c.id) && inBuild.has(id)));
  }
  return deps;
}

/**
 * The components of this build each component reaches through installed packages, not as its own dependency: a
 * registry package depending on a workspace component (an aspect, installed once per workspace: every dependent gets
 * the workspace's copy) resolves to that component's capsule, so the dependent's compile reads the component's
 * declarations - once its compile wrote them. Ordered after it like a dependency (`compileInWaves`), else TypeScript
 * finds no declarations and compiles the component's source under the dependent's options. Read from the capsules'
 * installed packages: each package's dependencies resolved as Node does, from its real path, once per package.
 * `capsuleDirs`: bare id → capsule dir. By bare id.
 */
function reachedThroughPackages(capsuleDirs, deps) {
  const real = (p) => {
    try {
      return fs.realpathSync(p);
    } catch {
      return undefined;
    }
  };
  const byDir = new Map();
  for (const [id, dir] of Object.entries(capsuleDirs || {})) {
    const r = real(dir);
    if (r) byDir.set(r, id);
  }
  const manifest = (dir) => {
    try {
      return JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'));
    } catch {
      return undefined;
    }
  };
  // a dependency `name` of the package at `dir`: Node's lookup up the directories above it
  const resolve = (dir, name) => {
    for (let at = dir; ; at = path.dirname(at)) {
      if (path.basename(at) !== 'node_modules') {
        const r = real(path.join(at, 'node_modules', name));
        if (r) return r;
      }
      if (path.dirname(at) === at) return undefined;
    }
  };
  const names = (pj) => Object.keys({ ...(pj && pj.dependencies), ...(pj && pj.optionalDependencies), ...(pj && pj.peerDependencies) });
  // package dir → the build's components it reaches (a component's capsule ends the walk: what it reaches is its own)
  const memo = new Map();
  const reach = (dir) => {
    if (memo.has(dir)) return memo.get(dir);
    const out = new Set();
    memo.set(dir, out);
    for (const name of names(manifest(dir))) {
      const dep = resolve(dir, name);
      if (!dep) continue;
      if (byDir.has(dep)) out.add(byDir.get(dep));
      else for (const id of reach(dep)) out.add(id);
    }
    return out;
  };
  const reached = new Map();
  for (const [dir, id] of byDir) {
    const direct = new Set(deps.get(id) || []);
    const through = new Set();
    for (const name of names(manifest(dir))) {
      const dep = resolve(dir, name);
      if (!dep || byDir.has(dep)) continue;
      for (const other of reach(dep)) if (other !== id && !direct.has(other)) through.add(other);
    }
    if (through.size) reached.set(id, [...through]);
  }
  return reached;
}

/**
 * A component dependency is type-checked as Ripple checks it: through its compiled declarations, never its source
 * under the dependent's compiler options (a strict dependent would report a non-strict dependency's code). Ripple's
 * dependency is its published package, whose package.json has no `types: <main>.ts` (RemoveTypesTask drops it when
 * snapping), so TypeScript resolves `main`'s `dist/<main>.d.ts`. Here a dependency is a capsule built in the same
 * run: unless the dependent's tsconfig references it (TypeScript compilers before 3.0 reference only their own env's
 * capsules, and none when the env's capsules have a cycle), its `types` would compile its source. So while the
 * build pipeline runs the capsules' package.json files don't have it either (nor the `types` conditions bitx's
 * install adds to `exports` for it): a dependency whose declarations exist resolves to them, one whose compile
 * hasn't written them (a cycle, an env emitting none) still resolves to the source at its root, as Ripple's package
 * (it has the sources) does. `types` the env sets itself (not `{main}.ts`) stay, as RemoveTypesTask keeps them.
 * The compile tasks run dependencies first (`compileInWaves`). Returns what puts the files back as they
 * were (before the snap/tag pipeline, whose RemoveTypesTask takes `types` out for the package), with `showSource(dir)`
 * putting one capsule's back before then: a dependency whose compile failed has no declarations to resolve to (or
 * some of a failed compile's), and its dependent compiles against its source as in legacy's capsule.
 */
function hideSourceTypes(capsules, envs) {
  const hidden = [];
  for (const capsule of capsules) {
    const file = path.join(capsule.path, 'package.json');
    let text;
    let pj;
    try {
      text = fs.readFileSync(file, 'utf8');
      pj = JSON.parse(text);
    } catch {
      continue;
    }
    const types = pj.types;
    if (typeof types !== 'string' || !pj.main || /\.d\.[cm]?ts$/.test(types) || !/\.[cm]?tsx?$/.test(types)) continue;
    try {
      const env = envs.getEnv(capsule.component).env;
      if (typeof env.getPackageJsonProps === 'function' && env.getPackageJsonProps().types !== '{main}.ts') continue;
    } catch {}
    const target = types.startsWith('.') ? types : `./${types}`;
    const withoutTypes = (v) => {
      if (!v || typeof v !== 'object' || Array.isArray(v)) return v;
      const out = {};
      for (const [k, child] of Object.entries(v)) {
        if (k === 'types' && child === target) continue;
        out[k] = withoutTypes(child);
      }
      return out;
    };
    delete pj.types;
    if (pj.exports) pj.exports = withoutTypes(pj.exports);
    const written = JSON.stringify(pj, null, 2) + '\n';
    fs.writeFileSync(file, written);
    hidden.push({ file, text, written });
    // `main`'s directory exists before the compile: without `types`, a component importing its own root (`./`)
    // resolves through `main` to `dist/index.d.ts` while its own compile runs, before dist exists - TypeScript's build
    // mode caches that directory as missing, and its dependents, compiled after, can't resolve what its
    // declarations re-export (`export * from './types'` comes up empty under skipLibCheck: "no exported member")
    try {
      fs.mkdirSync(path.join(capsule.path, path.dirname(String(pj.main))), { recursive: true });
    } catch {}
  }
  const putBack = ({ file, text, written }) => {
    // (a task that rewrote the file meanwhile keeps its changes: only `types` comes back)
    let now;
    try {
      now = fs.readFileSync(file, 'utf8');
    } catch {
      return;
    }
    if (now === written) {
      fs.writeFileSync(file, text);
      return;
    }
    try {
      const pj = JSON.parse(now);
      if (pj.types === undefined) pj.types = JSON.parse(text).types;
      fs.writeFileSync(file, JSON.stringify(pj, null, 2) + '\n');
    } catch {}
  };
  const restore = () => {
    for (const entry of hidden.splice(0)) putBack(entry);
  };
  restore.showSource = (dir) => {
    const file = path.join(dir, 'package.json');
    const at = hidden.findIndex((h) => h.file === file);
    if (at >= 0) putBack(hidden.splice(at, 1)[0]);
  };
  return restore;
}

const COMPILER = 'teambit.compilation/compiler';

/**
 * A component file's path as a compiler judges it (`isFileSupported`): the directories above the component without
 * dot-directories. A compiler's glob patterns (MDXCompiler's `ignoredPatterns`, the docs' `**\/*.docs.*`) match no
 * path through one - minimatch's `**` skips them - so in a workspace inside a dot-directory (a `.claude/worktrees`
 * checkout, a `~/.cache` clone) a `*.docs.mdx` read as one the MDX compiler compiles: not copied to dist, while the
 * compiler's own build (matching the relative path) skipped it, and the preview couldn't find it. Legacy, judging
 * the absolute path, does the same there; anywhere else the answer is unchanged.
 */
function judgedPath(file) {
  const p = file && file.path;
  const rel = file && file.relative;
  if (!p || !rel || !p.endsWith(rel)) return p;
  const above = p.slice(0, p.length - rel.length);
  return above.split(/([\\/])/).map((s) => (s.length > 1 && s.startsWith('.') && s !== '..' ? `_${s.slice(1)}` : s)).join('') + rel;
}

/**
 * legacy CompilerTask.copyNonSupportedFiles (its pre-build: what the env's compiler doesn't compile goes to dist as
 * it is), each file judged by `judgedPath`.
 */
function copyNonSupportedFiles(task) {
  if (!task || task.aspectId !== COMPILER || typeof task.copyNonSupportedFiles !== 'function') return;
  task.copyNonSupportedFiles = async function (capsule, compiler) {
    if (!compiler || !compiler.shouldCopyNonSupportedFiles) return;
    await Promise.all(capsule.component.filesystem.files.map(async (file) => {
      if (compiler.isFileSupported(judgedPath(file))) return;
      const to = path.join(capsule.path, compiler.distDir, file.relative);
      await fs.promises.mkdir(path.dirname(to), { recursive: true });
      await fs.promises.writeFile(to, file.contents);
    }));
  };
}

/**
 * The waves a run of consecutive compile tasks of the queue (each env's compile on all its components, one env
 * after another) runs in so that every component compiles after the components it depends on, whatever their envs:
 * envs depend on each other both ways when components do (an app aspect on one env importing components of the
 * others, which import its own env's), but the components rarely cycle. Each wave is an env and some of its
 * components: those whose dependencies have compiled in an earlier wave (or are in this one, on the same env: its
 * compiler orders them), in the builder's order of the envs, as few waves as that allows. Components that only wait
 * on each other (a cycle across envs) go with the first env waiting, as the builder would compile them.
 * `components(envId)` lists an env's components (bare ids); `waitsOn(id)` the dependencies a component's compile
 * needs compiled before it.
 */
function compileWaves(envIds, components, waitsOn) {
  const pending = new Set(envIds.flatMap(components));
  const waves = [];
  const left = (envId) => components(envId).filter((id) => pending.has(id));
  const add = (envId, ids) => {
    waves.push({ envId, ids });
    ids.forEach((id) => pending.delete(id));
  };
  while (pending.size) {
    let progressed = false;
    for (const envId of envIds) {
      const candidates = left(envId);
      const batch = new Set();
      for (let grew = true; grew; ) {
        grew = false;
        for (const id of candidates) {
          if (batch.has(id) || !waitsOn(id).every((d) => !pending.has(d) || batch.has(d))) continue;
          batch.add(id);
          grew = true;
        }
      }
      if (!batch.size) continue;
      add(envId, candidates.filter((id) => batch.has(id)));
      progressed = true;
    }
    if (!progressed) {
      const envId = envIds.find((e) => left(e).length);
      add(envId, left(envId));
    }
  }
  return waves;
}

/**
 * A component's dependencies its compile needs compiled before it: those its capsule's tsconfig doesn't reference
 * (the env's compiler wrote the references in its pre-build). A referenced one TypeScript builds itself, first, with
 * its own tsconfig, and type-checks the dependent with its declarations (compilers from 3.0 reference every capsule
 * of the build, not only their own env's): such a dependency waits for nothing, and its env compiles as it would
 * have. Not in an env compiling its capsules in one program (`singleProgramEnvs`, the TypeScript compiler's
 * `singleProgramCompilation`): that program builds no references, so a dependency it reads the declarations of waits
 * all the same (legacy has them in place: an unmodified dependency's capsule gets its stored dists). By bare id.
 */
function uncoveredDependencies(contexts, deps, singleProgramEnvs) {
  const capsules = new Map();
  const inOneProgram = new Set();
  for (const [envId, context] of Object.entries(contexts)) {
    for (const c of context.capsuleNetwork.graphCapsules) capsules.set(bare(c.component.id), c.path);
    if (singleProgramEnvs.has(envId)) for (const c of context.capsuleNetwork.seedersCapsules) inOneProgram.add(bare(c.component.id));
  }
  const cache = new Map();
  return (id) => {
    if (!cache.has(id)) {
      const refs = inOneProgram.has(id) ? new Set() : tsconfigReferences(capsules.get(id) || '');
      cache.set(id, (deps.get(id) || []).filter((d) => !refs.has(capsules.get(d))));
    }
    return cache.get(id);
  };
}

/** The dirs a capsule's tsconfigs reference (their project references, each one's dir). */
function tsconfigReferences(dir) {
  const out = new Set();
  let files = [];
  try {
    files = fs.readdirSync(dir).filter((f) => /^tsconfig.*\.json$/.test(f));
  } catch {}
  for (const f of files) {
    try {
      for (const r of JSON.parse(fs.readFileSync(path.join(dir, f), 'utf8')).references || []) {
        const p = path.resolve(dir, r.path);
        out.add(p.endsWith('.json') ? path.dirname(p) : p);
      }
    } catch {}
  }
  return out;
}

/** A capsule's own tsconfig files (`tsconfig.json`, `tsconfig.<x>.json`), by path. */
function capsuleTsconfigs(dir) {
  try {
    return fs.readdirSync(dir).filter((f) => /^tsconfig.*\.json$/.test(f)).map((f) => path.join(dir, f));
  } catch {
    return [];
  }
}

/**
 * The project references of the capsules' tsconfigs that name no tsconfig, left out. A TypeScript compiler's
 * pre-build references every dependency capsule of the build, and a dependency whose own tsconfig it can't find yet
 * by its dir (legacy's comment: "a dependency from another env, its tsconfig.json wasn't written yet"). An env whose
 * compiler isn't TypeScript's never writes one (a no-op compiler copying TypeScript sources, as for Node's type
 * stripping; Babel), and TypeScript stops the whole compile on such a reference: "TS5083: Cannot read file
 * '<dep>/tsconfig.json'". Run once every pre-build has written its tsconfigs (the builder runs them all before the
 * first task): a reference missing then stays missing. Such a dependency is then an ordinary one, compiled before
 * its dependents (`uncoveredDependencies`). Returns the tsconfigs changed.
 *
 * This mirrors upstream Bit's `pruneNonTsProjectReferences`: Ripple CI drops these references too, so a dependent
 * that reads such a dependency's `.ts`-extension imports fails there with TS5097, not TS5083. Dropping them lets bitx
 * reproduce Ripple's actual outcome instead of failing earlier with a different error. It changes nothing else in
 * the env's config: bitx never adds compiler options (`rewriteRelativeImportExtensions`, `allowImportingTsExtensions`)
 * that legacy and Ripple don't.
 *
 * A reference by dir whose `tsconfig.json` is there names that file, as the pre-build names it when it finds it:
 * the pre-build writes every capsule's tsconfig at once, and whether a dependency's was written by the time its
 * dependent's checks for it is a race - the same build's capsule would say `<dep>` one run, `<dep>/tsconfig.json`
 * the next (the same project to TypeScript). A capsule's files are its tasks' cache key (crate::task_cache): a
 * dependent's tests and bundles would miss on a build that changed nothing. `sorted` (the task cache on): the
 * references in one order too, by path - the pre-build's order differs from one run to the next (a dependent's
 * compile would miss the same way), and TypeScript's output for a project doesn't depend on it.
 */
function settleReferences(dirs, sorted = false) {
  const changed = [];
  const pathOf = (r) => (r && typeof r.path === 'string' ? r.path : '');
  for (const dir of dirs) {
    for (const file of capsuleTsconfigs(dir)) {
      let text;
      let config;
      try {
        text = fs.readFileSync(file, 'utf8');
        config = JSON.parse(text);
      } catch {
        continue;
      }
      if (!Array.isArray(config.references)) continue;
      let rewritten = false;
      const kept = [];
      for (const r of config.references) {
        if (!r || typeof r.path !== 'string') {
          kept.push(r);
          continue;
        }
        const p = path.resolve(dir, r.path);
        const byDir = !/\.json$/.test(p);
        if (!fs.existsSync(byDir ? path.join(p, 'tsconfig.json') : p)) {
          rewritten = true;
          continue;
        }
        if (byDir) rewritten = true;
        kept.push(byDir ? { ...r, path: path.join(r.path, 'tsconfig.json') } : r);
      }
      if (sorted) {
        const before = kept.map(pathOf).join('\n');
        kept.sort((a, b) => (pathOf(a) < pathOf(b) ? -1 : pathOf(a) > pathOf(b) ? 1 : 0));
        if (kept.map(pathOf).join('\n') !== before) rewritten = true;
      }
      if (!rewritten) continue;
      config.references = kept;
      // (in the file's own indentation: the pre-build's, whether a race left anything to rewrite or not)
      const indent = (/^\{\r?\n([ \t]+)"/.exec(text) || [])[1] || 2;
      fs.writeFileSync(file, JSON.stringify(config, null, indent));
      changed.push(file);
    }
  }
  return changed;
}

/** `BITX_DEBUG_DIAGNOSTICS=1`: what happens to each compile task's diagnostics, one JSON line per event on stderr. */
const DEBUG_DIAGNOSTICS = process.env.BITX_DEBUG_DIAGNOSTICS === '1';

function debugDiagnostics(what, data) {
  if (!DEBUG_DIAGNOSTICS) return;
  let text;
  try {
    text = JSON.stringify(data);
  } catch {
    text = String(data);
  }
  process.stderr.write(`bitx-diagnostics: ${what} ${text}\n`);
}

/** A path without Windows' verbatim or device prefix (`\\?\C:\…` → `C:\…`, `\\?\UNC\server\share` → `\\server\share`). */
function withoutVerbatimPrefix(p) {
  const s = String(p);
  const unc = s.match(/^[\\/]{2}[?.][\\/]UNC[\\/](.*)$/i);
  if (unc) return `\\\\${unc[1]}`;
  const drive = s.match(/^[\\/]{2}[?.][\\/]([a-zA-Z]:.*)$/);
  return drive ? drive[1] : s;
}

/**
 * A comparable form of a path: absolute, without Windows' `\\?\` prefix, its real path where it exists (the deepest
 * part that exists, the rest as it is: through symlinks and Windows junctions, an 8.3 short name like `RUNNER~1`
 * expanded), `/` separators, no trailing one, and case-folded on Windows. `opts` (tests): `platform`, `realpath`, `cwd`.
 */
function comparablePath(p, opts = {}) {
  const win = (opts.platform || process.platform) === 'win32';
  const paths = win ? path.win32 : path.posix;
  const realpath = opts.realpath || fs.realpathSync.native;
  const strip = (s) => (win ? withoutVerbatimPrefix(s) : s);
  let abs = paths.resolve(opts.cwd || process.cwd(), strip(p));
  const rest = [];
  for (let at = abs; ; ) {
    let real;
    try {
      real = realpath(at);
    } catch {}
    if (typeof real === 'string' && real) {
      abs = paths.join(strip(real), ...rest);
      break;
    }
    const up = paths.dirname(at);
    if (up === at) break;
    rest.unshift(paths.basename(at));
    at = up;
  }
  let unified = win ? abs.replace(/\\/g, '/') : abs;
  if (unified.length > 1 && unified.endsWith('/') && !/^[a-zA-Z]:\/$/.test(unified)) unified = unified.slice(0, -1);
  return win ? unified.toLowerCase() : unified;
}

/**
 * Of `capsules` (`{ dir }`, any other fields kept), the one whose dir holds `file` - the longest such dir - by their
 * comparable paths (`comparablePath`), real and as written; undefined when none does.
 */
function capsuleOf(file, capsules, opts = {}) {
  if (typeof file !== 'string' || !file) return undefined;
  const literal = { ...opts, realpath: () => undefined };
  let found;
  for (const o of [opts, literal]) {
    const f = comparablePath(file, o);
    for (const c of capsules) {
      const dir = comparablePath(c.dir, o);
      const inside = f === dir || f.startsWith(dir.endsWith('/') ? dir : `${dir}/`);
      if (inside && (!found || dir.length > found.length)) found = { capsule: c, length: dir.length };
    }
    if (found) return found.capsule;
  }
  return undefined;
}

/** The file a diagnostic's text names: `<file>(<line>,<col>): …`, `<file>:<line>:<col> …` or `<file>: TS…`. */
function fileOfDiagnostic(text) {
  if (typeof text !== 'string') return undefined;
  const line = text.replace(/\u001b\[[0-9;]*m/g, '').trimStart().split(/\r?\n/)[0];
  const m = line.match(/^(.+?)(?:\(\d+,\d+\)|:\d+:\d+)/) || line.match(/^(.+?):\s+(?:error\s+)?TS\d+/);
  return m ? m[1].trim() : undefined;
}

/**
 * A compiler's diagnostics watched (once per compiler instance) - its `bitxDiagnostics`, or undefined for a task
 * without a compiler:
 * - `findCapsulePathForFile` (@teambit/typescript.typescript-compiler 5: a diagnostic's component is the capsule whose
 *   path its file starts with, and a diagnostic in none is printed and fails nothing) also matches a file named
 *   another way than its capsule's path - `C:/…/comp1/comp1.ts` for `C:\…\comp1` on Windows, a junction, an 8.3
 *   short name, another case - by comparable paths (`capsuleOf`), returning the capsule's path as given;
 * - every diagnostic the compiler formats (`handleDiagnosticError`) is recorded in `reported` (its text and its file),
 *   so that one it didn't put on any component's results can be (`placeReportedDiagnostics`), never lost - but for
 *   those of a single-program run it gave up on before its project-references build (`runTscBuild`).
 * Installed on every compile task's compiler before it runs (`compileInWaves`), not only the first one's of a run.
 */
function watchDiagnostics(compiler) {
  if (!compiler || typeof compiler !== 'object') return undefined;
  if (compiler.bitxDiagnostics) return compiler.bitxDiagnostics;
  const state = { reported: [], lookups: [] };
  // (a compiler made of others - cjs and esm builds - has them watched too, into the same state)
  for (const c of [compiler, ...(Array.isArray(compiler.compilers) ? compiler.compilers : [])]) {
    if (!c || typeof c !== 'object' || c.bitxDiagnostics) continue;
    Object.defineProperty(c, 'bitxDiagnostics', { value: state, enumerable: false });
    if (typeof c.findCapsulePathForFile === 'function') {
      const find = c.findCapsulePathForFile;
      c.findCapsulePathForFile = function (capsulePaths, fileName) {
        const dirs = [...capsulePaths];
        let found = find.call(this, dirs, fileName);
        if (!found && typeof fileName === 'string') found = find.call(this, dirs, path.normalize(fileName));
        if (!found && typeof fileName === 'string') {
          const capsule = capsuleOf(fileName, dirs.map((dir) => ({ dir })));
          found = capsule && capsule.dir;
        }
        state.lookups.push({ fileName, found: found || null });
        return found;
      };
    }
    if (typeof c.runTscBuild === 'function') {
      // (a project-references build after a single-program one that gave up - `runTsc` throws on a diagnostic outside
      // every capsule - reports its own diagnostics: the abandoned run's aren't its)
      const build = c.runTscBuild;
      c.runTscBuild = function (...args) {
        const others = state.reported.filter((d) => d.by !== c);
        state.reported.length = 0;
        state.reported.push(...others);
        return build.apply(this, args);
      };
    }
    if (typeof c.handleDiagnosticError === 'function') {
      const handle = c.handleDiagnosticError;
      c.handleDiagnosticError = function (diagnostic, ...rest) {
        const text = handle.call(this, diagnostic, ...rest);
        state.reported.push({ text, fileName: diagnostic && diagnostic.file ? diagnostic.file.fileName : undefined, by: c });
        return text;
      };
    }
  }
  return state;
}

/**
 * A compile task's results with every diagnostic its compiler reported (`reported`, by `watchDiagnostics`) on a
 * component's results - the compiler's own placement kept, as is its leaving out, as typescript-compiler 5 (Bit
 * 2.2.164's core envs) leaves out: one in a capsule of another env's component (its seeder filter leaves it to that
 * component's own env) or in a file outside every capsule (a package's under node_modules, or a workspace component's
 * copy beside the capsules - "it fails no component"). Legacy prints such a diagnostic (its compiler's
 * `consoleFailure`) and the build passes; so does this (`opts.print`, else stderr). A compiler pinning diagnostics on
 * a project of its own (typescript-compiler 2.x: every one on the first project built) has put them on a row
 * already, and they stay there. A diagnostic in the capsule of one of the task's components that the compiler left
 * on no row (it couldn't match its file - `C:/…` against `C:\…` on Windows) goes to that component, a seeder without
 * results getting one; one naming no file goes to the task's first component, saying it wasn't matched - never
 * dropped. With no results at all, the first seeder gets a result for it.
 */
function placeReportedDiagnostics(result, network, reported, opts = {}) {
  if (!result || !reported || !reported.length) return result;
  const rows = result.componentsResults || [];
  const onRows = new Set(rows.flatMap((r) => (r.errors || []).filter((e) => typeof e === 'string')));
  const capsules = [...((network && network.graphCapsules) || [])].map((c) => ({ dir: c.path, id: bare(c.component.id), component: c.component }));
  const seederCapsules = [...((network && network.seedersCapsules) || [])];
  const seeders = new Set(seederCapsules.map((c) => bare(c.component.id)));
  const rowOf = new Map(rows.filter((r) => r.component).map((r) => [bare(r.component.id), r]));
  const print = opts.print || ((text) => process.stderr.write(text));
  const lost = [];
  const seen = new Set();
  for (const d of reported) {
    if (typeof d.text !== 'string' || onRows.has(d.text) || seen.has(d.text)) continue;
    seen.add(d.text);
    const file = d.fileName || fileOfDiagnostic(d.text);
    const capsule = capsuleOf(file, capsules, opts);
    const id = capsule && capsule.id;
    if ((id && !rowOf.has(id) && !seeders.has(id)) || (!capsule && file)) {
      // (a compile-only dependency's error its own compile reported: a note already - `opts.compileOnly`)
      if (recordedCompileOnlyError(opts.compileOnly, id, d.text)) continue;
      print(`✖ ${d.text.replace(/\s+$/, '')}\n`);
      continue;
    }
    lost.push({ text: d.text, id, file });
  }
  if (!lost.length) return result;
  const kept = rows.find((r) => r.component && seeders.has(bare(r.component.id))) || rows[0];
  const added = new Map();
  const extra = [];
  for (const { text, id, file } of lost) {
    let row = id && rowOf.get(id);
    const error = row || id ? text : `bitx: this diagnostic's file (${file || 'unknown'}) matched none of the build's component capsules - reported here, on the task's first component, so it isn't lost:\n${text}`;
    if (!row && id && seeders.has(id)) {
      // (a seeder without results of its own: it gets one)
      row = extra.find((r) => bare(r.component.id) === id);
      if (!row) {
        row = { component: capsules.find((c) => c.id === id).component, errors: [], startTime: Date.now(), endTime: Date.now() };
        extra.push(row);
      }
    }
    if (!row) row = kept;
    if (!row && seederCapsules.length) {
      row = { component: seederCapsules[0].component, errors: [], startTime: Date.now(), endTime: Date.now() };
      extra.push(row);
    }
    if (!row) continue;
    if (!added.has(row)) added.set(row, []);
    added.get(row).push(error);
  }
  const componentsResults = [...rows, ...extra].map((r) => (added.has(r) ? { ...r, errors: [...(r.errors || []), ...added.get(r)] } : r));
  return { ...result, componentsResults };
}

/**
 * A compile task's results with each TypeScript diagnostic on the component whose capsule holds its file. The
 * TypeScript compilers before 3.0 (`runTscBuild`) report every diagnostic of a run on the run's first project (their
 * host keeps the first result object), so another component's error lands on whichever compiled first; the later
 * ones (`runTsc`) attribute by `diagnostic.file.fileName.startsWith(capsule.path)`, as this does - with both paths in
 * a comparable form (`capsuleOf`: a file TypeScript names through a junction, a short name or `/` separators on
 * Windows is still its capsule's). A diagnostic in a capsule that is one of the task's components goes to it; one in
 * a capsule that isn't (a dependency compiled as a referenced project, another env's component whose TypeScript
 * source this compile type-checks through its package) leaves this task's results only when that component is of
 * this task's env (`opts.ownEnv`), compiled in an earlier wave, and its own compile already reported it
 * (`opts.reportedOn`: id -> its reported texts): legacy compiles the env in one task, which reports it once. Another
 * env's component's diagnostic on a row stays this compile's failure, as in legacy: only a compiler pinning
 * diagnostics on a project of its own puts it there (typescript-compiler 2.x: every one on the first project built;
 * compiler 5 leaves it to that component's env), and legacy's builder fails the row it is on. A diagnostic that
 * can't be placed (no capsule holds its file, or it isn't diagnostic text) is never dropped either: it stays on a row
 * the builder keeps - its own row when that is one of the task's components, else the task's first component.
 */
function attributeDiagnostics(result, network, opts = {}) {
  const rows = (result && result.componentsResults) || [];
  if (rows.length < 1) return result;
  const capsules = [...network.graphCapsules].map((c) => ({ dir: c.path, id: bare(c.component.id) }));
  const seeders = new Set([...((network.seedersCapsules && [...network.seedersCapsules]) || [])].map((c) => bare(c.component.id)));
  const rowOf = new Map(rows.filter((r) => r.component).map((r) => [bare(r.component.id), r]));
  const kept = rows.find((r) => r.component && seeders.has(bare(r.component.id))) || rows[0];
  const reportedOn = (id) => (opts.reportedOn && opts.reportedOn.get(id)) || new Set();
  const owner = (error) => {
    if (typeof error !== 'string') return undefined;
    // the file the text names, else the text's start (a capsule's path)
    const file = fileOfDiagnostic(error) || error.replace(/\u001b\[[0-9;]*m/g, '').trim().split(/\r?\n/)[0];
    const capsule = capsuleOf(file, capsules, opts);
    return capsule && capsule.id;
  };
  const moved = rows.map((r) => ({ row: r, errors: [] }));
  const byRow = new Map(moved.map((m) => [m.row, m]));
  let changed = false;
  for (const r of rows) {
    const from = r.component && bare(r.component.id);
    for (const error of r.errors || []) {
      const id = owner(error);
      if (id && id !== from && rowOf.has(id)) {
        changed = true;
        byRow.get(rowOf.get(id)).errors.push(error);
      } else if (id && id !== from && seeders.size && !seeders.has(id) && (!opts.ownEnv || opts.ownEnv.has(id)) && reportedOn(id).has(error)) {
        // (a component of this env compiled in an earlier wave, whose compile already reported it: legacy compiles
        // the env in one task, which reports it once)
        changed = true;
      } else if (seeders.size && from && !seeders.has(from) && id !== from) {
        // (on a row the builder drops - no capsule holds it, or its component has no row of its own: kept on the
        // task's component)
        changed = true;
        byRow.get(kept).errors.push(error);
      } else {
        byRow.get(r).errors.push(error);
      }
    }
  }
  if (!changed) return result;
  // (rows of one run share their first one's errors array: each gets its own)
  return { ...result, componentsResults: moved.map(({ row, errors }) => ({ ...row, errors })) };
}

/**
 * A compile error of a dependency compiled only for its declarations, recorded in `state` (`ran`: its `compileOnly`
 * ids and their `dependencyErrors`).
 */
function recordCompileOnlyError(state, id, error) {
  const text = errorText(error);
  if (!state.dependencyErrors.has(id)) state.dependencyErrors.set(id, []);
  const errors = state.dependencyErrors.get(id);
  if (!errors.includes(text)) errors.push(text);
}

/** Whether `text` is a compile error `state` already recorded for the compile-only dependency `id`. */
function recordedCompileOnlyError(state, id, text) {
  return !!(state && id && state.compileOnly.has(id) && (state.dependencyErrors.get(id) || []).includes(errorText(text)));
}

/**
 * The workspace components outside the build that the build reaches - its components' component dependencies (runtime,
 * dev and peer, as legacy's isolator graph has them), and theirs - among `candidates` (bare id → dir: the ones the
 * build root holds as workspace copies, not published packages). A published package's dependencies are never
 * candidates (bitx keeps that set dependency-closed). Loaded from the workspace, dependencies first.
 */
async function reachedCompileOnly(workspace, depResolver, from, candidates) {
  const found = new Map();
  for (let frontier = from; frontier.length; ) {
    const next = new Set();
    for (const c of frontier) {
      for (const d of depResolver.getDependencies(c).toTypeArray('component')) {
        const id = bare(d.componentId);
        if (Object.prototype.hasOwnProperty.call(candidates, id) && !found.has(id)) next.add(id);
      }
    }
    if (!next.size) break;
    let loaded = [];
    try {
      loaded = await workspace.getMany(await workspace.resolveMultipleComponentIds([...next]));
    } catch (e) {
      process.stderr.write(`bitx: couldn't load the dependencies outside the build (${[...next].join(', ')}) to compile them: ${errorText(e)}\n`);
    }
    frontier = loaded.filter((c) => !found.has(bare(c.id)));
    for (const c of frontier) found.set(bare(c.id), c);
  }
  return [...found.values()];
}

/**
 * The compile-only components, each with its own env loaded (`expected`: bare id → `<env>@<version>`, as bitx resolves
 * it). One the build reached as an aspect first (an env component a build component imports) was loaded without its
 * env's aspect - Bit's default env in its place, which can't compile it: that env is loaded, and the component again.
 */
async function withTheirEnvs(workspace, envs, components, expected) {
  const noVersion = (id) => String(id).split('@')[0];
  const envOf = (c) => {
    try {
      return noVersion(envs.getEnvId(c));
    } catch {
      return undefined;
    }
  };
  const wrong = components.filter((c) => expected && expected[bare(c.id)] && envOf(c) !== noVersion(expected[bare(c.id)]));
  if (!wrong.length) return components;
  try {
    await workspace.loadAspects([...new Set(wrong.map((c) => expected[bare(c.id)]))], false, 'the dependencies outside the build');
    workspace.clearComponentsCache(wrong.map((c) => c.id));
    const again = new Map((await workspace.getMany(wrong.map((c) => c.id))).map((c) => [bare(c.id), c]));
    return components.map((c) => again.get(bare(c.id)) || c);
  } catch (e) {
    process.stderr.write(`bitx: couldn't load the envs of the dependencies outside the build: ${errorText(e)}\n`);
    return components;
  }
}

/**
 * A compile task's results with a dependency compiled only for its declarations (`state.compileOnly`, a graph capsule
 * of the build's compile: TypeScript's project references build it again when its own compile failed) reported once:
 * an error its own compile recorded is the build's already (`failDependencies` puts that compile's failure in the
 * build), so it's left out here - from its row, and from the row of a dependent of its own env (`opts.envId`: the
 * task's env), whose compile task legacy compiles it in, reporting it once. On another env's dependent's row (a
 * compiler pinning every diagnostic on the first project it built put it there) it stays, as `attributeDiagnostics`
 * keeps another env's component's: legacy's builder fails that row. One its compile didn't report stays on its row (legacy's compile task has its row too); one in a file of
 * the task's own component (a compiler pinning every diagnostic on the first project it built) goes to that component.
 * Its row without errors is left out: it isn't one of the build's components.
 */
function setAsideCompileOnly(result, network, state, opts = {}) {
  if (!result || !state.compileOnly.size || state.compilingDependencies) return result;
  const rows = result.componentsResults || [];
  const isCompileOnly = (r) => r.component && state.compileOnly.has(bare(r.component.id));
  const capsules = [...((network && network.graphCapsules) || [])].map((c) => ({ dir: c.path, id: bare(c.component.id), component: c.component }));
  const seeders = new Set([...((network && network.seedersCapsules) || [])].map((c) => bare(c.component.id)));
  const owner = (error) => {
    if (typeof error !== 'string') return undefined;
    const capsule = capsuleOf(fileOfDiagnostic(error), capsules, opts);
    return capsule && capsule.id;
  };
  let changed = false;
  const kept = rows.filter((r) => !isCompileOnly(r)).map((r) => {
    const errors = (r.errors || []).filter((e) => {
      const id = owner(e);
      const ownEnv = !opts.envId || !state.dependencyEnvs || state.dependencyEnvs.get(id) === opts.envId;
      const recorded = ownEnv && recordedCompileOnlyError(state, id, e);
      if (recorded) changed = true;
      return !recorded;
    });
    return errors.length === (r.errors || []).length ? r : { ...r, errors };
  });
  for (const r of rows.filter(isCompileOnly)) {
    changed = true;
    const own = [];
    for (const e of r.errors || []) {
      const id = owner(e);
      if (!id || !seeders.has(id)) {
        if (!recordedCompileOnlyError(state, bare(r.component.id), e)) own.push(e);
        continue;
      }
      let row = kept.find((k) => k.component && bare(k.component.id) === id);
      if (!row) {
        row = { component: capsules.find((c) => c.id === id).component, errors: [], startTime: r.startTime, endTime: r.endTime };
        kept.push(row);
      }
      const at = kept.indexOf(row);
      kept[at] = { ...row, errors: [...(row.errors || []), e] };
    }
    if (own.length) kept.push({ ...r, errors: own });
  }
  return changed ? { ...result, componentsResults: kept } : result;
}

/**
 * A build's compile task's results with the failed compile of a compile-only dependency of the same env and task
 * (`ran.dependencyFailures`, taken once) on them, before the builder judges the task: the task fails as legacy's
 * compiler task fails on a dependency capsule of its env - one "has failed" line, the tasks after it skipped. Nothing
 * while the dependencies themselves compile.
 */
function withDependencyFailures(result, task, env) {
  if (!result || ran.compilingDependencies || !ran.dependencyFailures.length) return result;
  const mine = ran.dependencyFailures.filter((f) => f.env.id === env.id && f.task.aspectId === task.aspectId && f.task.name === task.name);
  if (!mine.length) return result;
  ran.dependencyFailures = ran.dependencyFailures.filter((f) => !mine.includes(f));
  return { ...result, componentsResults: [...(result.componentsResults || []), ...mine.flatMap((f) => f.rows)] };
}

/** `BITX_DEBUG_DIAGNOSTICS`: a compile task's capsules, the diagnostics its compiler reported and where each went. */
function debugCompileTask(stage, task, env, network, watch, result) {
  if (!DEBUG_DIAGNOSTICS) return;
  try {
    debugCompileTaskData(stage, task, env, network, watch, result);
  } catch (e) {
    debugDiagnostics(stage, { error: String((e && e.stack) || e) });
  }
}

function debugCompileTaskData(stage, task, env, network, watch, result) {
  const capsules = [...((network && network.graphCapsules) || [])].map((c) => ({ dir: c.path, id: bare(c.component.id) }));
  const rowsOf = (r) => ((r && r.componentsResults) || []).map((row) => ({ id: row.component ? bare(row.component.id) : null, errors: (row.errors || []).map((e) => (typeof e === 'string' ? e : String(e && e.message))) }));
  const rows = rowsOf(result);
  debugDiagnostics(stage, {
    task: `${task.aspectId}:${task.name}`,
    env: env.id,
    platform: process.platform,
    cwd: process.cwd(),
    seeders: [...((network && network.seedersCapsules) || [])].map((c) => bare(c.component.id)),
    capsules: capsules.map((c) => ({ id: c.id, dir: c.dir, comparable: comparablePath(c.dir) })),
    watched: !!watch,
    reported: ((watch && watch.reported) || []).map((d) => {
      const parsed = fileOfDiagnostic(d.text);
      const capsule = capsuleOf(d.fileName || parsed, capsules);
      return {
        text: d.text,
        fileName: d.fileName,
        comparableFileName: d.fileName ? comparablePath(d.fileName) : null,
        parsedFromText: parsed || null,
        comparableParsed: parsed ? comparablePath(parsed) : null,
        capsule: capsule ? capsule.id : null,
        onRows: rows.filter((r) => r.errors.some((e) => e === d.text || e.endsWith(`\n${d.text}`))).map((r) => r.id),
      };
    }),
    lookups: (watch && watch.lookups) || [],
    rows,
  });
}

/**
 * Runs a run of consecutive compile tasks of a pipe in [`compileWaves`]: each wave runs its env's compile tasks (in
 * their order) on the wave's components - the env's build context narrowed to them, its network's seeders and its
 * components - and each task's results are merged back into one, as the builder records a task: its components'
 * results, its artifacts (none when it failed for any of them, as a failed task has none), its first start and last
 * end. A dependent then finds its dependencies' declarations (`hideSourceTypes`). A component depending on one whose
 * compile failed is still compiled, against that dependency's source: its `types` is put back (`showSource`) before
 * the dependent's wave, as legacy's capsule keeps it (`types: index.ts`). Legacy's builder skips whole tasks, never a
 * component of a task it runs: a task declaring a dependency on a failed task (`BuildPipe.updateFailedDependencyTask`)
 * is skipped, but every env's compile task runs, on all its components, and what a compiler makes of a failed
 * dependency (TypeScript's diagnostics in another capsule are left to that capsule's component) is the result. So
 * another env's dependent compiles and usually passes, and one in the dependency's own env is its compiler's to judge.
 * Only a component reaching a failed one through an installed package that wrote no declarations isn't compiled.
 * Returns the merged results by queue entry. An env compiled in one wave runs as it would have.
 *
 * `cache` (the task cache, when it's on): a wave's components whose inputs a compile had before - every compile
 * task of their env - aren't compiled again. The rest of the wave is, first; then the reused ones get what their
 * compile wrote into their capsules back (`dist`, declarations, the build info), and their results in the wave as
 * the builder records a task's (its artifacts from those files, its skip when the builder skips the task), before a
 * later wave compiles their dependents.
 */
async function compileInWaves(pipe, run, deps, executeTask, Network, throughPackages = new Map(), showSource = () => {}, cache = undefined) {
  const contexts = pipe.envsBuildContext;
  const envIds = [...new Set(run.map(({ env }) => env.id))].filter((e) => contexts[e]);
  const componentsOf = (envId) => contexts[envId].capsuleNetwork.seedersCapsules.map((c) => bare(c.component.id));
  const results = new Map(run.map((entry) => [entry, []]));
  const singleProgramEnvs = new Set(run.filter(({ task }) => task.compilerInstance && task.compilerInstance.options && task.compilerInstance.options.singleProgramCompilation).map(({ env }) => env.id));
  // (every pre-build has run: the tsconfigs are written)
  const graphDirs = new Map();
  for (const context of Object.values(contexts)) for (const c of context.capsuleNetwork.graphCapsules) graphDirs.set(bare(c.component.id), c.path);
  debugDiagnostics('references settled', settleReferences([...new Set(graphDirs.values())], !!cache));
  const waitsOn = uncoveredDependencies(contexts, deps, singleProgramEnvs);
  // (the task cache: the components whose compile isn't cached for their project references across envs)
  const crossEnv = cache ? crossEnvReferences(envIds, componentsOf, run, graphDirs) : new Map();
  // (the task cache: how many modules were resolved before the compiles, and the envs' code dirs - code loaded since
  // outside them isn't in a key: `workspaceCodeLoadedSince`)
  const loadedBefore = loads ? loads.count : 0;
  // (with the workspace components' dirs each env loads: they're in its key - `workspaceCodeOf`)
  const envDirs = cache ? [...new Set(Object.values(contexts).map(envDirOf).filter(Boolean).flatMap((d) => [d, ...workspaceCodeOf(d).dirs]))] : [];
  const codeLoaded = () => workspaceCodeLoadedSince(loadedBefore, envDirs);
  // (components reached through packages are compiled first too; one that fails doesn't stop the dependent - legacy's
  // dependent gets that package from the registry - which reads whatever declarations it wrote. One that wrote none
  // does: the dependent would type-check its source)
  const waitsFor = (id) => [...waitsOn(id), ...(throughPackages.get(id) || [])];
  const capsuleDirs = graphDirs;
  const hasDeclarations = (id) => {
    const dir = capsuleDirs.get(id);
    try {
      const main = String(JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8')).main || 'dist/index.js');
      return fs.existsSync(path.join(dir, main.replace(/\.[cm]?js$/, '.d.ts')));
    } catch {
      return false;
    }
  };
  // components whose compile failed, or that weren't compiled for it: by id, the dependency that failed
  const broken = new Map();
  // capsules whose source `types` is back (`showSource`): every failed component a compile reads, through any chain
  // of dependencies - a passed one's declarations import a failed one too (one its tsconfig references, which waits
  // on nothing), and legacy reads that one's source
  const shown = new Set();
  const showFailed = (ids) => {
    const seen = new Set();
    for (const stack = [...ids]; stack.length; ) {
      const d = stack.pop();
      if (seen.has(d)) continue;
      seen.add(d);
      if (broken.has(d) && !shown.has(d)) {
        shown.add(d);
        if (capsuleDirs.has(d)) showSource(capsuleDirs.get(d));
      }
      stack.push(...(deps.get(d) || []));
    }
  };
  // the queue entries a wave executed already
  const executed = new Set();
  // why a component reaching a failed one through a package isn't compiled
  const reachedFailed = new Map();
  // each component's diagnostics its own compile reported so far, by id: another env's compile type-checking its
  // files (a dependency's TypeScript source, through its package) leaves out only those - the rest are the other
  // compile's failure, and fail it
  const reportedOn = new Map();
  // (the task cache) each entry's reused components and the components looked up, over its waves
  const reused = new Map();
  const waves = compileWaves(envIds, componentsOf, waitsFor);
  // (the task cache, the compile-only dependencies' compile whose project references cross envs - `crossEnv`: one
  // env's TypeScript build writes another env's capsules, so a part of it reused isn't what the whole compile writes.
  // It's reused as one unit: every wave looked up first, each key with all of its components and envs (`extent`);
  // every component a hit, all of them go back and nothing compiles. Else all of it compiles, kept once every wave
  // passed - the capsules' files as the whole compile left them)
  const unit = cache && cache.dependencies && crossEnv.size ? { lookups: new Map(), hit: true, off: false, stores: [] } : undefined;
  if (unit) {
    const extent = { components: waves.flatMap((w) => w.ids).sort(), envs: [...envIds].sort() };
    for (const [i, { envId, ids }] of waves.entries()) {
      const entries = run.filter(({ env }) => env.id === envId);
      const lookFor = contexts[envId].components.filter((c) => ids.includes(bare(c.id)));
      const reuse = compileMayBeSkipped(pipe, entries) ? undefined : await lookupCompiles(cache, contexts[envId], entries, lookFor, true, codeLoaded, extent);
      if (!reuse) {
        unit.off = true;
        break;
      }
      unit.lookups.set(i, reuse);
      if (reuse.hits.length !== ids.length) unit.hit = false;
    }
    if (unit.off) unit.hit = false;
    await cacheNote(`the dependencies' compile: its project references cross envs (${[...crossEnv.keys()].slice(0, 3).join(', ')}${crossEnv.size > 3 ? `, … ${crossEnv.size} components` : ''}), so it's cached as one unit: ${unit.off ? "a wave of it isn't cached, so none is" : unit.hit ? 'every component hit' : 'not every component hit, so all of it compiles'}`);
  }
  for (const [waveIndex, { envId, ids: wave }] of waves.entries()) {
    const context = contexts[envId];
    const { capsuleNetwork, components } = context;
    const entries = run.filter(({ env }) => env.id === envId);
    // (a failed dependency: compiled against its source, as legacy's capsule has it)
    showFailed(wave.flatMap((id) => deps.get(id) || []));
    for (const id of wave) {
      const failedReached = (throughPackages.get(id) || []).find((d) => broken.has(d) && !hasDeclarations(d));
      if (failedReached) {
        broken.set(id, broken.get(failedReached));
        reachedFailed.set(id, failedReached);
      }
    }
    const skipped = components.filter((c) => wave.includes(bare(c.id)) && broken.has(bare(c.id)));
    if (skipped.length) {
      const now = Date.now();
      const why = (id) => `not compiled: it reaches ${reachedFailed.get(id)} through an installed package, and ${reachedFailed.get(id)} failed to compile, so there are no declarations to type-check it with`;
      const componentsResults = skipped.map((c) => ({ component: c, errors: [new Error(why(bare(c.id)))], startTime: now, endTime: now }));
      for (const entry of entries) results.get(entry).push({ task: entry.task, env: entry.env, componentsResults, artifacts: undefined, startTime: now, endTime: now });
    }
    const ids = wave.filter((id) => !broken.has(id));
    if (!ids.length) continue;
    // the wave's results by entry, each a builder's executeTask (or a replay of cached results)
    const parts = new Map(entries.map((entry) => [entry, []]));
    // the env's build context narrowed to `keepIds` (all of the env's: as it is); returns what puts it back
    const narrowTo = (keepIds) => {
      if (keepIds.length === componentsOf(envId).length) return () => {};
      const keep = new Set(keepIds);
      const network = new Network(capsuleNetwork.graphCapsules, capsuleNetwork.seedersCapsules.filter((c) => keep.has(bare(c.component.id))).map((c) => c.component.id), capsuleNetwork.capsulesRootDir);
      network._originalSeeders = capsuleNetwork._originalSeeders && capsuleNetwork._originalSeeders.filter((id) => keep.has(bare(id)));
      context.capsuleNetwork = network;
      context.components = components.filter((c) => keep.has(bare(c.id)));
      return () => {
        context.capsuleNetwork = capsuleNetwork;
        context.components = components;
      };
    };
    // whether the builder ran an entry's execute in this wave (false: it skipped the task), by entry
    const called = new Map();
    // `runIds` compiled by each of the env's compile tasks, in their order; `store`: the cache lookups to keep their
    // results under (`storeCompiles`)
    const compile = async (runIds, store) => {
      const runs = new Map();
      const back = narrowTo(runIds);
      try {
        for (const entry of entries) {
          // every compile task's compiler is watched (not only the first one's of the run, which the builder's
          // executeTask hook sees): its diagnostics matched by comparable paths, and each one it reported placed on a
          // component's results before the builder judges the task (`placeReportedDiagnostics`)
          const { task } = entry;
          const watch = watchDiagnostics(task.compilerInstance);
          if (watch) {
            watch.reported.length = 0;
            watch.lookups.length = 0;
          }
          const info = { called: false, defs: undefined, reported: 0, result: undefined };
          const ownExecute = Object.prototype.hasOwnProperty.call(task, 'execute');
          const execute = task.execute;
          task.execute = async function (buildContext) {
            info.called = true;
            const raw = await execute.call(this, buildContext);
            info.defs = raw && raw.artifacts;
            info.reported = watch ? watch.reported.length : 0;
            const network = (buildContext && buildContext.capsuleNetwork) || context.capsuleNetwork;
            debugCompileTask('compiled', task, entry.env, network, watch, raw);
            return withDependencyFailures(setAsideCompileOnly(placeReportedDiagnostics(raw, network, watch && watch.reported, { compileOnly: ran }), network, ran, { envId: entry.env.id }), task, entry.env);
          };
          // (an env's compile in a later wave is the same task: the builder's progress counts it once - not `(5/4)`)
          if (executed.has(entry) && pipe.longProcessLogger && typeof pipe.longProcessLogger.currentItem === 'number') pipe.longProcessLogger.currentItem -= 1;
          executed.add(entry);
          try {
            await executeTask.call(pipe, task, entry.env);
          } finally {
            if (ownExecute) task.execute = execute;
            else delete task.execute;
          }
          const result = attributeDiagnostics(pipe.taskResults.pop(), context.capsuleNetwork, { reportedOn, ownEnv: new Set(componentsOf(envId)) });
          debugCompileTask('attributed', task, entry.env, context.capsuleNetwork, watch, result);
          parts.get(entry).push(result);
          info.result = result;
          runs.set(entry, info);
          if (!called.has(entry)) called.set(entry, info.called);
          for (const r of result.componentsResults || []) {
            if (!r.errors || !r.errors.length) continue;
            const id = bare(r.component.id);
            broken.set(id, id);
            if (!reportedOn.has(id)) reportedOn.set(id, new Set());
            for (const e of r.errors) if (typeof e === 'string') reportedOn.get(id).add(e);
          }
        }
      } finally {
        back();
      }
      if (store && unit) unit.stores.push({ reuse: store, entries, runs, runIds });
      else if (store) {
        const loaded = codeLoaded();
        if (loaded) await cacheNote(`${envId}: the compile isn't stored: it loaded code outside the envs' dirs that isn't an installed package's (${loaded})`);
        else await storeCompiles(store, entries, runs, runIds);
      }
    };
    // the task cache: the components whose every compile entry of the env hit (`lookupCompiles`) aren't compiled.
    // Their dists and declarations go back in their capsules first (as their compile wrote them, all of them or
    // none), where the wave's other components' compile finds them - TypeScript's build mode takes a referenced
    // project whose outputs are newer than its inputs as built - and their results are replayed in the wave after
    // it, as the builder records a task's. A wave whose components read each other's compile output without project
    // references (in one program, through a package, in a cycle: what one reads depends on what compiled with it)
    // is reused all together, or not at all
    const inWave = new Set(wave);
    let together = singleProgramEnvs.has(envId) || ids.some((id) => waitsFor(id).some((d) => d !== id && inWave.has(d)));
    // (a TypeScript build of capsules whose automatic types resolve differently: what one's program has depends on the
    // others built with it - `typeRootsDiverge`)
    if (cache && !together && ids.length > 1 && entries.some(({ task }) => compilesTypeScript(task.compilerInstance))) {
      const diverging = typeRootsDiverge(
        ids.map((id) => graphDirs.get(id)).filter(Boolean),
        capsuleNetwork.capsulesRootDir
      );
      if (diverging) {
        together = true;
        await cacheNote(`${envId}: its compile is reused only for all of its ${ids.length} components together: they resolve @types/${diverging} differently, and TypeScript's build shares what one resolves with the others`);
      }
    }
    // (not the components whose project references cross into another env's emit, nor a wave the builder may skip:
    // its uncached run writes nothing)
    // (as one unit: its lookup, taken only when every component of the unit hit)
    const crossing = unit ? [] : ids.filter((id) => crossEnv.has(id));
    for (const id of crossing) if (cache) await cacheNote(`${id}: the compile isn't cached: ${crossEnv.get(id)}`);
    const lookFor = components.filter((c) => ids.includes(bare(c.id)) && !crossEnv.has(bare(c.id)));
    const reuse = unit
      ? unit.lookups.get(waveIndex)
      : cache && !(together && crossing.length) && !compileMayBeSkipped(pipe, entries)
        ? await lookupCompiles(cache, context, entries, lookFor, together, codeLoaded)
        : undefined;
    // (a hit reaching a component whose compile failed in this build is compiled: a failed compile is never what a
    // reused result was made with)
    const closureBroken = (id) => [...closureOf(cache.graph, id)].some((d) => broken.has(d) || ran.dependencyErrors.has(d));
    let take = reuse && (!unit || unit.hit) ? reuse.hits.filter((id) => !closureBroken(id)) : [];
    if (reuse && reuse.together && take.length !== reuse.hits.length) take = [];
    if (unit && take.length !== ids.length) take = [];
    const partlyRestored = new Map();
    if (take.length) {
      const last = entries[entries.length - 1];
      const answer = await ask({ type: 'cache', op: 'restore', task: reuse.cacheTasks.get(last), components: take.map((id) => ({ id, key: reuse.lookups.get(last)[id].key })) });
      const restored = (answer && answer.restored) || {};
      for (const id of take) if (typeof restored[id] === 'string' && restored[id].startsWith('broken')) partlyRestored.set(id, restored[id].replace(/^broken:\s*/, ''));
      // (a restore that failed part of the way: those not written are compiled - and in a wave reused all
      // together, those written too)
      const done = take.filter((id) => restored[id] === 'done');
      take = reuse.together && done.length !== take.length ? [] : done;
      // (one unit: a wave not put back compiles, and the waves after it do)
      if (unit && !take.length) unit.hit = false;
    }
    const replayed = new Set([...take, ...partlyRestored.keys()]);
    const misses = ids.filter((id) => !replayed.has(id));
    if (misses.length) await compile(misses, reuse);
    if (replayed.size) await replayCompiles({ pipe, entries, context, take, partlyRestored, reuse, called, parts, narrowTo, executeTask, executed });
    // (a component whose compile output went back only in part failed: what compiles after it reads its source, as
    // after a failed compile)
    for (const id of partlyRestored.keys()) broken.set(id, id);
    if (reuse) {
      for (const entry of entries) {
        const stats = reused.get(entry) || { context, reused: 0, total: 0 };
        stats.reused += take.length;
        stats.total += ids.length;
        reused.set(entry, stats);
      }
    }
    for (const entry of entries) {
      const ps = parts.get(entry);
      // (a wave with reused results: one result, its rows in the env's order - as one compile of the wave has them)
      if (ps.length > 1 && replayed.size) results.get(entry).push(oneResult(ps, componentsOf(envId)));
      else results.get(entry).push(...ps);
    }
  }
  // (one unit: kept when every wave compiled passed - the files each capsule has now, after the whole compile)
  if (unit && unit.stores.length) {
    const loaded = codeLoaded();
    if (broken.size || !unit.stores.every((s) => s.entries.every((entry) => compilePassed(s.runs.get(entry))))) await cacheNote("the dependencies' compile isn't stored: a component of it failed or reported diagnostics");
    else if (loaded) await cacheNote(`the dependencies' compile isn't stored: it loaded code outside the envs' dirs that isn't an installed package's (${loaded})`);
    else for (const s of unit.stores) await storeCompiles(s.reuse, s.entries, s.runs, s.runIds);
  }
  for (const [entry, stats] of reused) reportReuse(entry.task, stats.context, stats.reused, stats.total);
  const merged = new Map();
  for (const [entry, parts] of results) {
    if (!parts.length) continue;
    const failed = parts.some((p) => !p.artifacts);
    const maps = parts.map((p) => p.artifacts).filter(Boolean);
    merged.set(entry, {
      ...parts[0],
      componentsResults: parts.flatMap((p) => p.componentsResults),
      artifacts: failed ? undefined : maps.length === 1 ? maps[0] : new maps[0].constructor(new Map(maps.flatMap((m) => [...m.hashMap]))),
      startTime: Math.min(...parts.map((p) => p.startTime)),
      endTime: Math.max(...parts.map((p) => p.endTime)),
    });
  }
  return merged;
}

/** The components `id` reaches in a graph (`graph[id]`: what it depends on), transitively, without itself. */
function closureOf(graph, id) {
  const seen = new Set();
  for (const stack = [...((graph && graph[id]) || [])]; stack.length; ) {
    const d = stack.pop();
    if (d === id || seen.has(d)) continue;
    seen.add(d);
    stack.push(...((graph && graph[d]) || []));
  }
  return seen;
}

// the compilers whose output for a component is a function of its inputs - its capsule, the capsules it reaches,
// the compiler's config - and not of a version or of the other components compiled with it (a TypeScript compile
// in one program is, its whole wave reused together): the ones whose compile the task cache reuses. Another
// compiler compiles every time
// (by class, from its own @teambit package - an install's immutable copy: `fromKnownPackage` - not a class of the
// same name elsewhere, nor a workspace's fork of the package)
const REUSABLE_COMPILERS = {
  TypescriptCompiler: ['@teambit/typescript.typescript-compiler', '@teambit/typescript'],
  BabelCompiler: ['@teambit/compilation.babel-compiler', '@teambit/babel'],
  MDXCompiler: ['@teambit/mdx.compilers.mdx-compiler', '@teambit/mdx'],
  MultiCompiler: ['@teambit/multi-compiler', '@teambit/compilation.compilers.multi-compiler'],
};

const knownClasses = new WeakMap();

/**
 * Whether the class `ctor` is one a loaded module of one of the packages `names` exports (as its own value, not
 * through a getter), that module an install's immutable copy (a `.pnpm` store's, or bitx's own runtime's): the
 * compiler bitx vouches for, not a class of the same name.
 */
function fromKnownPackage(ctor, names) {
  if (typeof ctor !== 'function') return false;
  if (knownClasses.has(ctor)) return knownClasses.get(ctor);
  let known = false;
  for (const m of Object.values(require.cache)) {
    const file = m && typeof m.filename === 'string' ? m.filename.split(path.sep).join('/') : '';
    if (!names.some((n) => file.includes(`/node_modules/${n}/`)) || !(file.includes('/node_modules/.pnpm/') || file.includes('/.bitx/'))) continue;
    const exp = m.exports;
    const exports = (k) => {
      const d = Object.getOwnPropertyDescriptor(exp, k);
      return !!d && 'value' in d && d.value === ctor;
    };
    if (exp === ctor || (exp && typeof exp === 'object' && Object.keys(exp).some(exports))) {
      known = true;
      break;
    }
  }
  knownClasses.set(ctor, known);
  return known;
}

/** A TypeScript compiler without custom transformers (`typescriptTransformers`: none, or every list empty). */
function withoutTransformers(compiler) {
  const t = compiler.options && compiler.options.typescriptTransformers;
  if (!t) return true;
  if (typeof t !== 'object') return false;
  return Object.values(t).every((v) => v === undefined || v === null || (Array.isArray(v) && !v.length));
}

/**
 * Babel options whose output bitx vouches doesn't depend on the component's version: presets and plugins named by
 * Babel's own packages only (`@babel/...`, or a path into one) - no function or another package's plugin, which can
 * read package.json - and nothing that brings other config in (`extends`, `env`, `overrides`, a config file, the
 * workspace's root config: `rootConfig`).
 */
function versionFreeBabel(options, rootConfig) {
  if (rootConfig) return false;
  if (!options || typeof options !== 'object') return true;
  if (options.extends || options.env || options.overrides || (options.configFile !== undefined && options.configFile !== false) || options.babelrc === true) return false;
  const babels = (p) => {
    const name = Array.isArray(p) ? p[0] : p;
    return typeof name === 'string' && (/^@babel\//.test(name) || /[\\/]node_modules[\\/]@babel[\\/]/.test(name));
  };
  return [...(options.presets || []), ...(options.plugins || [])].every(babels);
}

// the root Babel config files Babel looks for in its root dir, in its order
const BABEL_ROOT_CONFIGS = ['babel.config.js', 'babel.config.cjs', 'babel.config.mjs', 'babel.config.json', 'babel.config.cts', 'babel.config.ts', 'babel.config.mts'];

/**
 * The config file a Babel compile's options make it load, undefined when none: Bit's compiler turns config files
 * off unless the env's options say otherwise (`configFile` undefined is false), a string names one (from the dir
 * Bit runs in, Babel's cwd), `true` searches the root dir (`root`, else the cwd) - `{ unknown }` when another root
 * mode could search elsewhere.
 */
function babelConfigFile(options) {
  if (!options || typeof options !== 'object' || options.configFile === undefined || options.configFile === false) return undefined;
  if (typeof options.configFile === 'string') return { file: path.resolve(process.cwd(), options.configFile) };
  if (options.rootMode !== undefined && options.rootMode !== 'root') return { unknown: true };
  const root = path.resolve(process.cwd(), typeof options.root === 'string' ? options.root : '.');
  const found = BABEL_ROOT_CONFIGS.map((f) => path.join(root, f)).find((f) => fs.existsSync(f));
  return found ? { file: found } : undefined;
}

/** Whether a Babel config file is code (which can require anything), not data. */
function babelConfigIsCode(file) {
  return /\.([cm]?[jt]s)$/.test(file);
}

/**
 * The config file a Babel compile loads when it's data (`babelConfigFile`, not code: one that is isn't cached -
 * `babelUncacheable`): its name and digest, undefined when there's none.
 */
function babelRootConfig(options) {
  const found = babelConfigFile(options);
  if (!found || !found.file || babelConfigIsCode(found.file)) return undefined;
  try {
    return `${path.basename(found.file)}:${require('crypto').createHash('sha1').update(fs.readFileSync(found.file)).digest('hex')}`;
  } catch {
    return `${path.basename(found.file)}:unreadable`;
  }
}

const localPackageDirs = new Map();

// the files that pin the workspace install's versions: without one, an npm or yarn install's real dir isn't trusted
const LOCKFILES = ['pnpm-lock.yaml', 'bit.lock', 'node_modules/.bitx-install.json', 'package-lock.json', 'npm-shrinkwrap.json', 'yarn.lock'];
let lockedInstall;

/**
 * Whether `file` (a resolved path) is an install's copy of a package, its code its version's - a `.pnpm` store's
 * (not a `file:` or `link:` dependency's node, which is a dir's copy), bitx's own runtime's, an npm or yarn install's
 * real dir under a `node_modules` when a lockfile pins the workspace's versions (they're in the key: the lockfiles,
 * the resolved packages) - and not workspace code: not a workspace component's link dir in node_modules (its
 * package.json `_bit_local`: its source files are links into the workspace, its dist the workspace's compile's).
 */
function installCopy(file) {
  const parts = file.split(path.sep);
  const store = parts.indexOf('.pnpm');
  if (store >= 0) return !/(^|@)(file|link)\+/.test(parts[store + 1] || '');
  if (parts.includes('.bitx')) return true;
  const at = parts.lastIndexOf('node_modules');
  if (at < 0 || at + 1 >= parts.length) return false;
  if (lockedInstall === undefined) lockedInstall = LOCKFILES.some((f) => fs.existsSync(path.join(process.cwd(), f)));
  if (!lockedInstall) return false;
  const dir = parts.slice(0, at + (parts[at + 1].startsWith('@') ? 3 : 2)).join(path.sep);
  if (!localPackageDirs.has(dir)) {
    let local = true;
    try {
      local = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'))._bit_local === true;
    } catch {}
    localPackageDirs.set(dir, local);
  }
  return !localPackageDirs.get(dir);
}

// workspace component link dirs (`workspaceComponentDir`): dir → whether its package.json says `_bit_local`
const componentLinkDirs = new Map();

/**
 * The workspace component's link dir in node_modules that `file` (a resolved path) is in - its package.json
 * `_bit_local`, its dist the workspace's compile's - undefined when it isn't in one (a store's copy, a real dir of an
 * install, a file outside any node_modules, a dir whose package.json can't be read).
 */
function workspaceComponentDir(file) {
  const parts = file.split(path.sep);
  if (parts.includes('.pnpm') || parts.includes('.bitx')) return undefined;
  const at = parts.lastIndexOf('node_modules');
  if (at < 0 || at + 1 >= parts.length) return undefined;
  const dir = parts.slice(0, at + (parts[at + 1].startsWith('@') ? 3 : 2)).join(path.sep);
  if (!componentLinkDirs.has(dir)) {
    let local = false;
    try {
      local = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'))._bit_local === true;
    } catch {}
    componentLinkDirs.set(dir, local);
  }
  return componentLinkDirs.get(dir) ? dir : undefined;
}

/**
 * The file Babel loads for a plugin or preset named `name` (`type`: `plugin` or `preset`) in options whose dirname
 * is `from` (the dir Bit runs in, for the options a compiler passes it), resolved as Babel does: a path as it is,
 * `module:x` as `x`, else its standardized name only (`@babel/x` → `@babel/plugin-x`, `@scope/x` →
 * `@scope/babel-plugin-x`, `@scope` → `@scope/babel-plugin`, `x` → `babel-plugin-x`). Undefined when it doesn't
 * resolve.
 */
function resolveBabelName(name, type, from) {
  let id = name;
  if (path.isAbsolute(name) || /^\.\.?([\\/]|$)/.test(name)) id = path.resolve(from, name);
  else if (name.startsWith('module:')) id = name.slice('module:'.length);
  else {
    const m = name.match(/^(@[^/]+)(?:\/(.+))?$/);
    if (m && m[1] === '@babel' && m[2]) id = m[2].startsWith(`${type}-`) ? name : `@babel/${type}-${m[2]}`;
    else if (m && m[2]) id = m[2].startsWith(`babel-${type}`) ? name : `${m[1]}/babel-${type}-${m[2]}`;
    else if (m) id = `${m[1]}/babel-${type}`;
    else id = name.startsWith(`babel-${type}-`) ? name : `babel-${type}-${name}`;
  }
  try {
    return fs.realpathSync(require.resolve(id, { paths: [from] }));
  } catch {
    return undefined;
  }
}

/**
 * Why Babel options (`options`, their dirname `from`) can make a compile's output depend on code its key doesn't
 * have, undefined when they can't: a plugin or preset named by a string that doesn't resolve into an install's copy
 * (`installCopy`) - a path into the workspace, a workspace component linked in node_modules: Babel loads it itself,
 * and its code isn't the env's (whose dir is in the key) - or an `extends` that doesn't. One given as a value is the
 * env's (`workspaceCodeOf` follows what the env's modules load).
 */
function babelNamesUncacheable(options, from) {
  if (!options || typeof options !== 'object') return undefined;
  if (options.extends !== undefined) {
    const file = typeof options.extends === 'string' ? (() => { try { return fs.realpathSync(path.resolve(from, options.extends)); } catch { return undefined; } })() : undefined;
    if (!file || !installCopy(file)) return `its Babel options extend ${String(options.extends)}, which isn't an installed package's`;
  }
  const named = [...(options.presets || []).map((p) => ['preset', p]), ...(options.plugins || []).map((p) => ['plugin', p])];
  for (const [type, p] of named) {
    const name = Array.isArray(p) ? p[0] : p;
    if (typeof name !== 'string') continue;
    const file = resolveBabelName(name, type, from);
    if (!file) return `its Babel ${type} ${name} doesn't resolve`;
    if (!installCopy(file)) return `its Babel ${type} ${name} isn't an installed package's (${file})`;
  }
  // (the options of its `env` sections and `overrides`, too)
  const nested = [...Object.values(options.env && typeof options.env === 'object' ? options.env : {}), ...(Array.isArray(options.overrides) ? options.overrides : [])];
  for (const o of nested) {
    const why = babelNamesUncacheable(o, from);
    if (why) return why;
  }
  return undefined;
}

/**
 * Why a Babel compile's output can depend on code its key doesn't have, undefined when it can't: its options'
 * (`babelNamesUncacheable`), the config file it loads (`babelConfigFile`) being code - which can require anything -
 * or one bitx can't tell, or the names in a JSON one (whose own content is in the key: `babelRootConfig`).
 */
function babelUncacheable(options) {
  const named = babelNamesUncacheable(options, process.cwd());
  if (named) return named;
  // (`.babelrc` files: looked for from each file up to its package's root, wherever that is)
  if (options && (options.babelrc === true || options.babelrcRoots !== undefined)) return "its Babel options load .babelrc files, which bitx doesn't follow";
  const config = babelConfigFile(options);
  if (!config) return undefined;
  if (config.unknown) return `its Babel options' root mode (${options.rootMode}) can load a config file bitx doesn't know`;
  if (babelConfigIsCode(config.file)) return `the Babel config file it loads is code (${config.file})`;
  let parsed;
  try {
    parsed = JSON.parse(fs.readFileSync(config.file, 'utf8'));
  } catch {
    return `the Babel config file it loads isn't JSON bitx can read (${config.file})`;
  }
  if (parsed && (parsed.babelrc === true || parsed.babelrcRoots !== undefined)) return `the Babel config file it loads turns on .babelrc files (${config.file})`;
  const inFile = babelNamesUncacheable(parsed, path.dirname(config.file));
  return inFile && `${inFile}, in ${config.file}`;
}

// the files browserslist reads, looked for from a dir up to the filesystem's root (package.json: its `browserslist`)
const BROWSERSLIST_FILES = ['.browserslistrc', 'browserslist', 'browserslist-stats.json', 'package.json'];
/**
 * What a Babel compile's targets can come from besides its options (`babelOptions`: each Babel compiler's, and the
 * JSON config file it loads): browserslist's config - `.browserslistrc`, `browserslist`, the stats file, a
 * package.json's `browserslist` - from every dir it can look in up to the filesystem's root (the dir Bit runs in,
 * Babel's `cwd` and `root`, preset-env's `configPath`, the capsules root `capsulesRoot`, whose capsules' own are
 * their files), and the files `BROWSERSLIST_CONFIG`, `BROWSERSLIST_STATS` and `browserslistConfigFile` name (the
 * environment variables are every key's: bitx keys the whole environment). `{ inputs }` for the key, or
 * `{ uncacheable }`: a config extending another (a shareable config is code, a path another file), one bitx can't
 * read.
 */
function babelEnvironment(babelOptions, capsulesRoot) {
  if (!babelOptions.length) return { inputs: {} };
  const all = [];
  const collect = (o) => {
    if (!o || typeof o !== 'object') return;
    all.push(o);
    for (const n of [...Object.values(o.env && typeof o.env === 'object' ? o.env : {}), ...(Array.isArray(o.overrides) ? o.overrides : [])]) collect(n);
  };
  for (const o of babelOptions) {
    collect(o);
    const config = babelConfigFile(o);
    if (config && config.file && !babelConfigIsCode(config.file)) {
      try {
        collect(JSON.parse(fs.readFileSync(config.file, 'utf8')));
      } catch {}
    }
  }
  const starts = new Set([process.cwd()]);
  if (capsulesRoot) starts.add(path.resolve(capsulesRoot));
  const named = [];
  for (const o of all) {
    for (const k of ['cwd', 'root']) if (typeof o[k] === 'string') starts.add(path.resolve(process.cwd(), o[k]));
    if (typeof o.browserslistConfigFile === 'string') named.push(path.resolve(process.cwd(), o.browserslistConfigFile));
    for (const p of o.presets || []) {
      const opts = Array.isArray(p) ? p[1] : undefined;
      if (opts && typeof opts === 'object' && typeof opts.configPath === 'string') starts.add(path.resolve(process.cwd(), opts.configPath));
    }
  }
  for (const v of ['BROWSERSLIST_CONFIG', 'BROWSERSLIST_STATS']) if (process.env[v]) named.push(path.resolve(process.cwd(), process.env[v]));
  const files = new Set(named);
  for (const start of starts) {
    for (let dir = start; ; dir = path.dirname(dir)) {
      for (const f of BROWSERSLIST_FILES) if (fs.existsSync(path.join(dir, f))) files.add(path.join(dir, f));
      if (path.dirname(dir) === dir) break;
    }
  }
  const inputs = { files: {} };
  for (const file of [...files].sort()) {
    let text;
    try {
      text = fs.readFileSync(file, 'utf8');
    } catch {
      if (named.includes(file)) return { uncacheable: `bitx can't read ${file}, which browserslist reads` };
      continue;
    }
    if (path.basename(file) === 'package.json') {
      let field;
      try {
        field = JSON.parse(text).browserslist;
      } catch {
        return { uncacheable: `bitx can't read ${file}'s browserslist` };
      }
      if (field === undefined) continue;
      text = JSON.stringify(field);
    }
    if (/\bextends\b/.test(text)) return { uncacheable: `the browserslist config ${file} extends another` };
    inputs.files[file] = require('crypto').createHash('sha1').update(text).digest('hex');
  }
  return { inputs };
}

// the build's capsules root (its real path), set by `run`: what's under it is the build's own, keyed by the graph
let capsulesRootReal;
// whether the build reuses test results (opt-in), set by `run`
let testCacheOn = false;
// the most files a dir a config names may have for bitx to hash it: a bigger one isn't cached
const MAX_NAMED_DIR_FILES = 2000;

/**
 * The content of the files and dirs a compiler's config (`config`, `kind`: `tsconfig` or `babel`) names outside the
 * capsules and the installs - which its key would otherwise have only by their paths: an absolute path anywhere in
 * it, a `./`/`../` one in Babel's options (from the dir Bit runs in), the chain of tsconfigs it `extends` (an absolute
 * path, or a package the workspace resolves to a non-installed dir - each one read with TypeScript's parser
 * (`ts`) and named paths in it resolved from its own dir). `{ files }` (path → digest: a file's content, a dir's
 * files', `missing`), or `{ uncacheable }`: a glob or a relative `include` bitx can't enumerate outside the capsule,
 * an `extends` that leaves the capsule by a relative path, a dir too big, a tsconfig it can't read.
 */
/**
 * A path a config names as a key input: undefined when its content is keyed already (`skip(real)`: an install's
 * copy, the capsules root, an env's dir), else its file's content, its dir's files (throws past
 * `MAX_NAMED_DIR_FILES`), or `missing`.
 */
function namedPathDigest(p, skip) {
  const sha = (b) => require('crypto').createHash('sha1').update(b).digest('hex');
  let real;
  try {
    real = fs.realpathSync(p);
  } catch {
    return 'missing';
  }
  if (skip(real)) return undefined;
  if (fs.statSync(real).isFile()) return sha(fs.readFileSync(real));
  const list = [];
  const walk = (dir, rel) => {
    for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
      if (list.length > MAX_NAMED_DIR_FILES) return;
      const r = rel ? `${rel}/${e.name}` : e.name;
      const full = path.join(dir, e.name);
      if (e.isDirectory()) walk(full, r);
      else if (e.isFile()) list.push(`${r}:${sha(fs.readFileSync(full))}`);
      else if (e.isSymbolicLink()) list.push(`${r}->${fs.readlinkSync(full)}`);
    }
  };
  walk(real, '');
  if (list.length > MAX_NAMED_DIR_FILES) throw new Error(`${real} has more than ${MAX_NAMED_DIR_FILES} files`);
  return sha(list.sort().join('\n'));
}

function configFileInputs(config, kind, ts, capsuleDir) {
  const files = {};
  const skip = (real) => installCopy(real) || (capsulesRootReal && inside(real, capsulesRootReal));
  const glob = (s) => /[*?{}[\]]/.test(s);
  const add = (p) => {
    if (p in files) return;
    const d = namedPathDigest(p, skip);
    if (d !== undefined) files[p] = d;
  };
  const readTsconfig = (file) => {
    const text = fs.readFileSync(file, 'utf8');
    const parsed = ts && typeof ts.parseConfigFileTextToJson === 'function' ? ts.parseConfigFileTextToJson(file, text) : { config: JSON.parse(text) };
    if (parsed.error || !parsed.config) throw new Error(`can't read ${file}`);
    return parsed.config;
  };
  // (`base`: the dir a relative path in it is from - none: the capsule's, which its tree keys)
  const scan = (value, base, key) => {
    if (typeof value === 'string') {
      const s = value;
      const relative = /^\.\.?([\\/]|$)/.test(s);
      if (!path.isAbsolute(s) && !(relative && base)) {
        if (kind === 'tsconfig' && key === 'extends' && /^\.\.([\\/]|$)/.test(s)) throw new Error(`its tsconfig extends ${s}, outside the capsule`);
        return;
      }
      if (glob(s)) throw new Error(`its config names ${s}, a pattern bitx can't follow outside the capsule`);
      const p = path.isAbsolute(s) ? s : path.resolve(base, s);
      add(p);
      return;
    }
    if (Array.isArray(value)) value.forEach((v) => scan(v, base, key));
    else if (value && typeof value === 'object') for (const [k, v] of Object.entries(value)) scan(v, base, k);
  };
  // a tsconfig's `extends` chain: the named ones read too, their paths from their own dir
  const followExtends = (cfg, from, seen) => {
    const ext = cfg && cfg.extends;
    for (const e of Array.isArray(ext) ? ext : ext ? [ext] : []) {
      if (typeof e !== 'string') continue;
      let file;
      if (path.isAbsolute(e)) file = e;
      else if (/^\.\.?([\\/]|$)/.test(e)) file = from ? path.resolve(from, e) : undefined;
      else {
        // (a package: from the tsconfig's own dir, as TypeScript resolves it - the top one's is the capsule's)
        const at = from || capsuleDir || process.cwd();
        try {
          file = require.resolve(e.endsWith('.json') ? e : `${e}${e.includes('/') ? '' : '/tsconfig.json'}`, { paths: [at] });
        } catch {
          try {
            file = require.resolve(e, { paths: [at] });
          } catch {}
        }
        if (!file) throw new Error(`its tsconfig extends ${e}, which bitx can't resolve`);
      }
      if (!file) continue;
      let real;
      try {
        real = fs.realpathSync(file);
      } catch {
        add(file);
        continue;
      }
      if (skip(real) || seen.has(real)) continue;
      seen.add(real);
      add(real);
      const inner = readTsconfig(real);
      const dir = path.dirname(real);
      // (its own `include`, `files` and `exclude` are from its dir: patterns there aren't followed)
      for (const k of ['include', 'files']) if (inner[k] !== undefined) throw new Error(`the tsconfig it extends (${real}) has its own ${k}, from outside the capsule`);
      scan(inner.compilerOptions || {}, dir, 'compilerOptions');
      followExtends(inner, dir, seen);
    }
  };
  try {
    if (kind === 'tsconfig') {
      scan(config, undefined, '');
      followExtends(config, undefined, new Set());
    } else {
      // Babel's options: a plugin's or preset's options' paths, from the dir Bit runs in (Babel's cwd)
      const all = [];
      const collect = (o) => {
        if (!o || typeof o !== 'object') return;
        all.push(o);
        for (const n of [...Object.values(o.env && typeof o.env === 'object' ? o.env : {}), ...(Array.isArray(o.overrides) ? o.overrides : [])]) collect(n);
      };
      collect(config);
      for (const o of all) for (const p of [...(o.presets || []), ...(o.plugins || [])]) if (Array.isArray(p) && p.length > 1) scan(p.slice(1), process.cwd(), '');
    }
  } catch (e) {
    return { uncacheable: (e && e.message) || String(e) };
  }
  return { files };
}

/**
 * Whether a config's string `s` is a regex that Windows' `path.isAbsolute` takes for a path on the current drive (one
 * leading `\` or `/`, no drive letter, not UNC): a Jest `moduleNameMapper` key such as `\.(jpg|png)$` - Jest's own
 * base config has one - which read as a pattern bitx can't follow left every Jest env's tests uncached on Windows. Only
 * when its first segment has a pattern's characters (`special`) and names nothing at the drive's root: a path on the
 * drive is still one (and every path a config's `require.resolve` gives has its drive). `p`: the path module,
 * `exists`: whether a path exists (a Windows one in the unit test).
 */
function driveRootRegex(s, special, p = path, exists = fs.existsSync) {
  if (p.sep !== '\\' || !/^[\\/](?![\\/])/.test(s)) return false;
  const first = s.slice(1).split(/[\\/]/)[0];
  if (!special.test(first)) return false;
  try {
    return !exists(p.resolve(s.slice(0, 1 + first.length)));
  } catch {
    return false;
  }
}

/**
 * The content of the files and dirs a tester's or linter's config names (`tool`: its instance) outside what its key
 * has already (the installs, the capsules root, the env's dir `envDir`): its config file (`jestConfig`,
 * `configPath`, a `config`/`mochaConfig`/`vitestConfig` path - required, as the tool does, for its values) or object
 * (`config`, `options`), every path in it - absolute, `<rootDir>/…` and `./`/`../` from the config file's dir (where
 * Jest's rootDir is), a module name that resolves to a non-installed file (a `setupFiles` entry, a transform, a
 * test environment, a `moduleNameMapper` target, ESLint's plugins and `parserOptions.project`). `{ files }`, or
 * `{ uncacheable }`: a config that's a function (made at run time), a pattern bitx can't enumerate outside the
 * capsules, a dir too big, a config file bitx can't load. (What a test reads at run time - a fixture by a
 * cwd-relative path - isn't a config's: not keyed.)
 */
async function toolConfigInputs(tool, envDir) {
  const files = {};
  const skip = (real) => installCopy(real) || (capsulesRootReal && inside(real, capsulesRootReal)) || (envDir && inside(real, envDir));
  // (a workspace file by its path in the workspace: a moved workspace's results still hit)
  const ws = process.cwd();
  const add = (p) => {
    const at = inside(p, ws) ? `<workspace>/${path.relative(ws, p).split(path.sep).join('/')}` : p;
    if (at in files) return;
    const d = namedPathDigest(p, skip);
    if (d !== undefined) files[at] = d;
  };
  const special = /[*?{}[\]$()|^+]/;
  const seen = new Set();
  const scan = (value, base, depth) => {
    if (depth > 12) return;
    if (typeof value === 'string') {
      let s = value;
      if (s.startsWith('<rootDir>')) s = path.join(base, s.slice('<rootDir>'.length));
      else if (/^\.\.?([\\/]|$)/.test(s)) s = path.resolve(base, s);
      else if (driveRootRegex(s, special)) return;
      else if (!path.isAbsolute(s)) {
        // (a module name: what it resolves to, when that's a file outside what's keyed)
        if (!/^(@[\w.-]+\/)?[\w.-]+(\/[\w.-]+)*$/.test(s) || s.length > 200) return;
        let file;
        try {
          file = require.resolve(s, { paths: [base] });
        } catch {
          return;
        }
        if (path.isAbsolute(file)) add(file);
        return;
      }
      if (special.test(s)) {
        // (a pattern: fine inside what's keyed - its fixed head - else not followed)
        const head = s.split(/[\\/]/).reduce((acc, seg) => (acc.done || special.test(seg) ? { done: true, parts: acc.parts } : { done: false, parts: [...acc.parts, seg] }), { done: false, parts: [] }).parts.join(path.sep);
        let real = head;
        try {
          real = fs.realpathSync(head);
        } catch {}
        if (head && skip(real)) return;
        throw new Error(`its config names ${value}, a pattern bitx can't follow outside the capsules`);
      }
      add(s);
      return;
    }
    if (typeof value === 'function') return;
    if (!value || typeof value !== 'object' || seen.has(value)) return;
    seen.add(value);
    if (Array.isArray(value)) value.forEach((v) => scan(v, base, depth + 1));
    else {
      const proto = Object.getPrototypeOf(value);
      if (proto !== Object.prototype && proto !== null) return;
      for (const [k, v] of Object.entries(value)) {
        scan(k, base, depth + 1);
        scan(v, base, depth + 1);
      }
    }
  };
  try {
    for (const k of ['jestConfig', 'configPath', 'config', 'mochaConfig', 'vitestConfig', 'options']) {
      const v = tool && tool[k];
      if (typeof v === 'string' && path.isAbsolute(v)) {
        add(v);
        if (/\.(c?js|json|mjs)$/.test(v) && fs.existsSync(v)) {
          // (an ES module config - Vitest's `vitest.config.mjs` - by import())
          const loaded = v.endsWith('.mjs') ? await import(require('url').pathToFileURL(v).href) : require(v);
          const cfg = loaded && (loaded.__esModule || v.endsWith('.mjs')) && loaded.default ? loaded.default : loaded;
          if (typeof cfg === 'function') throw new Error(`its config ${v} is a function, made at run time`);
          scan(cfg, path.dirname(v), 0);
        } else if (/\.(ts|cts|mts)$/.test(v)) {
          throw new Error(`its config ${v} isn't one bitx can load`);
        }
      } else if (v && typeof v === 'object') scan(v, process.cwd(), 0);
    }
  } catch (e) {
    return { uncacheable: (e && e.message) || String(e) };
  }
  return { files };
}

/**
 * A compile task's compiler as the task cache sees it: undefined when it isn't one whose output it reuses
 * (`REUSABLE_COMPILERS`, or a MultiCompiler of them), else whether it compiles its components in one program,
 * whether its output can't depend on the component's version (`versionFree`: a TypeScript compile without
 * transformers, a Babel one with Babel's own presets and plugins only - a custom one could inline package.json's
 * version), its identity for the key (its class, version, id, dist dir, artifact and config, its compilers'), and
 * why its output can depend on code the key doesn't have (`uncacheable`: `babelUncacheable`), if it can.
 */
function compilerKind(compiler, capsuleDir) {
  if (!compiler || typeof compiler !== 'object') return undefined;
  const kind = compiler.constructor && compiler.constructor.name;
  if (!REUSABLE_COMPILERS[kind] || !fromKnownPackage(compiler.constructor, REUSABLE_COMPILERS[kind])) return undefined;
  let children = [];
  if (kind === 'MultiCompiler') {
    children = (Array.isArray(compiler.compilers) ? compiler.compilers : []).map((c) => compilerKind(c, capsuleDir));
    if (!children.length || children.some((c) => !c)) return undefined;
  }
  let config = null;
  try {
    config = typeof compiler.displayConfig === 'function' ? compiler.displayConfig() : null;
  } catch {}
  // (Babel's displayConfig is its transform options, which it sets the file it compiles last on: not an input)
  if (typeof config === 'string') {
    try {
      const parsed = JSON.parse(config);
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        delete parsed.filename;
        delete parsed.sourceFileName;
        config = parsed;
      }
    } catch {}
  }
  let version = null;
  try {
    version = kind === 'TypescriptCompiler' ? (compiler.tsModule && compiler.tsModule.version) || null : typeof compiler.version === 'function' ? compiler.version() : null;
  } catch {}
  const rootConfig = kind === 'BabelCompiler' ? babelRootConfig(compiler.transformOptions) : undefined;
  // (the files its config names outside the capsules: their content, `configFileInputs`)
  const named =
    kind === 'TypescriptCompiler'
      ? configFileInputs(compiler.tsconfig || (config && typeof config === 'object' ? config : {}), 'tsconfig', compiler.tsModule, capsuleDir)
      : kind === 'BabelCompiler'
        ? configFileInputs(compiler.transformOptions || {}, 'babel')
        : { files: {} };
  const uncacheable = (kind === 'BabelCompiler' ? babelUncacheable(compiler.transformOptions) : children.map((c) => c.uncacheable).find(Boolean)) || named.uncacheable;
  const versionFree =
    kind === 'MultiCompiler' ? children.every((c) => c.versionFree) : kind === 'TypescriptCompiler' ? withoutTransformers(compiler) : kind === 'BabelCompiler' ? versionFreeBabel(compiler.transformOptions, rootConfig) : false;
  const singleProgram = !!(compiler.options && compiler.options.singleProgramCompilation) || children.some((c) => c.singleProgram);
  const describe = plain({
    kind,
    version: version === null ? null : String(version),
    id: compiler.id || null,
    displayName: compiler.displayName || null,
    distDir: compiler.distDir || null,
    artifactName: compiler.artifactName || null,
    shouldCopyNonSupportedFiles: compiler.shouldCopyNonSupportedFiles === undefined ? null : !!compiler.shouldCopyNonSupportedFiles,
    config: typeof config === 'string' ? config : plain(config) || null,
    babelRootConfig: rootConfig || null,
    configFiles: named.files || null,
    compilers: children.map((c) => c.describe),
  });
  const babelOptions = kind === 'BabelCompiler' ? [compiler.transformOptions || {}] : children.flatMap((c) => c.babelOptions);
  return describe === undefined ? undefined : { singleProgram, versionFree, describe, uncacheable, babelOptions };
}

/**
 * What an env's TypeScript build emits for a capsule it builds through a project reference, as far as bitx can
 * tell: its TypeScript compilers' versions and modes, when none has custom transformers (a referenced project is
 * built with its own tsconfig - the transformers are the building compiler's); undefined when one has, or the env
 * has no TypeScript compiler. Two envs with the same one build another's capsule as its own env does.
 */
function emitIdentity(entries) {
  const ts = [];
  const walk = (c) => {
    if (!c || typeof c !== 'object') return;
    const kind = c.constructor && c.constructor.name;
    if (kind === 'MultiCompiler') (Array.isArray(c.compilers) ? c.compilers : []).forEach(walk);
    else if (kind === 'TypescriptCompiler') ts.push(c);
  };
  for (const e of entries) walk(e.task.compilerInstance);
  if (!ts.length) return undefined;
  const ids = ts.map((c) => {
    const m = c.tsModule;
    if (!withoutTransformers(c) || !m || !m.version) return undefined;
    return `${m.version}:${typeof m.createProgram === 'function' ? 'api' : 'native'}`;
  });
  return ids.some((i) => !i) ? undefined : [...new Set(ids)].sort().join(',');
}

/** Whether a compile task's compiler is TypeScript's, or a MultiCompiler with one. */
function compilesTypeScript(compiler) {
  if (!compiler || typeof compiler !== 'object') return false;
  const kind = compiler.constructor && compiler.constructor.name;
  if (kind === 'TypescriptCompiler') return true;
  return kind === 'MultiCompiler' && Array.isArray(compiler.compilers) && compiler.compilers.some(compilesTypeScript);
}

/**
 * Whether the capsules `dirs` (a wave's, compiled by one TypeScript build) resolve an automatic type differently -
 * a name in a capsule's `node_modules/@types` the others resolve to another package or not at all (each project's
 * type roots are its capsule's `node_modules/@types`, then the capsules root's and up, the same for all). TypeScript's
 * build mode resolves a `/// <reference types>` in a package the projects share once, from the type roots of the
 * first project that reaches it: what a project's program has then depends on the projects compiled with it, so a
 * component compiled alone can get another program than in a build of them all. Such a wave is reused all together.
 * Returns the first name that differs.
 */
function typeRootsDiverge(dirs, capsulesRootDir) {
  const typesOf = (dir) => {
    const at = path.join(dir, 'node_modules', '@types');
    const out = new Map();
    let names = [];
    try {
      names = fs.readdirSync(at);
    } catch {
      return out;
    }
    for (const n of names) {
      if (n.startsWith('.')) continue;
      let real = path.join(at, n);
      try {
        real = fs.realpathSync(real);
      } catch {}
      out.set(n, real);
    }
    return out;
  };
  const root = capsulesRootDir ? typesOf(capsulesRootDir) : new Map();
  const own = dirs.map(typesOf);
  const names = new Set(own.flatMap((m) => [...m.keys()]));
  for (const n of names) {
    const seen = new Set(own.map((m) => m.get(n) || root.get(n) || ''));
    if (seen.size > 1) return n;
  }
  return undefined;
}

/**
 * The components whose compile isn't cached for their project references across envs: a component whose
 * references (transitively: TypeScript's build mode builds what a referenced project references) reach a capsule
 * of another env whose emit isn't its own env's (`emitIdentity`), and that capsule. Its env's TypeScript build
 * writes that capsule's outputs when it compiles first - with its own transformers, its own TypeScript - and a
 * reused compile wouldn't run it: the other env would compile the capsule itself.
 */
function crossEnvReferences(envIds, componentsOf, run, graphDirs) {
  const envOf = new Map();
  for (const envId of envIds) for (const id of componentsOf(envId)) envOf.set(id, envId);
  const emit = new Map(envIds.map((envId) => [envId, emitIdentity(run.filter(({ env }) => env.id === envId))]));
  const idAt = new Map([...graphDirs].map(([id, dir]) => [dir, id]));
  const refs = new Map();
  const refsOf = (id) => {
    if (!refs.has(id)) refs.set(id, [...tsconfigReferences(graphDirs.get(id) || '')].map((d) => idAt.get(d)).filter(Boolean));
    return refs.get(id);
  };
  const out = new Map();
  for (const [id, envId] of envOf) {
    const seen = new Set();
    for (const stack = [...refsOf(id)]; stack.length; ) {
      const d = stack.pop();
      if (d === id || seen.has(d)) continue;
      seen.add(d);
      stack.push(...refsOf(d));
    }
    const foreign = [...seen].filter((d) => envOf.has(d) && envOf.get(d) !== envId && (!emit.get(envId) || emit.get(envId) !== emit.get(envOf.get(d))));
    if (!foreign.length) continue;
    if (!out.has(id)) out.set(id, `its project references reach ${foreign.join(', ')} of another env, which its env's TypeScript build writes`);
    for (const d of foreign) if (!out.has(d)) out.set(d, `${id} of another env references it: that env's TypeScript build writes it`);
  }
  return out;
}

// (compile reuse) every module the build's process resolved since `recordLoads` - CommonJS and ESM alike, a
// require, an import(), a require of ESM - by its real path: `edges` (what each file resolved; '' for none's) and
// `seq` (the order each was first resolved in); null when not recorded (Node without `module.registerHooks`)
let loads = null;

/**
 * Records every module resolution from now on (`loads`), through Node's in-thread module hooks
 * (`module.registerHooks`, Node 22.15/23.5 on): what the task cache's compile guards look at
 * (`workspaceCodeOf`, `workspaceCodeLoadedSince`). Without them nothing is recorded - and no compile is cached.
 */
function recordLoads() {
  const Module = require('module');
  if (typeof Module.registerHooks !== 'function') return;
  const { fileURLToPath } = require('url');
  const real = new Map();
  const toFile = (url) => {
    if (typeof url !== 'string' || !url.startsWith('file:')) return undefined;
    if (!real.has(url)) {
      let f;
      try {
        f = fileURLToPath(url);
        f = fs.realpathSync(f);
      } catch {}
      real.set(url, f);
    }
    return real.get(url);
  };
  const recorded = { edges: new Map(), seq: new Map(), count: 0 };
  Module.registerHooks({
    resolve(specifier, context, nextResolve) {
      const r = nextResolve(specifier, context);
      try {
        const child = toFile(r && r.url);
        if (child) {
          if (!recorded.seq.has(child)) recorded.seq.set(child, ++recorded.count);
          const parent = toFile(context && context.parentURL) || '';
          if (!recorded.edges.has(parent)) recorded.edges.set(parent, new Set());
          recorded.edges.get(parent).add(child);
        }
      } catch {}
      return r;
    },
  });
  loads = recorded;
}

/** Why bitx can't tell what a compile ran (`loads` not recorded), undefined when it can. */
function loadsUnknown() {
  return loads ? undefined : "this Node doesn't have module.registerHooks (22.15 or 23.5 on): bitx can't record what the env loads";
}

/**
 * Code the env's own modules (those under `envDir`) load outside its dir that isn't an install's copy
 * (`installCopy`), wherever it is - in the workspace, a sibling dir of a monorepo, a linked package outside it -
 * directly or through each other, or through an installed package (a loader taking a path): every module resolution
 * of the process is recorded (`loads`: require, import() and ESM alike). An env importing a Babel plugin or a
 * TypeScript transformer from another workspace component or extending another workspace env loads a workspace
 * component's link dir in node_modules (`workspaceComponentDir`): its dir is in `dirs`, hashed into the key beside
 * the env's own, and what it loads is followed in turn. Code anywhere else (a file required by its path, a sibling
 * dir of a monorepo, a linked package outside the workspace) is code the key doesn't have: `outside`, the first such
 * file, undefined when there's none (the reason, when nothing was recorded: `loadsUnknown`). What Bit's and bitx's
 * own runtime (a `.bitx` copy, keyed by its version) loads isn't followed: Bit loads the workspace's aspects through
 * it.
 */
function workspaceCodeOf(envDir) {
  if (!loads) return { outside: loadsUnknown(), dirs: [] };
  const seen = new Set();
  const dirs = new Set();
  const stack = [...loads.seq.keys()].filter((f) => inside(f, envDir));
  while (stack.length) {
    const f = stack.pop();
    if (seen.has(f)) continue;
    seen.add(f);
    if (!inside(f, envDir)) {
      if (installCopy(f)) {
        if (f.split(path.sep).includes('.bitx')) continue;
      } else {
        const dir = workspaceComponentDir(f);
        if (!dir) return { outside: f, dirs: [] };
        dirs.add(dir);
      }
    }
    stack.push(...(loads.edges.get(f) || []));
  }
  return { outside: undefined, dirs: [...dirs].sort() };
}

/** Whether the path `f` is `dir` or under it. */
function inside(f, dir) {
  return f === dir || f.startsWith(dir + path.sep);
}

/**
 * Code first resolved after `mark` (`loads.count` then) outside the build's env dirs (`envDirs`) that isn't an
 * install's copy (`installCopy`), wherever it is and whoever loaded it (require, import() alike). A compile that
 * loads such code - a Babel plugin Babel loads itself, what a config file requires - ran code its key doesn't have:
 * its output isn't stored. The first such file, undefined when there's none. (Since the build's compiles began: the
 * workspace's aspects Bit loaded first run in every build, and aren't what a compile loads - what the env loads at
 * any time is `workspaceCodeOf`'s.)
 */
function workspaceCodeLoadedSince(mark, envDirs) {
  if (!loads) return loadsUnknown();
  for (const [file, n] of loads.seq) {
    if (n <= mark || installCopy(file) || envDirs.some((d) => inside(file, d))) continue;
    return file;
  }
  return undefined;
}

/** The env's code dir (its aspect's, resolved), undefined when it can't be found. */
function envDirOf(context) {
  try {
    return fs.realpathSync(context.envRuntime.envAspectDefinition.aspectPath);
  } catch {
    return undefined;
  }
}

/**
 * Whether the builder can skip a wave's compile tasks (`entries`): a task they depend on failed, or the first failure
 * stops the rest - then or after one of them fails (more than one compile task, one depending on another). A
 * reused compile's files go back before the misses compile: never when the builder may skip the task, whose
 * uncached run writes nothing.
 */
function compileMayBeSkipped(pipe, entries) {
  try {
    if (pipe.failedDependencyTask) return true;
    if (pipe.options && pipe.options.exitOnFirstFailedTask && (pipe.failedTasks.length || entries.length > 1)) return true;
    return entries.some(({ task }) => Array.isArray(task.dependencies) && task.dependencies.length > 0);
  } catch {
    return true;
  }
}

/** A note for bitx's log (`task cache: …`): why a compile isn't cached. */
async function cacheNote(text) {
  await ask({ type: 'cache', op: 'note', text });
}

/**
 * A wave's lookup of its components (`components`, none of them failed) for each of its env's compile tasks
 * (`entries`): undefined when one of them isn't cached (`compilerKind`), when the env's code isn't all in its dir and
 * the workspace components' dirs it loads (`workspaceCodeOf`: the key has those dirs') or can't be found, or the cache
 * is off. A component is a hit when
 * every entry's lookup is: its files (kept with the last entry's) written later, by `replayCompiles`. The key has
 * the capsule's dir (a compile's output names it: `dist/tsconfig.json`'s references), and the versions in
 * package.json unless every compiler is `versionFree`. `together`: an env compiling its capsules in one program -
 * its components' results reused all together. `extent`: the components and envs of a compile reused as one unit
 * (`compileInWaves`), in each key.
 */
async function lookupCompiles(cache, context, entries, components, together, codeLoaded = () => undefined, extent = undefined) {
  // (a capsule of the env's, where a tsconfig's package `extends` resolves from)
  const capsuleDir = context.capsuleNetwork && context.capsuleNetwork.seedersCapsules && context.capsuleNetwork.seedersCapsules[0] && context.capsuleNetwork.seedersCapsules[0].path;
  const kinds = entries.map((e) => compilerKind(e.task.compilerInstance, capsuleDir));
  if (!components.length) return undefined;
  const envId = String((context.envRuntime && context.envRuntime.id) || context.id || '');
  if (kinds.some((k) => !k)) {
    await cacheNote(`${envId}: the compile isn't cached: its compiler isn't one bitx reuses the output of (${entries.map((e) => e.task.name).join(', ')})`);
    return undefined;
  }
  const uncacheable = kinds.map((k) => k.uncacheable).find(Boolean) || loadsUnknown() || (codeLoaded() && `an earlier compile loaded code outside the envs' dirs that isn't an installed package's (${codeLoaded()})`);
  if (uncacheable) {
    await cacheNote(`${envId}: the compile isn't cached: ${uncacheable}`);
    return undefined;
  }
  // (the env's code is its dir's and the workspace components' it loads - a workspace env extending another, a
  // transformer it imports from one: one bitx can't find, or that runs code elsewhere, isn't all of it)
  const envDir = envDirOf(context);
  const { outside, dirs: envCodeDirs } = envDir ? workspaceCodeOf(envDir) : { dirs: [] };
  if (!envDir || outside) {
    await cacheNote(`${envId}: the compile isn't cached: ${envDir ? `code outside the env's dir that isn't an installed package's is loaded (${outside})` : "the env's code dir is unknown"}`);
    return undefined;
  }
  const oneProgram = !!together || kinds.some((k) => k.singleProgram);
  const versionIndependent = kinds.every((k) => k.versionFree);
  // (two compile tasks of an env with one name: each its own entries)
  const named = (entry, i) => (entries.filter((e) => e.task.aspectId === entry.task.aspectId && e.task.name === entry.task.name).length > 1 ? `${entry.task.name}#${i}` : entry.task.name);
  const cacheTasks = new Map(entries.map((entry, i) => [entry, { aspectId: entry.task.aspectId, name: named(entry, i) }]));
  // (what a Babel compile reads besides its options: browserslist's config files, the environment variables - BABEL_ENV
  // and NODE_ENV pick `env` sections, browserslist's the targets)
  const environment = babelEnvironment(
    kinds.flatMap((k) => k.babelOptions),
    context.capsuleNetwork && context.capsuleNetwork.capsulesRootDir
  );
  if (environment.uncacheable) {
    await cacheNote(`${envId}: the compile isn't cached: ${environment.uncacheable}`);
    return undefined;
  }
  // (the compilers' dist dirs: what a compile rewrites there - a compile-only dependency's copy holds the workspace's
  // compile in it, in the key as it was before - isn't an input changing under it)
  const outputDirs = [...new Set(entries.map((e) => e.task.compilerInstance && e.task.compilerInstance.distDir).filter((d) => typeof d === 'string' && d))];
  const lookups = new Map();
  for (const [i, entry] of entries.entries()) {
    const last = i === entries.length - 1;
    const found = await cacheLookup(cacheTasks.get(entry), context, components, cache, last, { compiler: kinds[i].describe, environment: environment.inputs, ...(extent ? { unit: extent } : {}) }, { together: oneProgram, versionIndependent, deferRestore: true, envCodeDirs, outputDirs });
    if (!found) return undefined;
    lookups.set(entry, found);
  }
  const hit = (entry, id) => {
    const e = lookups.get(entry)[id];
    return !!(e && e.hit && e.result && Array.isArray(e.result.rows));
  };
  const ids = components.map((c) => bare(c.id));
  let hits = ids.filter((id) => entries.every((entry) => hit(entry, id)));
  if (oneProgram && hits.length !== ids.length) hits = [];
  return { hits, lookups, together: oneProgram, cacheTasks, envDir, envCodeDirs };
}

/** A compile entry's run (`storeCompiles`) that passed for every component, reporting no diagnostic. */
function compilePassed(info) {
  return !!(info && info.called && !info.reported && info.result && info.result.artifacts && (info.result.componentsResults || []).every((r) => !(r.errors && r.errors.length)));
}

/**
 * The results of a wave's compile of `runIds` (`runs`: each entry's - the builder ran its execute, the artifact
 * definitions the compiler gave, the diagnostics it reported, the result recorded), kept under the components'
 * keys (`reuse.lookups`): each entry's rows, its artifact definitions, and with the env's last entry the files the
 * compile wrote into the capsules (bitx reads them from the capsules). Only a compile that passed for every
 * component and every entry, reporting no diagnostic (one it printed without failing a row isn't replayed), is kept.
 * Not when the workspace components' dirs the env loads aren't the ones its lookup keyed on (one loaded since).
 */
async function storeCompiles(reuse, entries, runs, runIds) {
  if (!entries.every((entry) => compilePassed(runs.get(entry)))) return;
  const now = reuse.envDir ? workspaceCodeOf(reuse.envDir) : { dirs: [] };
  if (now.outside || now.dirs.join('\n') !== (reuse.envCodeDirs || []).join('\n')) {
    await cacheNote(`${reuse.envDir}: the compile isn't stored: the env loaded workspace code its lookup didn't key on (${now.outside || now.dirs.filter((d) => !(reuse.envCodeDirs || []).includes(d)).join(', ')})`);
    return;
  }
  for (const [i, entry] of entries.entries()) {
    const { result, defs } = runs.get(entry);
    const lookup = reuse.lookups.get(entry);
    const store = [];
    for (const id of runIds) {
      if (!lookup[id] || lookup[id].hit) continue;
      const rows = (result.componentsResults || []).filter((r) => r.component && bare(r.component.id) === id).map((r) => plain({ ...r, component: undefined, startTime: undefined, endTime: undefined }));
      const value = plain({ rows, artifacts: defs || [] });
      if (value === undefined || rows.some((r) => r === undefined)) continue;
      store.push({ id, key: lookup[id].key, result: value });
    }
    if (store.length) await ask({ type: 'cache', op: 'store', files: i === entries.length - 1, task: reuse.cacheTasks.get(entry), components: store });
  }
}

/**
 * The wave's reused components' results (`take`: their files back in their capsules), each entry's, as the builder
 * records a task's: their cached rows, the artifacts of their cached definitions generated from their capsules, the
 * compiler task's links of the dists into the capsules (`_hardLinkBuildArtifactsOnCapsules`, as its execute does).
 * Where the wave compiled other components, the builder ran the task already - judged it, or skipped it (`called`
 * false: the reused ones are skipped too, as one run of the wave would be); where it didn't, the builder runs it on
 * them now, its execute giving the cached results. A component whose files went back only in part
 * (`partlyRestored`) fails the task, saying so.
 */
async function replayCompiles({ pipe, entries, context, take, partlyRestored, reuse, called, parts, narrowTo, executeTask, executed }) {
  const back = narrowTo([...take, ...partlyRestored.keys()]);
  try {
    for (const entry of entries) {
      const { task, env } = entry;
      const lookup = reuse.lookups.get(entry);
      const now = Date.now();
      const rowsOf = (c) => {
        const id = bare(c.id);
        if (partlyRestored.has(id)) return [{ component: c, errors: [`bitx: the task cache couldn't put this component's compile output back in its capsule (${partlyRestored.get(id)}) - build again with --no-cache`], startTime: now, endTime: now }];
        return lookup[id].result.rows.map((r) => ({ ...r, component: c, startTime: now, endTime: now }));
      };
      const componentsResults = context.components.flatMap(rowsOf);
      const defs = take.length ? lookup[take[0]].result.artifacts || [] : [];
      const hardLink = async (ctx) => {
        if (take.length && typeof task._hardLinkBuildArtifactsOnCapsules === 'function') await task._hardLinkBuildArtifactsOnCapsules(ctx);
      };
      if (called.get(entry) === false) {
        parts.get(entry).push({ task, env, componentsResults: context.components.map((c) => ({ component: c, status: 'pending' })), artifacts: undefined, startTime: now, endTime: now });
      } else if (called.get(entry) === true && !partlyRestored.size) {
        await hardLink(context);
        parts.get(entry).push({ task, env, componentsResults, artifacts: pipe.artifactFactory.generate(context, defs, task), startTime: now, endTime: now });
      } else {
        const ownExecute = Object.prototype.hasOwnProperty.call(task, 'execute');
        const execute = task.execute;
        task.execute = async function (buildContext) {
          await hardLink(buildContext);
          return { componentsResults, artifacts: defs };
        };
        if (executed.has(entry) && pipe.longProcessLogger && typeof pipe.longProcessLogger.currentItem === 'number') pipe.longProcessLogger.currentItem -= 1;
        executed.add(entry);
        try {
          await executeTask.call(pipe, task, env);
        } finally {
          if (ownExecute) task.execute = execute;
          else delete task.execute;
        }
        parts.get(entry).push(pipe.taskResults.pop());
      }
    }
  } finally {
    back();
  }
}

/**
 * A wave's results of one entry (`parts`: a compile's, a replay's) as one: their rows in the env's order
 * (`order`: its components' ids; another component's row after them, in its place), their artifacts (none when any
 * part has none, as a failed task has none), their first start and last end.
 */
function oneResult(parts, order) {
  const at = new Map(order.map((id, i) => [id, i]));
  const position = (r) => (r.component && at.has(bare(r.component.id)) ? at.get(bare(r.component.id)) : order.length);
  const rows = parts.flatMap((p) => p.componentsResults || []).map((r, i) => [r, i]);
  rows.sort((a, b) => position(a[0]) - position(b[0]) || a[1] - b[1]);
  const failed = parts.some((p) => !p.artifacts);
  const maps = parts.map((p) => p.artifacts).filter(Boolean);
  return {
    ...parts[0],
    componentsResults: rows.map(([r]) => r),
    artifacts: failed ? undefined : maps.length === 1 ? maps[0] : new maps[0].constructor(new Map(maps.flatMap((m) => [...m.hashMap]))),
    startTime: Math.min(...parts.map((p) => p.startTime)),
    endTime: Math.max(...parts.map((p) => p.endTime)),
  };
}

/**
 * A step of the host's own setup and how long it took since `since` (ms), for bitx's log (`BITX_TIME`): what the
 * build spends before its first task.
 */
function timed(step, since) {
  process.stderr.write(`BITX_TIME ${step} in ${Date.now() - since} ms\n`);
  return Date.now();
}

async function run(job) {
  let at = Date.now();
  process.chdir(job.workspaceDir);
  // (test reuse is opt-in: `job.testCache`)
  testCacheOn = !!job.testCache;
  // (compile reuse - the build's components', or the dependencies' outside the build: every module loaded from here
  // on recorded, before Bit loads the envs)
  if (job.taskCache && (job.compileCache || job.dependencyCompileCache)) recordLoads();
  if (job.taskCache) {
    try {
      capsulesRootReal = fs.realpathSync(job.capsulesRootDir);
    } catch {}
  }
  const bitDir = fs.realpathSync(job.bitDir);
  // the process is Bit's, as under legacy's CLI: code that runs Bit again by the process's own script (the e2e
  // helper's getBitBin, `${process.argv[0]} ${process.argv[1]}`, behind Bit's own specs' `bit init`) runs Bit, not
  // this host
  process.argv[1] = path.join(bitDir, 'bin', 'bit');
  const fromBit = (p) => require(require.resolve(p, { paths: [bitDir] }));
  // Bit's status line (the loader: "compiling components …", "testing …") draws nothing without a terminal: each
  // text goes to bitx as a status line for its live line instead
  try {
    const { loader } = fromBit('@teambit/legacy.loader');
    const status = (text) => {
      if (typeof text === 'string' && text.trim()) process.stderr.write(`BITX_STATUS ${text.replace(/\s+/g, ' ').trim()}\n`);
      return loader;
    };
    loader.setText = status;
    loader.setTextAndRestart = status;
    // (an import's text comes with start: "importing 1 components to load aspects …", which can wait on bit.cloud)
    loader.start = status;
    // the lines Bit's logger persists (its spinner's, which draws nothing here) - the builder's "Running build pipeline
    // using …" title, each task's "✔ (3/11) [Tester: JestTest] Completed successfully in 7s", a compiler's diagnostics -
    // for bitx's build-output log; bitx shows only the builder's own of them (build_pipeline.rs `builder_line`)
    const persist = (symbol) => (text) => {
      const t = typeof text === 'string' ? text : text && typeof text.text === 'string' ? text.text : '';
      // (the compile of the dependencies outside the build: its lines in the output, as legacy's `[dependency]` tasks,
      // but not the build's own - bitx shows only those)
      if (t.trim()) process.stderr.write(`${ran.compilingDependencies ? '[dependency] ' : 'BITX_LOG '}${symbol}${t.replace(/\r?\n/g, ' ')}\n`);
      return loader;
    };
    loader.succeed = persist('✔ ');
    loader.fail = persist('✖ ');
    loader.warn = persist('⚠ ');
    loader.info = persist('ℹ ');
    loader.stopAndPersist = persist('');
  } catch {}
  // (deps_cache_guard.js is appended: Bit's dependencies cache as this runtime would write it)
  guardDependenciesCache(bitDir);
  const { loadBit } = require(path.join(bitDir, 'dist', 'load-bit.js'));
  at = timed("Bit's runtime required", at);
  const harmony = await loadBit(job.workspaceDir);
  at = timed('Bit and the workspace loaded (loadBit)', at);
  const workspace = harmony.get('teambit.workspace/workspace');
  const builder = harmony.get('teambit.pipelines/builder');
  const isolator = harmony.get('teambit.component/isolator');
  const schema = harmony.get('teambit.semantics/schema');
  const envs = harmony.get('teambit.envs/envs');
  // the builder's own modules, the instances it uses
  const { BuildPipe } = fromBit('@teambit/builder/dist/build-pipe.js');
  const { Network, Capsule, FsContainer, CapsuleList } = fromBit('@teambit/isolator');
  const { Console, State } = fromBit('@teambit/capsule');

  const ids = await workspace.resolveMultipleComponentIds(job.ids);
  const loaded = await workspace.getMany(ids);
  at = timed(`the build's ${loaded.length} components and their envs loaded`, at);
  // dependencies first: the envs (their first-seen order) and each env's capsules follow it - a TypeScript compile
  // without project references (an env whose capsules have a cycle) builds them in this order
  const depResolver = harmony.get('teambit.dependencies/dependency-resolver');
  const deps = buildDependencies(depResolver, loaded);
  const throughPackages = reachedThroughPackages(job.capsules, deps);
  const byId = new Map(loaded.map((c) => [bare(c.id), c]));
  const components = dependenciesFirst([...byId.keys()], (id) => deps.get(id) || []).flat().map((id) => byId.get(id));
  const capsules = components.map((c) => {
    const dir = job.capsules[bare(c.id)];
    if (!dir) throw new Error(`bitx prepared no capsule for ${c.id.toString()}`);
    const container = new FsContainer(dir);
    return new Capsule(container, container.fs, new Console(), new State(), c);
  });
  // the workspace components outside the build that the build reaches as workspace copies (bitx's root has no
  // published package for them): legacy's isolator keeps them capsules of the build's graph, and its compiler task
  // compiles them with their own envs - so they're compiled, only that, before the build (`compileDependencies`)
  const compileOnly = job.compileOnly && Object.keys(job.compileOnly).length ? await withTheirEnvs(workspace, envs, await reachedCompileOnly(workspace, depResolver, loaded, job.compileOnly), job.envs) : [];
  const compileOnlyDeps = buildDependencies(depResolver, compileOnly);
  const compileOnlyById = new Map(compileOnly.map((c) => [bare(c.id), c]));
  const compileOnlyCapsules = dependenciesFirst([...compileOnlyById.keys()], (id) => compileOnlyDeps.get(id) || []).flat().map((id) => {
    const container = new FsContainer(job.compileOnly[id]);
    return new Capsule(container, container.fs, new Console(), new State(), compileOnlyById.get(id));
  });
  for (const c of compileOnlyCapsules) ran.compileOnly.add(bare(c.component.id));
  if (compileOnly.length) at = timed(`the ${compileOnly.length} dependencies outside the build and their envs loaded`, at);
  // the task cache's graph (bitx keys each component on the capsules it reaches): each component's dependencies of
  // the build and the compile-only ones (runtime, dev and peer), and those it reaches through installed packages - a
  // compile-only dependency's change is a change of what its dependents' tasks read, as a build component's is
  // (only with the cache on: off, none of its work runs)
  let taskCache;
  if (job.taskCache) {
    const keyDeps = buildDependencies(depResolver, [...loaded, ...compileOnly]);
    const keyThrough = reachedThroughPackages({ ...(job.compileOnly || {}), ...job.capsules }, keyDeps);
    const keyGraph = {};
    for (const [id, ds] of keyDeps) keyGraph[id] = [...new Set([...ds, ...(keyThrough.get(id) || [])])];
    taskCache = { graph: keyGraph, Network, bitDir };
  }
  warnUnloadedEnvs(envs, [...components, ...compileOnly], job.envs);
  linkMissingDependencies(harmony, components, job, bitDir);
  if (compileOnly.length) linkMissingDependencies(harmony, compileOnly, { ...job, capsules: job.compileOnly }, bitDir);
  at = timed('the capsules and the task cache graph set up', at);
  // the isolator's capsules are bitx's: the network of the components asked for, from what bitx prepared (its graph
  // with the compile-only ones). An isolation of none of them is Bit's own (an env or aspect loaded from the scope's
  // aspect capsules while the pipeline runs, like an env that isn't in the workspace): the isolator's
  const isolate = isolator.isolateComponents.bind(isolator);
  isolator.isolateComponents = async (seeders, ...rest) => {
    const graph = CapsuleList.fromArray([...capsules, ...compileOnlyCapsules]);
    const found = seeders.filter((s) => graph.getCapsuleIgnoreVersion(s));
    if (!found.length) return isolate(seeders, ...rest);
    return new Network(graph, found.map((s) => graph.getCapsuleIgnoreVersion(s).component.id), job.capsulesRootDir);
  };

  // the builder creates an env for every component of the graph: the compile-only ones' while they compile, the
  // build's otherwise - a compile-only component is never one of the build's (no task of the build runs on it)
  if (compileOnly.length) {
    const createEnvironment = envs.createEnvironment.bind(envs);
    envs.createEnvironment = (list, ...rest) => createEnvironment((list || []).filter((c) => ran.compileOnly.has(bare(c.id)) === ran.compilingDependencies), ...rest);
  }

  // per task of the queue: native (bitx runs it) or the task's own code
  const planned = ran.planned;
  const origExecute = BuildPipe.prototype.execute;
  BuildPipe.prototype.execute = async function () {
    ran.pipes.push(this);
    // (what the builder spent before its pipeline's first task: the envs' build pipes, their contexts, pre-build)
    at = timed(`${ran.compilingDependencies ? "the dependencies' compile" : 'the build'} pipeline of ${this.tasksQueue.length} tasks planned`, at);
    const envOf = (env) => this.envsBuildContext[env.id];
    const answer = await ask({
      type: 'plan',
      tasks: this.tasksQueue.map(({ task, env }) => ({
        aspectId: task.aspectId,
        name: task.name,
        description: task.description || '',
        location: task.location || 'middle',
        env: env.id,
        pipeName: envOf(env) && envOf(env).pipeName,
        components: envOf(env) ? envOf(env).capsuleNetwork.seedersCapsules.map((c) => ({ id: bare(c.component.id), dir: c.path })) : [],
      })),
    });
    this.tasksQueue.forEach(({ task, env }, i) => {
      const native = answer.native && answer.native[i];
      planned.set(task, !!native);
      if (!native) return copyNonSupportedFiles(task);
      // bitx's implementation replaces the task's own (its pre-build/post-build preparation included)
      task.preBuild = undefined;
      task.postBuild = undefined;
      task.execute = (context) => nativeExecute(task, env, context);
    });
    return origExecute.call(this);
  };
  const origExecuteTask = BuildPipe.prototype.executeTask;
  const compiled = new WeakMap();
  // a compile entry → the dependencies' failed compile tasks recorded after its result (`failDependencies`)
  const extraResults = new Map();
  BuildPipe.prototype.executeTask = async function (task, env) {
    // (the compile-only dependencies: their compile, nothing else - an older builder without the tasks filter)
    if (ran.compilingDependencies && task.aspectId !== COMPILER) return undefined;
    try {
      if (task.aspectId === COMPILER) {
        watchDiagnostics(task.compilerInstance);
        return await executeCompileTask(this, task, env);
      }
      if (taskCache) withTaskCache(task, taskCache);
      if (task.aspectId === TESTER) return await withoutScriptTested(this, task, env, () => judged(this, task, env, () => origExecuteTask.call(this, task, env)));
      return await judged(this, task, env, () => origExecuteTask.call(this, task, env));
    } catch (e) {
      if (!ran.threw) ran.threw = { aspectId: task.aspectId, name: task.name, env: env.id };
      throw e;
    }
  };

  // the components whose package's own test script runs instead (`job.scriptTested`, bare ids - bitx's rule, as
  // `bitx test` runs them): the tester task tests the env's other components, on a network without them
  const scriptTested = new Set(job.scriptTested || []);
  async function withoutScriptTested(pipe, task, env, run) {
    const context = pipe.envsBuildContext[env.id];
    const network = context && context.capsuleNetwork;
    if (!scriptTested.size || !network || !network.seedersCapsules.some((c) => scriptTested.has(bare(c.component.id)))) return run();
    const keep = (id) => !scriptTested.has(bare(id));
    // (every component of the env tested by its own script: the tester doesn't run for it - not a run on no original
    // seeders, which the builder logs as a dependency's task completed - but is reported not run, with why)
    if (!network.getOriginalSeeders().some(keep)) {
      // (a skip of the builder's own comes first - a task it depends on failed, or the first failure stops the rest:
      // its executeTask skips it and says why; and a failed compile it depends on still skips what comes after it)
      pipe.updateFailedDependencyTask(task);
      if (pipe.failedDependencyTask || (pipe.options && pipe.options.exitOnFirstFailedTask && pipe.failedTasks.length)) return run();
      const why = SCRIPT_TESTED;
      const taskId = `${task.aspectId}:${task.name}`;
      if (pipe.longProcessLogger) pipe.longProcessLogger.logProgress(`[Tester: ${task.name}] ${task.description || ''}`.trim(), false);
      if (pipe.logger) pipe.logger.consoleWarning(`env: ${env.id}, task "${taskId}" has skipped: ${why}`);
      const now = Date.now();
      const componentsResults = network.seedersCapsules.map((c) => ({ component: c.component, status: 'pending' }));
      pipe.taskResults.push({ task, env, componentsResults, artifacts: undefined, startTime: now, endTime: now, notRun: why });
      return undefined;
    }
    const filtered = new Network(network.graphCapsules, network.seedersCapsules.filter((c) => keep(c.component.id)).map((c) => c.component.id), network.capsulesRootDir);
    filtered._originalSeeders = network.getOriginalSeeders().filter(keep);
    const components = context.components;
    context.capsuleNetwork = filtered;
    context.components = components && components.filter((c) => keep(c.id));
    try {
      return await run();
    } finally {
      context.capsuleNetwork = network;
      context.components = components;
    }
  }

  // a compile task: the first of its run of compile tasks runs them all in waves (`compileInWaves`); each records its
  // merged results when the builder reaches it
  async function executeCompileTask(pipe, task, env) {
    const queue = pipe.tasksQueue;
    const at = queue.findIndex((e) => e.task === task && e.env.id === env.id);
    if (!compiled.has(pipe)) compiled.set(pipe, new Map());
    const done = compiled.get(pipe);
    if (at < 0) return judged(pipe, task, env, () => origExecuteTask.call(pipe, task, env));
    if (!done.has(queue[at])) {
      let end = at;
      while (end < queue.length && queue[end].task.aspectId === COMPILER) end++;
      const execute = async function (t, e) {
        try {
          // (each wave's judgment is the builder's: one failed wave fails the task for its env)
          return await judged(this, t, e, () => origExecuteTask.call(this, t, e));
        } catch (err) {
          if (!ran.threw) ran.threw = { aspectId: t.aspectId, name: t.name, env: e.id };
          throw err;
        }
      };
      debugDiagnostics('compile run', { first: `${env.id}:${task.name}`, queue: queue.slice(at, end).map((e) => `${e.env.id}:${e.task.name}`) });
      // (a failed component's source `types` back for what compiles after it: a capsule of the build's, or of a
      // compile-only dependency - each of those hidden on its own)
      const showSource = (dir) => {
        if (restoreTypes.showSource) restoreTypes.showSource(dir);
        for (const c of compileOnlyCapsules) {
          if (c.path !== dir) continue;
          const id = bare(c.component.id);
          const restore = restoreCompileOnlyTypes.get(id);
          restoreCompileOnlyTypes.delete(id);
          if (restore) restore();
        }
      };
      // (the task cache: the build's compile not after a compile-only dependency's failed, whose rows the build's
      // compile tasks take on; compile reuse of the build's components is opt-in: `job.compileCache`. The
      // compile-only dependencies' own compile - unmodified workspace components each build compiled again for their
      // declarations - is reused unless it's turned off: `job.dependencyCompileCache`)
      const compileCache = taskCache && job.compileCache && !ran.compilingDependencies && !ran.dependencyErrors.size && !ran.dependencyFailures.length ? taskCache : undefined;
      const dependencyCache = taskCache && job.dependencyCompileCache ? { ...taskCache, dependencies: true } : undefined;
      const merged = ran.compilingDependencies
        ? await compileInWaves(pipe, queue.slice(at, end), compileOnlyDeps, execute, Network, new Map(), showSource, dependencyCache)
        : await compileInWaves(pipe, queue.slice(at, end), deps, execute, Network, throughPackages, showSource, compileCache);
      for (const [entry, result] of merged) done.set(entry, result);
      // (the compile-only dependencies' failed compiles: the build's, from its first compile on)
      if (!ran.compilingDependencies) extraResults.set(queue[at], failDependencies(pipe, queue.slice(at, end), done));
    }
    const result = done.get(queue[at]);
    if (result) pipe.taskResults.push(result);
    for (const r of extraResults.get(queue[at]) || []) pipe.taskResults.push(r);
  }

  function noExtractor(component) {
    const env = envs.getEnv(component).env;
    return typeof env.getSchemaExtractor === 'undefined' ? env.name || 'the env' : undefined;
  }

  async function nativeExecute(task, env, context) {
    const seeders = context.capsuleNetwork.seedersCapsules;
    const r = await ask({
      type: 'native',
      task: { aspectId: task.aspectId, name: task.name },
      env: env.id,
      pipeName: context.pipeName,
      components: seeders.map((c) => ({
        id: bare(c.component.id),
        version: c.component.id.version,
        dir: c.path,
        mainFile: c.component.state._consumer.mainFile,
        schemaDisabled: task.aspectId === 'teambit.semantics/schema' && schema.isSchemaTaskDisabled(c.component),
        // legacy's schema extraction needs the env's extractor (SchemaMain.getSchema: a warning without one)
        noSchemaExtractor: task.aspectId === 'teambit.semantics/schema' ? noExtractor(c.component) : undefined,
      })),
    });
    if (r.error) throw new Error(r.error);
    const byId = new Map(seeders.map((c) => [bare(c.component.id), c.component]));
    return {
      componentsResults: (r.componentsResults || []).map((c) => ({
        component: byId.get(c.id),
        errors: c.errors && c.errors.length ? c.errors : undefined,
        warnings: c.warnings && c.warnings.length ? c.warnings : undefined,
        metadata: c.metadata || undefined,
        startTime: c.startTime,
        endTime: c.endTime,
      })).filter((c) => c.component),
      artifacts: r.artifacts || [],
    };
  }

  /**
   * The compile-only dependencies compiled, each with its own env's compiler, dependencies first (`compileInWaves`):
   * Bit's builder on them with only the compile tasks (an env used by none of the build's components loaded for its
   * compiler alone). Legacy's compiler task compiles its dependency capsules in the build, among its own; here it's a
   * run of its own before the build, whose failures the build's compile then reports (`failDependencies`). A failed
   * one's dependents compile against its source (its `types` put back), as against legacy's capsule of it. A compile
   * that throws ends the build, as in legacy. The runtime's record of the run (`ran`) is the build's again after it.
   */
  async function compileDependencies(restoreTypesOf) {
    const saved = { pipes: ran.pipes.length, failed: new Map([...ran.failed].map(([t, envIds]) => [t, new Set(envIds)])) };
    const n = compileOnly.length;
    process.stderr.write(`BITX_STATUS compiling ${n} ${n === 1 ? 'dependency' : 'dependencies'} outside the build for ${n === 1 ? 'its' : 'their'} declarations\n`);
    ran.compilingDependencies = true;
    let results;
    try {
      results = await builder.build(compileOnly, { seedersOnly: true }, { tasks: [COMPILER], skipTests: true }, { ignoreIssues: '*' });
    } finally {
      ran.compilingDependencies = false;
      ran.pipes.length = saved.pipes;
      ran.failed = saved.failed;
    }
    for (const t of (results && results.tasksResults) || []) {
      const rows = (t.componentsResults || []).filter((r) => r.component && r.errors && r.errors.length);
      if (!rows.length) continue;
      for (const r of rows) {
        ran.dependencyEnvs.set(bare(r.component.id), t.env.id);
        for (const e of r.errors) recordCompileOnlyError(ran, bare(r.component.id), e);
      }
      ran.dependencyFailures.push({ task: t.task, env: t.env, rows: rows.map((r) => ({ ...r, errors: r.errors.map(errorText) })), startTime: t.startTime, endTime: t.endTime });
    }
    for (const id of ran.dependencyErrors.keys()) {
      const restore = restoreTypesOf.get(id);
      restoreTypesOf.delete(id);
      if (restore) restore();
    }
  }

  /**
   * The compile-only dependencies' failed compiles, failed in the build's run of compile tasks (`run`: its queue
   * entries; `done`: their merged results), as legacy's compiler task fails on a dependency capsule's error: on the
   * build's compile task of the dependency's env, when the build has one (its row added), else as that env's own
   * compile task (legacy's `[dependency]` env). Either way the builder has the task failed: the tasks depending on the
   * compiler are skipped, and the build fails.
   */
  function failDependencies(pipe, run, done) {
    const failures = ran.dependencyFailures.splice(0);
    const extra = [];
    for (const f of failures) {
      const entry = run.find((e) => e.env.id === f.env.id && e.task.aspectId === f.task.aspectId && e.task.name === f.task.name);
      const task = entry ? entry.task : f.task;
      const id = `${task.aspectId}:${task.name}`;
      // (legacy's `[dependency]` mark: an env with no component of the build)
      process.stderr.write(`BITX_LOG ✖ ${entry ? '' : '[dependency] '}env: ${f.env.id}, task "${id}" has failed\n`);
      if (entry && done.has(entry)) {
        const r = done.get(entry);
        done.set(entry, { ...r, componentsResults: [...(r.componentsResults || []), ...f.rows], artifacts: undefined });
      } else {
        extra.push({ task: f.task, env: f.env, componentsResults: f.rows, artifacts: undefined, startTime: f.startTime, endTime: f.endTime });
      }
      if (!(pipe.failedTasks || []).includes(task)) (pipe.failedTasks = pipe.failedTasks || []).push(task);
      if (!ran.failed.has(task)) ran.failed.set(task, new Set());
      ran.failed.get(task).add(f.env.id);
    }
    return extra;
  }

  // legacy's tagListener: the build pipeline, then (when it passed, `--loose` leaving tests and lint out) the
  // snap or tag pipeline with the build's results
  const builderOptions = { skipTests: !!job.skipTests, skipTasks: job.skipTasks || [], tasks: job.tasks && job.tasks.length ? job.tasks : undefined, loose: !!job.loose };
  const allTasksResults = [];
  // (not in a workspace authoring Bit's core aspects - Bit's own repository: Bit records no dependency on a core aspect,
  // so nothing orders a component after the core aspects it imports, and their imports of each other cycle back
  // through other capsules' sources to the component's own package - its declarations an input of its own compile,
  // "TS5055: Cannot write file … because it would overwrite input file". Its envs are made for legacy's capsules,
  // every one of which resolves to its source - core-react-env's doc says as much)
  const aspectLoader = harmony.get('teambit.harmony/aspect-loader');
  const authorsCoreAspects = components.some((c) => aspectLoader.isCoreAspect(bare(c.id)));
  const restoreTypes = authorsCoreAspects ? () => {} : hideSourceTypes(capsules, envs);
  // (each compile-only dependency's on its own: one whose compile failed is put back right after it, its dependents
  // compiling against its source, as legacy's capsule of it has `types` at its source)
  const restoreCompileOnlyTypes = new Map(authorsCoreAspects ? [] : compileOnlyCapsules.map((c) => [bare(c.component.id), hideSourceTypes([c], envs)]));
  let buildResults;
  try {
    at = timed('the source types hidden', at);
    if (compileOnly.length) {
      await compileDependencies(restoreCompileOnlyTypes);
      at = timed(`the ${compileOnly.length} dependencies outside the build compiled (their pipeline's tasks)`, at);
    }
    buildResults = await builder.build(components, { seedersOnly: true }, builderOptions, { ignoreIssues: '*', deployPipeline: job.deploy || undefined });
    at = timed("the build pipeline's tasks ran", at);
    // (a build running no compile task - `--tasks` leaving it out - still fails on a dependency's failed compile)
    for (const f of ran.dependencyFailures.splice(0)) {
      buildResults.tasksResults.push({ task: f.task, env: f.env, componentsResults: f.rows, artifacts: undefined, startTime: f.startTime, endTime: f.endTime });
      if (!ran.failed.has(f.task)) ran.failed.set(f.task, new Set());
      ran.failed.get(f.task).add(f.env.id);
    }
  } finally {
    restoreTypes();
    for (const restore of restoreCompileOnlyTypes.values()) restore();
  }
  allTasksResults.push(...buildResults.tasksResults);
  let deployed = false;
  if (job.deploy && !buildResults.hasErrors(!!job.loose)) {
    const opts = { ...builderOptions, seedersOnly: true, previousTasksResults: buildResults.tasksResults };
    const deployResults = job.deploy === 'snap' ? await builder.runSnapTasks(components, opts) : await builder.runTagTasks(components, opts);
    allTasksResults.push(...deployResults.tasksResults);
    deployed = true;
  }

  const builderData = builder.pipelineResultsToBuilderData(components, allTasksResults);
  const out = {};
  for (const c of components) {
    const data = builderData.getValueByComponentId(c.id) || {};
    const artifacts = [];
    for (const t of allTasksResults) {
      const list = t.artifacts && t.artifacts.getValueByComponentId(c.id);
      for (const a of list || []) {
        artifacts.push({
          name: a.name,
          description: a.description,
          generatedBy: a.generatedBy,
          storage: a.storage,
          task: { id: a.task.aspectId, name: a.task.name },
          rootDir: a.rootDir,
          files: a.files.paths.map((p) => p.replace(/\\/g, '/')),
        });
      }
    }
    out[bare(c.id)] = {
      pipeline: (data.pipeline || []).map((p) => ({ ...p, errors: (p.errors || []).map(errorText), warnings: p.warnings || [] })),
      aspectsData: data.aspectsData || [],
      bitVersion: data.bitVersion,
      artifacts,
    };
  }
  return { type: 'result', tasks: allTasksResults.map(taskRow), components: out, deployed };
}

// the task cache (bitx's crate::task_cache): the preview bundles, the env's linter and its tester keep their results
// between builds. bitx keys each component on its capsule, the capsules it reaches, its config, the env, the install
// and Bit's runtime; the task's own code runs on what changed (the linter and the tester: those components, the
// linter's totals recomputed over all of them; the preview: the env's components, whose bundles depend on each
// other), the rest gets the result the task gave for the same inputs - and for the preview the files it wrote into
// the capsules, which bitx puts back.
const cachedTasks = new WeakSet();

function withTaskCache(task, cache) {
  if (!task || cachedTasks.has(task) || typeof task.execute !== 'function') return;
  cachedTasks.add(task);
  if (task.aspectId === 'teambit.preview/preview' && task.name === 'GeneratePreview') cachePreview(task, cache);
  else if (task.aspectId === 'teambit.defender/linter') cacheLinter(task, cache);
  else if (task.aspectId === TESTER && testCacheOn) cacheTester(task, cache);
}

/**
 * a component's aspects and their config, as a key part (by id: the order aspects load in varies). The builder's
 * entry without config isn't: a tag adds it (the build's data, recorded in the Version), nothing a task reads.
 */
function aspectsConfig(component) {
  const recordedOnly = (e) => e.id.toStringWithoutVersion() === 'teambit.pipelines/builder' && !(e.config && Object.keys(e.config).length);
  try {
    return component.state.aspects.entries
      .filter((e) => !recordedOnly(e))
      .map((e) => [e.id.toString(), e.config || null])
      .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  } catch {
    return null;
  }
}

/** a value as JSON keeps it (undefined: it can't be kept) */
function plain(value) {
  try {
    return JSON.parse(JSON.stringify(value));
  } catch {
    return undefined;
  }
}

/**
 * each component's cache entry ({key, hit, result}, by bare id); undefined: no cache. `mode`: `together` (reused
 * only all together), `versionIndependent` (the task's output doesn't depend on the versions in package.json: a
 * version bump still hits), `pathIndependent` (nor on the capsule's absolute dir: bitx puts this build's capsules
 * root in the result's paths), `deferRestore` (a hit's files aren't written yet: a `restore` op writes them),
 * `envCodeDirs` (the workspace components' dirs the env's code loads: hashed into the key beside its own dir),
 * `outputDirs` (the dirs of a capsule the task writes its output to: what it rewrites there, in the key as it was
 * before, doesn't keep its result from being stored)
 */
async function cacheLookup(task, context, components, cache, files, extra, mode = {}) {
  const graph = cache.graph;
  let envDir;
  try {
    envDir = fs.realpathSync(context.envRuntime.envAspectDefinition.aspectPath);
  } catch {}
  const r = await ask({
    type: 'cache',
    op: 'lookup',
    task: { aspectId: task.aspectId, name: task.name },
    env: String((context.envRuntime && context.envRuntime.id) || context.id || ''),
    envDir,
    envCodeDirs: mode.envCodeDirs || [],
    outputDirs: mode.outputDirs || [],
    files,
    together: !!mode.together,
    versionIndependent: !!mode.versionIndependent,
    pathIndependent: !!mode.pathIndependent,
    deferRestore: !!mode.deferRestore,
    // (the Node running the task: its version, not only its binary's path)
    extra: { ...(extra || {}), node: process.version },
    graph,
    components: components.map((c) => ({ id: bare(c.id), config: aspectsConfig(c) })),
  });
  if (!r || r.off || r.error) return undefined;
  return r.entries || {};
}

function reportReuse(task, context, reused, total) {
  // (the compile of the dependencies outside the build: marked as its other lines are)
  if (reused) process.stderr.write(`${ran.compilingDependencies ? '[dependency] ' : ''}bitx: ${task.name} reused its cached results for ${reused} of ${total} component${total === 1 ? '' : 's'} (${context.id})\n`);
}

/**
 * GeneratePreview's component strategy (a bundle per component). A component's bundle depends on the others the
 * bundler compiles it with (the exports it mangles, its chunks): the env's bundles are reused only all together,
 * when no component's inputs changed - else the task runs on every component, as it would uncached.
 */
function cachePreview(task, cache) {
  const execute = task.execute;
  task.execute = async function (context) {
    let strategy;
    try {
      strategy = this.preview.getBundlingStrategy(context.env);
    } catch {}
    const components = [...context.capsuleNetwork.originalSeedersCapsules].map((c) => c.component);
    if (!strategy || strategy.name !== 'component' || !components.length || !context.env.getBundler) return execute.call(this, context);
    // (a bundle embeds its component's id with the version, and its capsule's paths)
    const entries = await cacheLookup(this, context, components, cache, true, null, { together: true });
    if (!entries) return execute.call(this, context);
    if (components.every((c) => entries[bare(c.id)] && entries[bare(c.id)].hit)) {
      const now = Date.now();
      reportReuse(this, context, components.length, components.length);
      return { componentsResults: components.map((c) => ({ ...entries[bare(c.id)].result, component: c, startTime: now, endTime: now })), artifacts: strategy.getArtifactDef() };
    }
    const fresh = await execute.call(this, context);
    const rows = (fresh && fresh.componentsResults) || [];
    // (a target's errors are every one of its components' errors: nothing of a failed bundle is kept)
    if (rows.length && rows.every((r) => !r.errors || !r.errors.length)) {
      const store = rows
        .filter((r) => r.component && entries[bare(r.component.id)])
        .map((r) => ({ id: bare(r.component.id), key: entries[bare(r.component.id)].key, result: plain({ ...r, component: undefined, startTime: undefined, endTime: undefined }) }))
        .filter((r) => r.result !== undefined);
      if (store.length) await ask({ type: 'cache', op: 'store', files: true, task: { aspectId: this.aspectId, name: this.name }, components: store });
    }
    return fresh;
  };
}

/** a linter's run totals over its components' results (`keys`: the totals it reports) */
function lintTotals(rows, keys) {
  const out = {};
  for (const k of keys) {
    const m = /^totalComponentsWith(.+)$/.exec(k);
    out[k] = m ? rows.filter((r) => r[`total${m[1]}`]).length : rows.reduce((sum, r) => sum + (r[k] || 0), 0);
  }
  return out;
}

function lintClean(rows, errors) {
  return rows.every((r) => r.isClean !== false && !r.totalErrorCount && !r.totalFatalErrorCount && !r.totalWarningCount) && !(errors && errors.length);
}

/**
 * the linter a teambit.defender/linter task lints with (its own, or the env's) linting only the components missed;
 * the run's totals - the task fails every component on them - recomputed over every component's result. A linter
 * whose totals aren't its components' sums (checked on each run) isn't cached.
 */
function cacheLinter(task, cache) {
  const execute = task.execute;
  task.execute = async function (context) {
    const env = context.env;
    const own = this.linter;
    const orig = env && env.getLinter;
    const hadOwn = !!env && Object.prototype.hasOwnProperty.call(env, 'getLinter');
    try {
      if (own) this.linter = cachedLinter(own, this, context, cache);
      else if (typeof orig === 'function') env.getLinter = (...args) => cachedLinter(orig.apply(env, args), task, context, cache);
    } catch {}
    try {
      return await execute.call(this, context);
    } finally {
      try {
        if (own) this.linter = own;
        else if (typeof orig === 'function') {
          if (hadOwn) env.getLinter = orig;
          else delete env.getLinter;
        }
      } catch {}
    }
  };
}

function cachedLinter(linter, task, buildContext, cache) {
  if (!linter || typeof linter.lint !== 'function') return linter;
  const wrapped = Object.create(linter);
  wrapped.lint = async (lc, bc) => {
    const map = lc && lc.componentsDirMap;
    const all = map && map.hashMap && map.components;
    if (!all || !all.length || lc.fix) return linter.lint(lc, bc);
    let identity = null;
    try {
      identity = typeof linter.displayConfig === 'function' ? linter.displayConfig() : null;
      // (as an object: bitx sorts its keys)
      if (typeof identity === 'string') identity = JSON.parse(identity);
    } catch {}
    // (a lint result doesn't depend on a version: package.json is a config input of the linter, its version isn't
    // config; the paths it reports are in the capsules root, which bitx swaps for this build's)
    // (the files its config names: their content - one bitx can't follow isn't cached)
    const named = await toolConfigInputs(linter, envDirOf(buildContext));
    if (named.uncacheable) {
      await cacheNote(`${String(buildContext.id || '')}: ${task.name} isn't cached: ${named.uncacheable}`);
      return linter.lint(lc, bc);
    }
    const entries = await cacheLookup(task, buildContext, all, cache, false, { linter: linter.id || linter.name || null, config: identity, files: named.files }, { versionIndependent: true, pathIndependent: true });
    if (!entries) return linter.lint(lc, bc);
    const hit = (c) => !!(entries[bare(c.id)] && entries[bare(c.id)].hit);
    const misses = all.filter((c) => !hit(c));
    let fresh;
    let keys = [];
    if (misses.length) {
      const keep = new Set(misses.map((c) => c.id.toString()));
      const subMap = new map.constructor(new Map([...map.hashMap].filter(([, [c]]) => keep.has(c.id.toString()))));
      const sub = Object.assign(Object.create(Object.getPrototypeOf(lc)), lc, { componentsDirMap: subMap });
      if (Array.isArray(lc.components)) sub.components = lc.components.filter((c) => keep.has(c.id.toString()));
      fresh = await linter.lint(sub, bc === lc ? sub : bc);
      const rows = (fresh && fresh.results) || [];
      keys = Object.keys(fresh || {}).filter((k) => k.startsWith('total'));
      const totals = lintTotals(rows, keys);
      const sums = keys.every((k) => totals[k] === fresh[k]) && (!('isClean' in fresh) || fresh.isClean === lintClean(rows, fresh.errors));
      // a linter whose totals aren't per component: the whole run, uncached
      if (!sums) return misses.length === all.length ? fresh : linter.lint(lc, bc);
      if (!(fresh.errors && fresh.errors.length)) {
        const store = rows
          .filter((r) => r.component && entries[bare(r.component.id)])
          .map((r) => ({ id: bare(r.component.id), key: entries[bare(r.component.id)].key, result: plain({ row: { ...r, component: undefined }, keys }) }))
          .filter((r) => r.result !== undefined);
        if (store.length) await ask({ type: 'cache', op: 'store', files: false, task: { aspectId: task.aspectId, name: task.name }, components: store });
      }
    } else {
      keys = (entries[bare(all[0].id)].result || {}).keys || [];
    }
    const byId = new Map(((fresh && fresh.results) || []).filter((r) => r.component).map((r) => [r.component.id.toString(), r]));
    const results = all.map((c) => (hit(c) ? { ...entries[bare(c.id)].result.row, component: c } : byId.get(c.id.toString()))).filter(Boolean);
    const errors = (fresh && fresh.errors) || [];
    reportReuse(task, buildContext, all.length - misses.length, all.length);
    const merged = { ...(fresh || {}), ...lintTotals(results, keys), results, errors };
    if (!fresh || 'isClean' in fresh) merged.isClean = lintClean(results, errors);
    return merged;
  };
  return wrapped;
}

/**
 * the tester a teambit.defender/tester task tests with testing only the components missed: the task's own (the
 * defender.tester-task's `this.tester`, which an env's `TesterTask.from` gives it) or the env's (`env.getTester()`);
 * the task then writes each component's junit report and row from what `test` gives it
 */
function cacheTester(task, cache) {
  const execute = task.execute;
  task.execute = async function (context) {
    const env = context.env;
    const own = this.tester;
    const orig = env && env.getTester;
    const hadOwn = !!env && Object.prototype.hasOwnProperty.call(env, 'getTester');
    try {
      if (own) this.tester = cachedTester(own, this, context, cache);
      else if (typeof orig === 'function') env.getTester = (...args) => cachedTester(orig.apply(env, args), this, context, cache);
    } catch {}
    try {
      return await execute.call(this, context);
    } finally {
      try {
        if (own) this.tester = own;
        else if (typeof orig === 'function') {
          if (hadOwn) env.getTester = orig;
          else delete env.getTester;
        }
      } catch {}
    }
  };
}

/** legacy's tests-results classes (TestsResult, TestsFiles, TestResult), from the tester's copy ({}: not found) */
function testsResultsClasses(bitDir) {
  for (const from of ['@teambit/defender.jest-tester', '@teambit/tester', null]) {
    try {
      const base = from ? path.dirname(require.resolve(`${from}/package.json`, { paths: [bitDir] })) : bitDir;
      return require(require.resolve('@teambit/tests-results', { paths: [base] }));
    } catch {}
  }
  return {};
}

/** a component's cached tests result, as the tester's own: its classes, its component id this build's */
function rehydrateTests(entry, componentId, classes) {
  const { TestsResult, TestsFiles, TestResult } = classes;
  const r = entry.results || {};
  const testFiles = (r.testFiles || []).map((f) => {
    const tests = (f.tests || []).map((t) => (TestResult ? Object.assign(new TestResult(t.ancestor, t.name, t.status, t.duration, t.error, t.failureErrOrStr), t) : t));
    return TestsFiles ? Object.assign(new TestsFiles(f.file, tests, f.pass, f.failed, f.pending, f.duration, f.slow), f, { tests }) : { ...f, tests };
  });
  const results = TestsResult ? Object.assign(new TestsResult(testFiles, r.success, r.start), r, { testFiles }) : { ...r, testFiles };
  return { ...entry, componentId, results };
}

/** a component's tests all passed (only such a result is kept) */
function testsPassed(row) {
  if (!row || (row.errors && row.errors.length) || !row.results) return false;
  return (row.results.testFiles || []).every((f) => !f.error && !f.failed && (f.tests || []).every((t) => t.status !== 'failed' && !t.error));
}

/**
 * the env's tester testing only the components whose tests' inputs changed; the others get the result it gave them
 * before. A component without spec files isn't tested and has no result (as the tester gives none for it). The run's
 * `success` (Jest's is the whole run's, on every component's result) is recomputed over all of them. Not cached: a
 * failed test, a tester reporting coverage (which another component's tests add to), watch, debug and snapshot
 * updates.
 */
function cachedTester(tester, task, buildContext, cache) {
  if (!tester || typeof tester.test !== 'function') return tester;
  const wrapped = Object.create(tester);
  wrapped.test = async (tc) => {
    const patterns = tc && tc.patterns;
    if (!patterns || !patterns.hashMap || typeof patterns.toArray !== 'function' || tc.watch || tc.debug || tc.updateSnapshot) return tester.test(tc);
    const specs = (c) => {
      const entry = patterns.get(c);
      return (entry && entry[1] && entry[1].paths && entry[1].paths.length) || 0;
    };
    const order = Array.isArray(tc.components) ? tc.components : patterns.toArray().map(([c]) => c);
    const tested = order.filter(specs);
    if (!tested.length) return tester.test(tc);
    let identity = null;
    try {
      identity = typeof tester.displayConfig === 'function' ? tester.displayConfig() : null;
      if (typeof identity === 'string') identity = JSON.parse(identity);
    } catch {}
    // (the files its config names: their content - one bitx can't follow isn't cached)
    const named = await toolConfigInputs(tester, envDirOf(buildContext));
    if (named.uncacheable) {
      await cacheNote(`${String(buildContext.id || '')}: ${task.name} isn't cached: ${named.uncacheable}`);
      return tester.test(tc);
    }
    const entries = await cacheLookup(task, buildContext, tested, cache, true, { tester: tester.id || tester.displayName || null, config: identity, files: named.files }, { versionIndependent: true, pathIndependent: true });
    if (!entries) return tester.test(tc);
    const hit = (c) => !!(entries[bare(c.id)] && entries[bare(c.id)].hit);
    const misses = tested.filter((c) => !hit(c));
    let fresh;
    let rows = [];
    if (misses.length) {
      // (the components without spec files go with the misses, as in a run of them all: the tester gives them nothing)
      const keep = new Set(order.filter((c) => !hit(c)).map((c) => c.id.toString()));
      const only = (map) => (map && map.hashMap ? new map.constructor(new Map([...map.hashMap].filter(([, [c]]) => keep.has(c.id.toString())))) : map);
      // (the spec files as the compiled dist and as the sources - the defender.tester-task gives both)
      const sub = Object.assign(Object.create(Object.getPrototypeOf(tc)), tc, { patterns: only(tc.patterns), specFiles: only(tc.specFiles), sourcePatterns: only(tc.sourcePatterns), sourceSpecFiles: only(tc.sourceSpecFiles) });
      if (Array.isArray(tc.components)) sub.components = tc.components.filter((c) => keep.has(c.id.toString()));
      const network = tc.capsuleNetwork;
      if (network && cache.Network) {
        const filtered = new cache.Network(network.graphCapsules, network.seedersCapsules.filter((c) => keep.has(c.component.id.toString())).map((c) => c.component.id), network.capsulesRootDir);
        filtered._originalSeeders = (network.getOriginalSeeders ? network.getOriginalSeeders() : network._originalSeeders || []).filter((id) => keep.has(id.toString()));
        sub.capsuleNetwork = filtered;
      }
      fresh = await tester.test(sub);
      rows = (fresh && fresh.components) || [];
      const coverage = rows.some((r) => r.results && r.results.coverage && r.results.coverage.files && r.results.coverage.files.length);
      const untested = rows.some((r) => !order.some((c) => c.id.toString() === String(r.componentId) && specs(c)));
      // another component's tests count in a component's coverage, and a tester giving a component without spec files
      // a result can't be served from the cache: the whole run, uncached
      if (coverage || untested) return misses.length === tested.length ? fresh : tester.test(tc);
      const store = rows
        .filter((r) => testsPassed(r) && entries[bare(r.componentId)])
        .map((r) => ({ id: bare(r.componentId), key: entries[bare(r.componentId)].key, result: plain({ entry: { ...r, componentId: undefined } }) }))
        .filter((r) => r.result !== undefined);
      // (a passed component's own `success`: a run's that another component failed says false)
      for (const r of store) if (r.result.entry.results) r.result.entry.results.success = true;
      if (store.length) await ask({ type: 'cache', op: 'store', files: true, task: { aspectId: task.aspectId, name: task.name }, components: store });
    }
    if (!cache.testsResults) cache.testsResults = testsResultsClasses(cache.bitDir);
    const byId = new Map(rows.map((r) => [String(r.componentId), r]));
    const components = order.map((c) => (hit(c) ? rehydrateTests(entries[bare(c.id)].result.entry, c.id, cache.testsResults) : byId.get(c.id.toString()))).filter(Boolean);
    // (Jest's `success` is the run's: on every component's result alike - a tester's own per component is kept)
    const successes = new Set(rows.map((r) => r.results && r.results.success));
    if (rows.length && successes.size === 1) {
      const success = rows[0].results && rows[0].results.success;
      for (const r of components) if (r.results) r.results.success = success;
    }
    reportReuse(task, buildContext, tested.length - misses.length, tested.length);
    const out = fresh ? Object.assign(Object.create(Object.getPrototypeOf(fresh)), fresh) : { errors: [] };
    out.components = components;
    return out;
  };
  return wrapped;
}

// a task's code must not end the process with the pipeline in it (legacy's CLI would stop mid-build): it fails
const exit = process.exit.bind(process);
process.exit = (code) => {
  throw new Error(`a build task tried to exit the process (code ${code})`);
};

nextLine()
  .then((line) => run(JSON.parse(line)))
  .then(
    // exit once the line is out: on macOS a pipe write is asynchronous, and exiting right away cuts a big result off
    // at the pipe's buffer (64 KB)
    (result) => flushThenExit(result, 0),
    (e) => {
      let tasks = [];
      try {
        tasks = ran.pipes.flatMap((p) => p.taskResults || []).map(taskRow);
      } catch {}
      flushThenExit({ type: 'error', error: String((e && e.stack) || e), tasks, threw: ran.threw }, 1);
    }
  );
