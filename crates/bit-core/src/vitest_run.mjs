// bitx test: one Vitest run for the components on an env, configured the way Bit's VitestTester configures
// it (@teambit/vite.vitest-tester config-utils getConfig): its base config - globals, jsdom, the workspace
// root, non-scoped CSS modules, inlined deps, the threads pool - merged with the env's vitest config file,
// `include` = the components' spec files.
// argv: <vitest package dir> <env vitest config or ""> <workspace root> <spec files, relative to the root…>
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';

const [vitestDir, configPath, wsRoot, ...specs] = process.argv.slice(2);
process.chdir(wsRoot);

const importFrom = async (dir, rel) => import(pathToFileURL(path.join(dir, rel)).href);
const { startVitest } = await importFrom(vitestDir, 'dist/node.js');
// vite, as vitest resolves it
const viteDir = path.dirname(createRequire(path.join(vitestDir, 'package.json')).resolve('vite/package.json'));
const viteExports = JSON.parse(fs.readFileSync(path.join(viteDir, 'package.json'), 'utf8')).exports['.'];
const viteEntry = typeof viteExports === 'string' ? viteExports : viteExports.import?.default || viteExports.import || viteExports.default;
const { mergeConfig, loadConfigFromFile } = await importFrom(viteDir, viteEntry);

const [viteMajor, viteMinor] = JSON.parse(fs.readFileSync(path.join(viteDir, 'package.json'), 'utf8')).version.split('.').map(Number);
// no .env files loaded, as legacy's tester asks with `envFile: false` - which Vite 8 deprecates ("The `envFile` option is
// deprecated, please use `envDir: false` instead", every run): `envDir: false` where Vite reads it (6.3 on)
const noEnvFiles = viteMajor > 6 || (viteMajor === 6 && viteMinor >= 3) ? { envDir: false } : { envFile: false };

// a workspace component's package resolves to the one bitx links and compiles - node_modules/<package> at the
// workspace root, its dist there - from wherever it's imported. In a pnpm workspace a package's own node_modules
// links its workspace dependencies to their source folders (`workspace:^`), and Vite follows the link to the real
// folder: its package.json's main or exports name a dist/ nothing compiled there ("Failed to resolve entry for
// package"). Only bitx's linked packages (`_bit_local`, a folder, not a link) are resolved again, from the root.
const rootNm = path.join(wsRoot, 'node_modules');
const rootImporter = path.join(wsRoot, '__bitx_workspace_root__.js');
const bitLinked = new Map();
function isBitLinked(name) {
  if (!bitLinked.has(name)) {
    let linked = false;
    try {
      const dir = path.join(rootNm, name);
      linked = !fs.lstatSync(dir).isSymbolicLink() && JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'))._bit_local === true;
    } catch {}
    bitLinked.set(name, linked);
  }
  return bitLinked.get(name);
}
// a bare import's package name (`@scope/name/sub` → `@scope/name`); null for a path, a URL or a builtin (`node:fs`)
function packageName(id) {
  if (!id || /^[./\\\0]/.test(id) || id.includes(':')) return null;
  const parts = id.split('/');
  if (id.startsWith('@')) return parts.length >= 2 && parts[1] ? `${parts[0]}/${parts[1]}` : null;
  return parts[0];
}
const workspaceLinks = {
  name: 'bitx:workspace-links',
  enforce: 'pre',
  async resolveId(source, importer, options) {
    const name = packageName(source);
    if (!name || importer === rootImporter || !isBitLinked(name)) return null;
    return this.resolve(source, rootImporter, { ...options, skipSelf: true });
  },
};

