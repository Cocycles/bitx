// @bit-no-check - runs inside envs (their own tester's packages): not bit-core's own dependencies
// bitx test: an env's own tester (a tester class bitx has no native runner for, e.g. a framework's Vitest tester that
// prepares the framework per component), run as legacy's TesterService runs it: `env.tester()` instantiated with an
// env context, then `tester.test(context)` with the components' spec files as its patterns. What it asks of Bit gets a
// stand-in. Exits 1 when a test failed or the tester reported an error.
// BITX_ENV_TESTER: {"envId", "envVersion", "envMain", "rootDir", "components": [{"id", "componentDir", "specs": [abs]}]}
'use strict';
const path = require('path');

const job = JSON.parse(process.env.BITX_ENV_TESTER || '{}');

// Bit's core aspects (`@teambit/tester`, `@teambit/component`): legacy runs a tester inside Bit, which always has
// them - one the workspace's install doesn't have comes from the installed runtime
if (process.env.BITX_BIT_RUNTIME_NM) {
  const Module = require('module');
  const origResolve = Module._resolveFilename;
  const runtimeRequire = Module.createRequire(path.join(process.env.BITX_BIT_RUNTIME_NM, '..', 'package.json'));
  Module._resolveFilename = function (request, parent, isMain, options) {
    try {
      return origResolve.call(this, request, parent, isMain, options);
    } catch (e) {
      if (e && e.code === 'MODULE_NOT_FOUND' && /^@teambit\/[^/.]+(\/.*)?$/.test(request)) {
        try { return runtimeRequire.resolve(request); } catch {}
      }
      throw e;
    }
  };
}

/** `scope/name@version` as a ComponentID: what a tester reads of one */
function componentIdOf(str) {
  const at = str.indexOf('@', 1);
  const name = at > 0 ? str.slice(0, at) : str;
  const version = at > 0 ? str.slice(at + 1) : undefined;
  const slash = name.indexOf('/');
  const fullName = name.slice(slash + 1);
  return {
    scope: name.slice(0, slash),
    fullName,
    name: fullName,
    version,
    hasVersion: () => !!version,
    toString: () => str,
    toStringWithoutVersion: () => name,
    isEqual: (other) => String(other) === str,
    isEqualWithoutVersion: (other) => String(other).split('@')[0] === name,
  };
}

async function loadEnv(main) {
  let mod;
  try {
    mod = require(main);
  } catch (e) {
    // an ES module Node can't require (top-level await): imported
    if (!e || (e.code !== 'ERR_REQUIRE_ASYNC_MODULE' && e.code !== 'ERR_REQUIRE_ESM')) throw e;
    mod = await import(require('url').pathToFileURL(main).href);
  }
  let env = mod && mod.__esModule && mod.default ? mod.default : mod.default || mod;
  if (typeof env === 'function') env = new env();
  return env;
}

/** whether a tester's results (legacy's Tests: components with their TestsResult) hold a failure */
function failed(tests) {
  const components = (tests && tests.components) || [];
  return components.some((c) => {
    if (c.errors && c.errors.length) return true;
    const r = c.results;
    if (!r) return false;
    if (r.success === false) return true;
    return (r.testFiles || []).some((f) => f.failed > 0 || !!f.error);
  });
}

