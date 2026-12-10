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

const viteMajor = Number(JSON.parse(fs.readFileSync(path.join(viteDir, 'package.json'), 'utf8')).version.split('.')[0]);

const base = {
  root: wsRoot,
  configFile: false,
  envFile: false,
  plugins: [],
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

const vitest = await startVitest('test', undefined, undefined, config);
await vitest?.close();
if (process.env.BITX_TEST_LEGACY_JSON && vitest) writeLegacy(process.env.BITX_TEST_LEGACY_JSON, vitest.state.getFiles(), Array.from(vitest.state.errorsSet || []));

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