const base = {
  root: wsRoot,
  configFile: false,
  ...noEnvFiles,
  plugins: [workspaceLinks],
  server: { fs: { strict: false } },
  cacheDir: path.resolve(wsRoot, 'node_modules', '.vitest'),
  test: {
    globals: true,
    environment: 'jsdom',
    root: wsRoot,
    testTimeout: 10000,
    css: { modules: { classNameStrategy: 'non-scoped' } },
    server: { deps: { inline: true } },
    watch: false,
  },
};
const fromEnv = configPath ? (await loadConfigFromFile({ command: 'build', mode: 'development' }, configPath))?.config || {} : {};
// the env's own say on .env files wins: its `envDir` (or `envFile`) as it set it, not bitx's `false` merged over it
if (fromEnv.envDir !== undefined || fromEnv.envFile !== undefined) {
  delete base.envDir;
  delete base.envFile;
}
// the env's own inline list wins: merged with `true`, vite's mergeConfig makes `[true, /re/]`, which vite-node can't
// read ("ex.test is not a function")
if (fromEnv.test?.server?.deps?.inline !== undefined || fromEnv.test?.deps?.inline !== undefined) delete base.test.server.deps.inline;
// JSX a spec file's tsconfig leaves as written ("jsx": "preserve": a Next.js app's, for Next's own compiler) - or no
// tsconfig at all - compiled with React's automatic runtime: Vite reads the nearest tsconfig of every file, the
// components' spec files included ("Unexpected JSX expression"). Only when that holds for every spec file of the run
// (each one's nearest tsconfig, its `extends` followed), and only when the env's config sets no JSX of its own: an
// explicit jsx option replaces the tsconfig's (its jsxFactory too), and a classic setup - preact's "h", a React without
// react/jsx-runtime, a pragma - keeps its own, as legacy's tester does.
const envSetsJsx = fromEnv.esbuild?.jsx !== undefined || fromEnv.oxc?.jsx !== undefined;
const jsxByTsconfig = new Map();
// a tsconfig's jsx: its own, else its `extends` chain's (a path or a package; an array: the last one setting it wins)
function tsconfigJsx(file, seen = new Set()) {
  if (seen.has(file)) return 'unset';
  seen.add(file);
  let json;
  try {
    json = JSON.parse(jsonc(fs.readFileSync(file, 'utf8')));
  } catch {
    return 'unknown';
  }
  if (json.compilerOptions?.jsx !== undefined) return json.compilerOptions.jsx;
  const bases = Array.isArray(json.extends) ? json.extends : json.extends ? [json.extends] : [];
  let found = 'unset';
  for (const ext of bases) {
    const resolved = resolveExtends(file, ext);
    if (!resolved) return 'unknown';
    const v = tsconfigJsx(resolved, seen);
    if (v !== 'unset') found = v;
  }
  return found;
}
function resolveExtends(from, ext) {
  const dir = path.dirname(from);
  const candidates = ext.startsWith('.') || path.isAbsolute(ext) ? [path.resolve(dir, ext)] : [];
  for (const c of candidates) {
    for (const f of [c, `${c}.json`, path.join(c, 'tsconfig.json')]) if (fs.existsSync(f) && fs.statSync(f).isFile()) return f;
  }
  if (candidates.length) return null;
  // a package's (`@tsconfig/next`, `next/tsconfig.json`), as TypeScript resolves it from the file's folder
  const req = createRequire(from);
  for (const id of [ext, `${ext}.json`, `${ext}/tsconfig.json`]) {
    try {
      return req.resolve(id);
    } catch {}
  }
  return null;
}
// the nearest tsconfig.json at or above a file, within the workspace
function nearestTsconfig(file) {
  let dir = path.dirname(path.resolve(wsRoot, file));
  const root = path.resolve(wsRoot);
  for (;;) {
    const candidate = path.join(dir, 'tsconfig.json');
    if (fs.existsSync(candidate)) return candidate;
    if (dir === root || path.dirname(dir) === dir) return null;
    dir = path.dirname(dir);
  }
}
const specJsx = (spec) => {
  const ts = nearestTsconfig(spec);
  if (!ts) return 'none';
  if (!jsxByTsconfig.has(ts)) jsxByTsconfig.set(ts, tsconfigJsx(ts));
  return jsxByTsconfig.get(ts);
};
// tsconfig's JSONC as JSON: a byte order mark, comments and trailing commas out - outside strings only (`"@/*"` is a
// path, not a comment; a "," inside a string stays)
function jsonc(src) {
  if (src.charCodeAt(0) === 0xfeff) src = src.slice(1);
  let out = '';
  for (let i = 0; i < src.length; i++) {
    const c = src[i];
    if (c === '"') {
      let j = i + 1;
      while (j < src.length && src[j] !== '"') j += src[j] === '\\' ? 2 : 1;
      out += src.slice(i, j + 1);
      i = j;
    } else if (c === '/' && src[i + 1] === '/') {
      while (i < src.length && src[i] !== '\n') i++;
      out += '\n';
    } else if (c === '/' && src[i + 1] === '*') {
      i = src.indexOf('*/', i + 2);
      if (i < 0) break;
      i++;
    } else if (c === ',') {
      // a trailing comma: the next thing that isn't whitespace or a comment closes the object or array
      let k = i + 1;
      for (;;) {
        while (k < src.length && /\s/.test(src[k])) k++;
        if (src[k] === '/' && src[k + 1] === '/') {
          while (k < src.length && src[k] !== '\n') k++;
        } else if (src[k] === '/' && src[k + 1] === '*') {
          const e = src.indexOf('*/', k + 2);
          k = e < 0 ? src.length : e + 2;
        } else break;
      }
      if (src[k] !== '}' && src[k] !== ']') out += c;
    } else {
      out += c;
    }
  }
  return out;
}
if (!envSetsJsx && specs.length > 0 && specs.every((spec) => ['preserve', 'none'].includes(specJsx(spec)))) {
  Object.assign(base, viteMajor >= 8 ? { oxc: { jsx: { runtime: 'automatic' } } } : { esbuild: { jsx: 'automatic' } });
}
const config = mergeConfig(base, fromEnv);
config.test.include = specs;
config.test.passWithNoTests = true;
if (!config.test.pool) config.test.pool = 'threads';

