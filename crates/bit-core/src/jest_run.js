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

main().catch((err) => {
  process.stderr.write(`${(err && err.stack) || err}\n`);
  process.exit(1);
});
