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
const config = mergeConfig(base, fromEnv);
config.test.include = specs;
config.test.passWithNoTests = true;
if (!config.test.pool) config.test.pool = 'threads';

const vitest = await startVitest('test', undefined, undefined, config);
await vitest?.close();
process.exit(process.exitCode ?? 0);