// bitx annotates the failed tests itself (BITX_TEST_RESULTS, in CI): Vitest's own GitHub Actions reporter, which it
// adds when no reporter is set, would annotate each of them a second time
if (process.env.BITX_TEST_RESULTS && process.env.GITHUB_ACTIONS === 'true' && !config.test.reporters) config.test.reporters = ['default'];

const started = new Date().toISOString();
const vitest = await startVitest('test', undefined, undefined, config);
await vitest?.close();
// (the results are a report: writing them never changes the run's outcome)
if (process.env.BITX_TEST_RESULTS && vitest) {
  try {
    writeResults(process.env.BITX_TEST_RESULTS, vitest.state.getFiles(), started);
  } catch (e) {
    process.stderr.write(`bitx test: couldn't write the test results: ${e?.message || e}\n`);
  }
}
if (process.env.BITX_TEST_LEGACY_JSON && vitest) {
  try {
    writeLegacy(process.env.BITX_TEST_LEGACY_JSON, vitest.state.getFiles(), Array.from(vitest.state.errorsSet || []));
  } catch (e) {
    process.stderr.write(`bitx test: couldn't write the test results: ${e?.message || e}\n`);
  }
}

// per spec file, what bitx reports a failure with (its CI annotations, the pull request's comment, `--junit`): a file
// that couldn't run (its suites' errors), each test's status, duration and failure - the error's name and message,
// then its stack's frames (Vitest's parsed ones, at the source files' lines)
function writeResults(file, files, start) {
  const errorText = (e) => {
    if (!e || typeof e !== 'object') return String(e ?? '');
    const head = e.message !== undefined ? `${e.name && e.name !== 'Error' ? `${e.name}: ` : ''}${e.message}` : String(e.stack || '').split('\n')[0];
    const frames = Array.isArray(e.stacks) && e.stacks.length
      ? e.stacks.map((s) => `    at ${s.method ? `${s.method} (${s.file}:${s.line}:${s.column})` : `${s.file}:${s.line}:${s.column}`}`)
      : String(e.stack || '').split('\n').filter((l) => /^\s*(at |❯ )/.test(l));
    return [head, ...frames].join('\n');
  };
  const status = (s) => ({ pass: 'passed', fail: 'failed', skip: 'skipped', todo: 'todo' })[s] || 'pending';
  const out = files.map((f) => {
    const tests = [];
    const errors = [...(f.result?.errors || [])];
    const walk = (task) => {
      if (task.type === 'test') {
        const s = status(task.result?.state || task.mode);
        tests.push({ name: task.name, status: s, duration: task.result?.duration || 0, failure: s === 'failed' ? (task.result?.errors || []).map(errorText).join('\n') || 'failed' : undefined });
        return;
      }
      if (task !== f) errors.push(...(task.result?.errors || []));
      for (const sub of task.tasks || []) walk(sub);
    };
    walk(f);
    return { path: f.filepath, start, error: errors.length ? errors.map(errorText).join('\n') : undefined, tests };
  });
  fs.writeFileSync(file, JSON.stringify(out));
}