async function main() {
  process.chdir(job.rootDir);
  const env = await loadEnv(job.envMain);
  if (typeof env.tester !== 'function') throw new Error(`the env ${job.envId} has no tester()`);
  const noop = new Proxy(function () {}, { get: (_, k) => (k === Symbol.toPrimitive ? () => '' : k === 'then' ? undefined : noop), apply: () => noop });
  const logger = new Proxy({}, { get: () => () => logger });
  const envId = componentIdOf(job.envVersion ? `${job.envId}@${job.envVersion}` : job.envId);
  const context = { envId, name: job.envId, createLogger: () => logger, getAspect: () => noop, createWorker: () => noop };
  let tester = env.tester();
  if (typeof tester === 'function') tester = tester(context);
  tester = await tester;
  if (!tester || typeof tester.test !== 'function') throw new Error(`the env ${job.envId}'s tester has no test()`);

  // the components and their spec files as legacy's TesterContext has them (a ComponentMap of pattern entries)
  const entries = job.components.map((c) => {
    const id = componentIdOf(c.id);
    const component = { id, state: { filesystem: { files: [] } }, filesystem: { files: [] } };
    const entry = { componentDir: c.componentDir, paths: c.specs.map((p) => ({ path: p, relative: path.relative(c.componentDir, p) })) };
    return [component, entry];
  });
  // (legacy's ComponentMap: its components, entries by component, get by id)
  const patterns = {
    components: entries.map(([c]) => c),
    toArray: () => entries,
    flattenValue: () => entries.map(([, e]) => e),
    map: (fn) => entries.map(([c, e]) => fn(e, c)),
    get: (component) => entries.find(([c]) => String(c.id) === String(component.id)),
  };
  const testerContext = {
    components: entries.map(([c]) => c),
    patterns,
    rootPath: job.rootDir,
    specFiles: patterns,
    debug: false,
    watch: false,
    ui: false,
    coverage: false,
    updateSnapshot: false,
    envRuntime: { id: String(envId) },
    release: false,
  };
  const tests = await tester.test(testerContext);
  // `bitx test --json` (and sign's recorded results): the tester's own Tests, as legacy's test --json prints them
  // (componentId as a string) - a report too: a value that doesn't serialize or a failed write never fails the run
  if (process.env.BITX_TEST_LEGACY_JSON) {
    try {
      const components = ((tests && tests.components) || []).map((c) => ({ ...c, componentId: String(c.componentId) }));
      require('fs').writeFileSync(process.env.BITX_TEST_LEGACY_JSON, JSON.stringify({ components }));
    } catch (e) {
      process.stderr.write(`bitx test: couldn't write the test results: ${(e && e.message) || e}\n`);
    }
  }
  // (the results are a report: writing them never changes the run's outcome)
  if (process.env.BITX_TEST_RESULTS) {
    try {
      require('fs').writeFileSync(process.env.BITX_TEST_RESULTS, JSON.stringify(fileResults(tests)));
    } catch (e) {
      process.stderr.write(`bitx test: couldn't write the test results: ${(e && e.message) || e}\n`);
    }
  }
  process.exit(failed(tests) ? 1 : 0);
}

/**
 * The tester's Tests per spec file, what bitx reports a failure with (BITX_TEST_RESULTS: its CI annotations, the pull
 * request's comment, `--junit`): a file at its spec's absolute path (a tester names it relative to the component's
 * directory, or by its file name), each test's status, duration and failure, a file that couldn't run.
 */
function fileResults(tests) {
  const text = (e) => {
    if (e === undefined || e === null) return undefined;
    if (typeof e !== 'object') return String(e);
    return String(e.stack || (e.message !== undefined ? `${e.name || 'Error'}: ${e.message}` : JSON.stringify(e)));
  };
  const start = new Date().toISOString();
  const out = [];
  for (const c of (tests && tests.components) || []) {
    const mine = job.components.find((j) => j.id === String(c.componentId) || String(c.componentId).startsWith(`${j.id}@`) || j.id.endsWith(`/${String(c.componentId).split('@')[0]}`));
    const specs = mine ? mine.specs.map(String) : [];
    const spec = (file) => {
      if (!file) return undefined;
      if (path.isAbsolute(file)) return file;
      const under = mine ? path.resolve(String(mine.componentDir), file) : undefined;
      return specs.find((s) => s === under) || specs.find((s) => s.endsWith(`${path.sep}${file}`) || s.endsWith(`/${file}`)) || under || file;
    };
    for (const f of (c.results && c.results.testFiles) || []) {
      out.push({
        path: spec(f.file),
        start,
        error: f.error ? text(f.error) || 'the spec file failed' : undefined,
        tests: (f.tests || []).map((t) => ({ name: t.name, status: t.status, duration: t.duration || 0, failure: t.status === 'failed' ? text(t.failureErrOrStr || t.error) || 'failed' : undefined })),
      });
    }
  }
  return out;
}

main().catch((err) => {
  process.stderr.write(`bitx test: the env's tester failed: ${(err && err.stack) || err}\n`);
  // (why the run failed before it reported any spec file: bitx reports each of them as one that couldn't run, with it)
  if (process.env.BITX_TEST_CRASH) {
    try {
      require('fs').writeFileSync(process.env.BITX_TEST_CRASH, String((err && err.message) || err));
    } catch {}
  }
  process.exit(1);
});
