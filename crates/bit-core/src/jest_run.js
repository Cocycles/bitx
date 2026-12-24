// bitx test: one Jest run for the components on an env, configured the way Bit's JestTester configures it
// in a workspace: the env's jest config, rootDir at the workspace, testMatch = the components' source spec
// files (transformed by the env's config), the components' source dirs as roots (their __mocks__ apply).
// argv: <jest package dir> <env jest config> <workspace root> <snapshot resolver or ""> <spec files…>
// env: BITX_JEST_SOURCE_ROOTS, newline-separated component dirs
'use strict';
const path = require('path');
const Module = require('module');

// legacy's hookRequire (Bit loads the env's Jest config in its own process): styles are {}, a package's main
// as fallback - an env's config can reach aspects whose UI code requires its styles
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
  const [jestDir, configPath, wsRoot, snapshotResolver, ...specs] = process.argv.slice(2);
  process.chdir(wsRoot);
  const envConfig = require(configPath);
  const roots = (process.env.BITX_JEST_SOURCE_ROOTS || '').split('\n').filter(Boolean);
  const config = {
    ...envConfig,
    rootDir: wsRoot,
    // the components' dirs, not the whole workspace with its node_modules
    roots: roots.length ? roots : [wsRoot],
    testMatch: specs,
    testPathIgnorePatterns: [...(envConfig.testPathIgnorePatterns || []), '^.*__snapshots__.*.spec.*'],
  };
  // Bit's local snapshot resolver, as Bit's JestTester assigns it
  if (snapshotResolver) config.snapshotResolver = snapshotResolver;
  const { runCLI } = require(jestDir);
  // `ci` left to Jest, as legacy's JestTester leaves it: a new snapshot is written on a developer's machine, refused
  // in CI (where a missing snapshot fails the test)
  const { results } = await runCLI({ config: JSON.stringify(config), watchman: false, passWithNoTests: true }, [wsRoot]);
  if (process.env.BITX_TEST_RESULTS) writeResults(process.env.BITX_TEST_RESULTS, results);
  if (process.env.BITX_TEST_LEGACY_JSON) {
    try {
      writeLegacy(process.env.BITX_TEST_LEGACY_JSON, results, config, jestDir);
    } catch (e) {
      process.stderr.write(`bitx test: couldn't write the test results: ${(e && e.message) || e}\n`);
    }
  }
  // failed as legacy's JestTester counts it: a failed test, or a test file that didn't run (its exec error / failure
  // message). Jest's `success` is also false for a missed coverage threshold, which legacy doesn't fail a run on.
  const failed =
    results.numFailedTests > 0 ||
    results.numRuntimeErrorTestSuites > 0 ||
    (results.testResults || []).some((t) => t.testExecError || (t.failureMessage && t.numFailingTests === 0 && !t.numPassingTests));
  process.exit(failed ? 1 : 0);
}

// per spec file, what `bitx test --junit` reports (legacy's JestTester results: a file's exec error, each
// test's status, duration and failure)
function writeResults(file, results) {
  const files = results.testResults.map((t) => ({
    path: t.testFilePath,
    start: new Date(results.startTime).toISOString(),
    error: t.testExecError ? t.testExecError.message || t.failureMessage || '' : undefined,
    tests: t.testResults.map((r) => ({
      name: r.title,
      status: r.status,
      duration: r.duration || 0,
      failure: r.status === 'failed' ? (r.failureMessages || []).join('\n') : undefined,
    })),
  }));
  require('fs').writeFileSync(file, JSON.stringify(files));
}

// `bitx test --json`: legacy's Tests for this run (Bit's JestTester buildTestsObj: per component its spec files' results,
// the run's success and start, the defender jest tester's coverage - empty without --coverage - and the files'
// errors as JestError objects serialize: their own code and type only)
// env: BITX_TEST_COMPONENTS, JSON [{ id, specs: [absolute paths] }]
function writeLegacy(file, results, config, jestDir) {
  const fs = require('fs');
  const real = (p) => {
    try {
      return fs.realpathSync(p);
    } catch {
      return p;
    }
  };
  let formatResultsErrors;
  try {
    const core = path.dirname(require.resolve('@jest/core/package.json', { paths: [jestDir] }));
    formatResultsErrors = require(require.resolve('jest-message-util', { paths: [jestDir, core] })).formatResultsErrors;
  } catch {
    formatResultsErrors = undefined;
  }
  const formatted = (r) => {
    if (formatResultsErrors) {
      try {
        return formatResultsErrors([r], config, { noStackTrace: true }) || undefined;
      } catch {
        // below
      }
    }
    return r.failureMessages && r.failureMessages.length ? r.failureMessages.join('\n') : undefined;
  };
  const jestError = (code, type) => {
    const e = {};
    if (code !== undefined) e.code = code;
    if (type !== undefined) e.type = type;
    return e;
  };
  const zero = { total: 0, covered: 0, skipped: 0, pct: 0 };
  const coverage = { files: [], total: { lines: zero, functions: zero, statements: zero, branches: zero } };
  const components = JSON.parse(process.env.BITX_TEST_COMPONENTS || '[]')
    .map(({ id, specs }) => {
      const mine = new Set(specs.map(real));
      const files = (results.testResults || []).filter((t) => mine.has(real(t.testFilePath)) || specs.includes(t.testFilePath));
      if (!files.length) return undefined;
      const errors = [];
      for (const t of files) {
        // (legacy's run reports an exec error's type as "Error" - Jest's serialized error; in-band it has none)
        if (t.testExecError) errors.push(jestError(t.testExecError.code, t.testExecError.type !== undefined ? t.testExecError.type : 'Error'));
        else if (t.failureMessage) errors.push(jestError());
      }
      const testFiles = files.map((t) => {
        const f = {
          file: path.basename(t.testFilePath),
          tests: (t.testResults || []).map((r) => {
            const error = formatted(r);
            const failed = r.status === 'failed';
            return { ancestor: r.ancestorTitles, name: r.title, status: r.status, duration: r.duration, error: failed ? undefined : error, failureErrOrStr: failed ? error : undefined };
          }),
          pass: t.numPassingTests,
          failed: t.numFailingTests,
          pending: t.numPendingTests,
          duration: t.perfStats ? t.perfStats.runtime : undefined,
          slow: t.perfStats ? t.perfStats.slow : undefined,
        };
        if (t.testExecError) f.error = jestError();
        return f;
      });
      return { componentId: id, results: { testFiles, success: results.success, start: results.startTime, coverage }, errors };
    })
    .filter(Boolean);
  fs.writeFileSync(file, JSON.stringify({ components }));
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