// `bitx test --json`: legacy's Tests as Bit's VitestTester builds them (report-utils getResultFromFiles: per test its
// state, duration and first error's message - its ancestors left empty, as the tester does -, per file the counts and
// its suites' errors, VitestError objects serialized as their own props)
function writeLegacy(file, files, unhandled) {
  const real = (p) => {
    try {
      return fs.realpathSync(p);
    } catch {
      return p;
    }
  };
  const state = (s) => ({ pass: 'passed', fail: 'failed', skip: 'skipped', todo: 'todo' })[s] || 'pending';
  const plain = (e) => (e && typeof e === 'object' ? JSON.parse(JSON.stringify(e)) : e);
  const vitestError = (stack) => (stack === undefined ? {} : { stack });
  const traverse = (task) => {
    const info = { resultList: [], pass: 0, failed: 0, pending: 0, duration: 0, slow: false, errorList: [] };
    if (task.type === 'test') {
      const error = task.result?.errors?.[0];
      const errorStr = error?.message || error?.stack;
      const status = state(task.result?.state);
      if (status === 'passed') info.pass += 1;
      else if (status === 'failed') info.failed += 1;
      else if (status === 'pending') info.pending += 1;
      info.duration += task.result?.duration || 0;
      const failed = status === 'failed';
      info.resultList.push({ ancestor: [], name: task.name, status, duration: task.result?.duration, error: failed ? undefined : errorStr, failureErrOrStr: failed ? errorStr : undefined });
    }
    if (task.type === 'suite') {
      info.errorList.push(...(task.result?.errors || []));
      for (const sub of task.tasks || []) {
        const s = traverse(sub);
        info.pass += s.pass;
        info.failed += s.failed;
        info.pending += s.pending;
        info.duration += s.duration;
        info.slow = info.slow || s.slow;
        info.resultList.push(...s.resultList);
        info.errorList.push(...s.errorList);
      }
    }
    return info;
  };
  const components = JSON.parse(process.env.BITX_TEST_COMPONENTS || '[]').map(({ id, specs, componentDir }) => {
    const mine = new Set(specs.map(real));
    const tests = [];
    const fileErrors = [];
    for (const f of files.filter((f) => mine.has(real(f.filepath)))) {
      const { resultList, pass, failed, pending, duration, slow, errorList } = traverse(f);
      let fileError;
      if (errorList.length) {
        const message = errorList.map((e) => e.message || e.stack || '').join('\n');
        const stack = errorList.map((e) => e.stack || '').join('\n');
        fileError = { message, stack, name: 'VitestError' };
        fileErrors.push(vitestError(stack));
      }
      tests.push({ file: path.relative(componentDir || path.dirname(f.filepath), f.filepath), tests: resultList, pass, failed, pending, duration, slow, error: fileError });
    }
    const errors = [];
    for (const t of tests.flatMap((f) => f.tests)) {
      if (t.error) errors.push(vitestError());
      if (t.failureErrOrStr) errors.push(vitestError());
    }
    errors.push(...unhandled.map(plain), ...fileErrors);
    return { componentId: id, results: { testFiles: tests, success: errors.length === 0, start: 0 }, errors };
  });
  fs.writeFileSync(file, JSON.stringify({ components }));
}
process.exit(process.exitCode ?? 0);
