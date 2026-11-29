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
  for (const { id, specs } of components) {
    process.stdout.write(`\n ${id}\n`);
    const mocha = new Mocha({ reporter: 'spec', ...options });
    specs.forEach((f) => mocha.addFile(f));
    try {
      failed += await new Promise((resolve) => mocha.run((failures) => resolve(failures)));
    } catch (err) {
      // a spec that doesn't load (syntax, a missing module) fails its component, like legacy
      process.stderr.write(`Mocha found an error while working on component "${id}". ${(err && err.stack) || err}\n`);
      failed += 1;
    }
  }
  process.exit(failed ? 1 : 0);
}

main().catch((err) => {
  process.stderr.write(`${(err && err.stack) || err}\n`);
  process.exit(1);
});
