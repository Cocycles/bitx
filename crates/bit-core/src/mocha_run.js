// bitx test: the components on an env with a Mocha tester, run the way Bit's MochaTester runs them: the env's
// mocharc (Mocha's own config loader), @babel/register with the env's Babel config for the source spec files,
// one Mocha instance per component, one after another.
// argv: <mocha package dir> <@babel/register dir> <mocharc or ""> <babel config or ""> <workspace root>
// env: BITX_MOCHA_COMPONENTS, JSON [{ id, specs: [absolute paths] }]
'use strict';
const path = require('path');
const Module = require('module');

// legacy's hookRequire (Bit runs testers in its own process): styles are {}, a package's main as fallback
const origRequire = Module.prototype.require;
Module.prototype.require = function (id) {
  if (typeof id === 'string' && (id.endsWith('.scss') || id.endsWith('.css') || id.endsWith('.less') || id === 'reset-css')) return {};
  try {
    return origRequire.call(this, id);
  } catch (firstErr) {
    if (!firstErr || firstErr.code !== 'MODULE_NOT_FOUND' || typeof id !== 'string') throw firstErr;
    try {
      const pkgJson = origRequire.call(this, path.join(id, 'package.json'));
      if (!pkgJson.main || pkgJson.main === 'index.js') throw firstErr;
      return origRequire.call(this, path.join(id, pkgJson.main));
    } catch {
      throw firstErr;
    }
  }
};

async function main() {
  const [mochaDir, registerDir, mocharc, babelConfig, wsRoot] = process.argv.slice(2);
  process.chdir(wsRoot);
  // to the specs, this is Mocha's own process (Bit's e2e helper picks the `bit` to run from process.argv)
  process.argv = [process.argv[0], path.join(mochaDir, 'bin', 'mocha.js')];
  const components = JSON.parse(process.env.BITX_MOCHA_COMPONENTS || '[]');
  const Mocha = require(mochaDir);
  const options = mocharc ? require(path.join(mochaDir, 'lib', 'cli', 'config')).loadConfig(mocharc) : {};
  require(registerDir)({ extensions: ['.es6', '.es', '.jsx', '.js', '.mjs', '.ts', '.tsx'], ...(babelConfig ? require(babelConfig) : {}) });
  let failed = 0;
  // `bitx test --json`: legacy's Tests, as Bit's MochaTester builds them (a TestResult per test: its titlePath, title,
  // state, duration and error; per file its counts and the run's duration)
  const legacy = [];
  // per spec file, what bitx reports a failure with (BITX_TEST_RESULTS: its CI annotations, the pull request's comment,
  // `--junit`): each test's status, duration and error (its stack: the message, then the frames)
  const files = [];
  const started = new Date().toISOString();
  // (from the error itself, not legacy's JSON copy of it: an Error's message and stack aren't own enumerable props, so
  // the copy of `throw new Error('boom')` or a node:assert failure has neither)
  const errorText = (e) => {
    if (!e || typeof e !== 'object') return String(e);
    const head = `${e.name || 'Error'}: ${e.message}`;
    const stack = typeof e.stack === 'string' ? e.stack : '';
    return stack ? (stack.includes(String(e.message)) ? stack : `${head}\n${stack}`) : head;
  };
  // each recorded test's raw error (Mocha's test.err), for its failure text
  const rawErrors = new Map();
  const plain = (e) => (e && typeof e === 'object' ? JSON.parse(JSON.stringify(e)) : e);
  for (const { id, specs, componentDir } of components) {
    process.stdout.write(`\n ${id}\n`);
    const mocha = new Mocha({ reporter: 'spec', ...options });
    specs.forEach((f) => mocha.addFile(f));
    // (by the resolved path: Mocha names a test's file path.resolve()d - backslashes on Windows, where bitx passes C:/…)
    const fileKey = (f) => (f ? path.resolve(f) : f);
    const byFile = new Map(specs.map((f) => [fileKey(f), []]));
    const record = (test) => {
      if (!test.state || !byFile.has(fileKey(test.file))) return;
      const r = { ancestor: test.titlePath(), name: test.title, status: test.state, duration: test.duration, error: undefined, failureErrOrStr: plain(test.err) };
      if (test.err) rawErrors.set(r, test.err);
      byFile.get(fileKey(test.file)).push(r);
    };
    try {
      const { failures, duration } = await new Promise((resolve) => {
        const runner = mocha.run((failures) => resolve({ failures, duration: runner.stats && runner.stats.duration }));
        runner.on('test end', record).on('fail', (test) => {
          if (test.type !== 'test') record(test);
        });
      });
      failed += failures;
      const testFiles = specs.map((f) => {
        const results = byFile.get(fileKey(f)) || [];
        const count = (s) => results.filter((r) => r.status === s).length;
        return { file: path.relative(componentDir || path.dirname(f), f), tests: results, pass: count('passed'), failed: count('failed'), pending: count('pending'), duration };
      });
      const errors = testFiles.flatMap((f) => f.error || f.tests.map((t) => t.failureErrOrStr)).filter(Boolean);
      legacy.push({ componentId: id, results: { testFiles }, errors });
      for (const f of specs) {
        const tests = (byFile.get(fileKey(f)) || []).map((r) => ({ name: r.name, status: r.status, duration: r.duration || 0, failure: r.status === 'failed' ? errorText(rawErrors.get(r) || r.failureErrOrStr || 'failed') : undefined }));
        files.push({ path: f, start: started, tests });
      }
    } catch (err) {
      // a spec that doesn't load (syntax, a missing module) fails its component, like legacy
      process.stderr.write(`Mocha found an error while working on component "${id}". ${(err && err.stack) || err}\n`);
      failed += 1;
      legacy.push({ componentId: id, results: { testFiles: [] }, errors: [plain(err)] });
      for (const f of specs) files.push({ path: f, start: started, error: errorText(err), tests: [] });
    }
  }
  // (the results are a report: writing them never changes the run's outcome)
  if (process.env.BITX_TEST_RESULTS) {
    try {
      require('fs').writeFileSync(process.env.BITX_TEST_RESULTS, JSON.stringify(files));
    } catch (e) {
      process.stderr.write(`bitx test: couldn't write the test results: ${(e && e.message) || e}\n`);
    }
  }
  if (process.env.BITX_TEST_LEGACY_JSON) {
    try {
      require('fs').writeFileSync(process.env.BITX_TEST_LEGACY_JSON, JSON.stringify({ components: legacy }));
    } catch (e) {
      process.stderr.write(`bitx test: couldn't write the test results: ${(e && e.message) || e}\n`);
    }
  }
  process.exit(failed ? 1 : 0);
}

main().catch((err) => {
  process.stderr.write(`${(err && err.stack) || err}\n`);
  // (why the run failed before it reported any spec file: bitx reports each of them as one that couldn't run, with it)
  if (process.env.BITX_TEST_CRASH) {
    try {
      require('fs').writeFileSync(process.env.BITX_TEST_CRASH, String((err && err.message) || err));
    } catch {}
  }
  process.exit(1);
});
