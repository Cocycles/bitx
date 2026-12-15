//! Offline stand-ins for packages only bit.cloud's registry has, published to the case's local npm registry under the
//! same names: `@teambit/typescript.typescript-compiler`, `@teambit/defender.mocha-tester`,
//! `@teambit/defender.jest-tester`, `@teambit/defender.testers.multi-tester`, the envs `@teambit/react.react-env`,
//! `@teambit/node.node` and `@teambit/mdx.mdx-env` (with the MDX and Babel compilers bitx's env host loads through it)
//! and `@teambit/mdx.ui.mdx-scope-context`. Each is small code written for these tests - not bit.cloud's - with the
//! API the cases' envs use: `TypescriptCompiler` / `TypescriptTask`, `MochaTester` / `MochaTask`, `JestTester` /
//! `JestTask`, `MultiTester` / `MultiTesterTask` and extendable env classes, each `from(options)` returning an env
//! handler as Bit's own do (`context => instance` for a compiler or a tester, `{ name, handler }` for a build task).
//! Their npm dependencies (typescript, mocha, jest, Babel) are npm's, reached through the registry's uplink like any
//! other npm package the cases install.

use super::{json, Helper, NpmRegistry, Package};

/// The stand-in `@teambit/typescript.typescript-compiler`: a TypeScript compiler (transpileModule with the env's
/// tsconfig) and its build task, which writes each capsule's `dist/`.
pub fn typescript_compiler(version: &str) -> Package {
    Package::new("@teambit/typescript.typescript-compiler", version)
        .manifest(json!({
            "description": "an offline stand-in for bitx's e2e cases",
            "dependencies": { "typescript": "6.0.3" },
            "componentId": { "scope": "teambit.typescript", "name": "typescript-compiler", "version": version },
        }))
        .file("index.js", TYPESCRIPT_COMPILER_JS)
}

/// The stand-in `@teambit/defender.mocha-tester`: a Mocha tester and its build task, which runs each capsule's spec
/// files through @babel/register with the env's Babel options and prints Mocha's report.
pub fn mocha_tester(version: &str) -> Package {
    Package::new("@teambit/defender.mocha-tester", version)
        .manifest(json!({
            "description": "an offline stand-in for bitx's e2e cases",
            "dependencies": { "mocha": "11.7.1", "@babel/register": "7.18.9", "@babel/core": "7.26.10" },
            "componentId": { "scope": "teambit.defender", "name": "mocha-tester", "version": version },
        }))
        .file("index.js", MOCHA_TESTER_JS)
}

/// The stand-in `@teambit/react.react-env`: a `ReactEnv` class an env extends, compiling TSX with the stand-in
/// TypeScript compiler and a React tsconfig (what bitx reads of an env statically: its `compiler()`).
pub fn react_env(version: &str) -> Package {
    Package::new("@teambit/react.react-env", version)
        .manifest(json!({
            "description": "an offline stand-in for bitx's e2e cases",
            "dependencies": { "@teambit/typescript.typescript-compiler": "3.0.0", "typescript": "6.0.3" },
            "componentId": { "scope": "teambit.react", "name": "react-env", "version": version },
        }))
        .file("index.js", REACT_ENV_JS)
        .file("config/tsconfig.json", REACT_TSCONFIG)
        .file("jest/jest.config.js", JEST_CONFIG_JS)
        .file("jest/transform.js", JEST_TRANSFORM_JS)
}

/// The stand-in `@teambit/node.node`: a `NodeEnv` class an env extends, compiling with the stand-in TypeScript
/// compiler and a Node tsconfig.
pub fn node_env(version: &str) -> Package {
    Package::new("@teambit/node.node", version)
        .manifest(json!({
            "description": "an offline stand-in for bitx's e2e cases",
            "main": "node.bit-env.js",
            "dependencies": { "@teambit/typescript.typescript-compiler": "3.0.0" },
            "componentId": { "scope": "teambit.node", "name": "node", "version": version },
        }))
        .file("index.js", "module.exports = require('./node.bit-env');\n")
        .file("node.bit-env.js", NODE_ENV_JS)
        .file("config/tsconfig.json", NODE_TSCONFIG)
}

/// The stand-in `@teambit/mdx.mdx-env`: an `MdxEnv` class whose compiler is the MDX multi-compiler (bitx's env host
/// compiles its components with the MDX and Babel compilers it reaches through it).
pub fn mdx_env(version: &str) -> Package {
    Package::new("@teambit/mdx.mdx-env", version)
        .manifest(json!({
            "description": "an offline stand-in for bitx's e2e cases",
            "main": "mdx.bit-env.js",
            "dependencies": { "@teambit/mdx.compilers.mdx-multi-compiler": "1.0.0" },
            "componentId": { "scope": "teambit.mdx", "name": "mdx-env", "version": version },
        }))
        .file("index.js", "module.exports = require('./mdx.bit-env');\n")
        .file("mdx.bit-env.js", MDX_ENV_JS)
}

/// The stand-in `@teambit/mdx.compilers.mdx-multi-compiler`: MDX files through the MDX compiler, the rest through
/// Babel with its `config/babel.config.js`.
pub fn mdx_multi_compiler(version: &str) -> Package {
    Package::new("@teambit/mdx.compilers.mdx-multi-compiler", version)
        .manifest(json!({
            "description": "an offline stand-in for bitx's e2e cases",
            "dependencies": {
                "@teambit/mdx.compilers.mdx-compiler": "1.0.0",
                "@teambit/compilation.babel-compiler": "1.0.0",
                "@babel/preset-typescript": "7.26.0",
                "@babel/preset-react": "7.26.3",
                "@babel/plugin-transform-modules-commonjs": "7.26.3"
            },
            "componentId": { "scope": "teambit.mdx", "name": "compilers/mdx-multi-compiler", "version": version },
        }))
        .file("index.js", MDX_MULTI_COMPILER_JS)
        .file("config/babel.config.js", MDX_BABEL_CONFIG_JS)
}

/// The stand-in `@teambit/mdx.compilers.mdx-compiler`: an `.mdx` / `.md` file as a module whose default export
/// renders its text (not MDX's compilation: what the cases check is that the env's compiler wrote `<file>.js`).
pub fn mdx_compiler(version: &str) -> Package {
    Package::new("@teambit/mdx.compilers.mdx-compiler", version)
        .manifest(json!({
            "description": "an offline stand-in for bitx's e2e cases",
            "componentId": { "scope": "teambit.mdx", "name": "compilers/mdx-compiler", "version": version },
        }))
        .file("index.js", MDX_COMPILER_JS)
}

/// The stand-in `@teambit/compilation.babel-compiler`: `BabelCompiler.create({ babelConfig })`, transpiling with
/// @babel/core and that config.
pub fn babel_compiler(version: &str) -> Package {
    Package::new("@teambit/compilation.babel-compiler", version)
        .manifest(json!({
            "description": "an offline stand-in for bitx's e2e cases",
            "dependencies": { "@babel/core": "7.26.10" },
            "componentId": { "scope": "teambit.compilation", "name": "babel-compiler", "version": version },
        }))
        .file("index.js", BABEL_COMPILER_JS)
}

/// The stand-in `@teambit/mdx.ui.mdx-scope-context`: an MDX scope provider (a component that renders its children).
pub fn mdx_scope_context(version: &str) -> Package {
    Package::new("@teambit/mdx.ui.mdx-scope-context", version)
        .manifest(json!({
            "description": "an offline stand-in for bitx's e2e cases",
            "componentId": { "scope": "teambit.mdx", "name": "ui/mdx-scope-context", "version": version },
        }))
        .file("index.js", "'use strict';\n// An offline stand-in for @teambit/mdx.ui.mdx-scope-context (bitx's e2e cases).\nfunction MDXScopeProvider({ children }) { return children; }\nmodule.exports = { MDXScopeProvider };\n")
}

/// The stand-in `@teambit/defender.jest-tester`: a Jest tester and its build task, which runs Jest with the env's
/// config on each capsule's spec files (or the files the env's `resolveSpecPaths` gives).
pub fn jest_tester(version: &str) -> Package {
    Package::new("@teambit/defender.jest-tester", version)
        .manifest(json!({
            "description": "an offline stand-in for bitx's e2e cases",
            "dependencies": { "jest": "29.7.0" },
            "componentId": { "scope": "teambit.defender", "name": "jest-tester", "version": version },
        }))
        .file("index.js", JEST_TESTER_JS)
}

/// The stand-in `@teambit/defender.testers.multi-tester`: `MultiTester` / `MultiTesterTask`, running several
/// testers one after another.
pub fn multi_tester(version: &str) -> Package {
    Package::new("@teambit/defender.testers.multi-tester", version)
        .manifest(json!({
            "description": "an offline stand-in for bitx's e2e cases",
            "componentId": { "scope": "teambit.defender", "name": "testers/multi-tester", "version": version },
        }))
        .file("index.js", MULTI_TESTER_JS)
}

impl Helper {
    /// What legacy's default `installFromBitDevRegistry` gives a case (bit.cloud's `@teambit` packages), offline:
    /// the case's registry over npm with the stand-ins published and `@teambit` routed to it, running until the
    /// case ends.
    pub fn serve_standins(&self) {
        let reg = self.npm_registry_over_npm(&[]);
        reg.publish_standins(self);
        self.keep(reg);
    }
}

impl NpmRegistry {
    /// Publish the stand-ins and route `@teambit` here (its other packages redirect to npm through the uplink).
    pub fn publish_standins(&self, h: &Helper) {
        self.route_scope(h, "@teambit");
        for p in [
            typescript_compiler("3.0.0"),
            mocha_tester("1.1.1"),
            react_env("1.3.5"),
            node_env("1.0.0"),
            mdx_env("1.0.0"),
            mdx_multi_compiler("1.0.0"),
            mdx_compiler("1.0.0"),
            babel_compiler("1.0.0"),
            mdx_scope_context("1.0.7"),
            jest_tester("1.0.0"),
            multi_tester("1.0.0"),
        ] {
            self.publish_standin(h, &p);
        }
    }

    /// Publish one stand-in (another version a case pins), unless the registry has that version already.
    pub fn publish_standin(&self, h: &Helper, p: &Package) {
        if !self
            .packument(&p.name)
            .is_some_and(|m| m["versions"].get(&p.version).is_some())
        {
            self.publish(h, p);
        }
    }
}

const TYPESCRIPT_COMPILER_JS: &str = r#"'use strict';
// An offline stand-in for @teambit/typescript.typescript-compiler (bitx's e2e cases): transpiles with TypeScript's
// transpileModule and the env's tsconfig compilerOptions.
const fs = require('fs');
const path = require('path');
const ts = require('typescript');

const SUPPORTED = ['.ts', '.tsx', '.js', '.jsx', '.mts', '.cts'];
const SKIPPED_DIRS = new Set(['node_modules', 'dist', 'artifacts', '.git']);

function compilerOptionsOf(tsconfigPath) {
  if (!tsconfigPath) return {};
  const read = ts.readConfigFile(tsconfigPath, ts.sys.readFile);
  if (read.error) return {};
  return ts.parseJsonConfigFileContent(read.config, ts.sys, path.dirname(tsconfigPath)).options;
}

function distPath(rel) {
  const ext = path.extname(rel);
  return SUPPORTED.includes(ext) && !rel.endsWith('.d.ts') ? rel.slice(0, -ext.length) + '.js' : rel;
}

function walk(dir, base, out) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    if (e.isDirectory()) {
      if (!SKIPPED_DIRS.has(e.name)) walk(path.join(dir, e.name), path.join(base, e.name), out);
    } else out.push(path.join(base, e.name));
  }
  return out;
}

class TypescriptCompilerInstance {
  constructor(options) {
    this.id = 'teambit.typescript/typescript-compiler';
    this.displayName = 'TypeScript';
    this.distDir = 'dist';
    this.shouldCopyNonSupportedFiles = true;
    this.options = options || {};
    this.compilerOptions = compilerOptionsOf(this.options.tsconfig);
  }
  version() { return ts.version; }
  displayConfig() { return JSON.stringify(this.compilerOptions, null, 2); }
  getDistDir() { return this.distDir; }
  getDistPathBySrcPath(srcPath) { return path.join(this.distDir, distPath(srcPath)); }
  isFileSupported(filePath) { return SUPPORTED.includes(path.extname(filePath)) && !filePath.endsWith('.d.ts'); }
  getPackageJsonProps() { return { main: 'dist/{main}.js', types: '{main}.ts' }; }
  transpileFile(content, options) {
    if (!this.isFileSupported(options.filePath)) return null;
    const out = ts.transpileModule(content, { compilerOptions: { ...this.compilerOptions, sourceMap: false }, fileName: options.filePath });
    return [{ outputText: out.outputText, outputPath: distPath(options.filePath) }];
  }
  compileDir(dir) {
    const errors = [];
    for (const rel of walk(dir, '', [])) {
      const src = path.join(dir, rel);
      const dest = path.join(dir, this.distDir, distPath(rel));
      fs.mkdirSync(path.dirname(dest), { recursive: true });
      if (!this.isFileSupported(rel)) {
        fs.copyFileSync(src, dest);
        continue;
      }
      try {
        const out = ts.transpileModule(fs.readFileSync(src, 'utf8'), { compilerOptions: { ...this.compilerOptions, sourceMap: false }, fileName: rel, reportDiagnostics: true });
        for (const d of out.diagnostics || []) errors.push(new Error(`${rel}: ${ts.flattenDiagnosticMessageText(d.messageText, '\n')}`));
        fs.writeFileSync(dest, out.outputText);
      } catch (err) {
        errors.push(err);
      }
    }
    return errors;
  }
  async build(context) {
    const capsules = context.capsuleNetwork.seedersCapsules;
    const componentsResults = [];
    for (const capsule of capsules) {
      const startTime = Date.now();
      componentsResults.push({ component: capsule.component, errors: this.compileDir(capsule.path), startTime, endTime: Date.now() });
    }
    return { artifacts: [{ generatedBy: this.id, name: 'dist', globPatterns: [`${this.distDir}/**`] }], componentsResults };
  }
}

const TypescriptCompiler = {
  from: (options) => () => new TypescriptCompilerInstance(options),
  create: (options) => new TypescriptCompilerInstance(options),
};

// a build task is an env handler object: `{ name, handler: context => task }`
const TypescriptTask = {
  from: (options) => {
    const name = (options && options.name) || 'TypescriptCompile';
    const handler = () => {
      const compiler = new TypescriptCompilerInstance(options);
      return {
        aspectId: 'teambit.compilation/compiler',
        name,
        description: 'compile components with TypeScript',
        execute: (context) => compiler.build(context),
      };
    };
    return { name, handler };
  },
};

// the type directories an env passes its compiler (`types: resolveTypes(__dirname, ['./types'])`)
const resolveTypes = (dir, paths) => paths.map((p) => path.resolve(dir, p));

module.exports = { TypescriptCompiler, TypescriptTask, resolveTypes };
"#;

const MOCHA_TESTER_JS: &str = r#"'use strict';
// An offline stand-in for @teambit/defender.mocha-tester (bitx's e2e cases): runs spec files with Mocha through
// @babel/register and the env's Babel options.
const fs = require('fs');
const path = require('path');

const SPEC = /\.(spec|test)\.(ts|tsx|js|jsx|mjs|cjs)$/;
const SKIPPED_DIRS = new Set(['node_modules', 'dist', 'artifacts', '.git']);

function specFiles(dir, out = []) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) {
      if (!SKIPPED_DIRS.has(e.name)) specFiles(p, out);
    } else if (SPEC.test(e.name)) out.push(p);
  }
  return out;
}

let registered = false;
function register(options) {
  if (registered) return;
  registered = true;
  const babel = (options && options.babelTransformOptions) || {};
  require('@babel/register')({ ...babel, extensions: ['.ts', '.tsx', '.js', '.jsx', '.mjs', '.cjs'], cache: false });
}

/** run `files` in one Mocha instance: { failures, error } */
function runMocha(files, options) {
  return new Promise((resolve) => {
    try {
      register(options);
      const Mocha = require('mocha');
      const mocha = new Mocha({ reporter: 'spec', ...((options && options.mochaOptions) || {}) });
      for (const f of files) {
        delete require.cache[require.resolve(f)];
        mocha.addFile(f);
      }
      mocha.run((failures) => resolve({ failures }));
    } catch (error) {
      console.log(error && error.stack ? error.stack : String(error));
      resolve({ failures: 1, error });
    }
  });
}

class MochaTesterInstance {
  constructor(options) {
    this.id = 'teambit.defender/mocha-tester';
    this.displayName = 'Mocha';
    this.options = options || {};
  }
  version() { return require('mocha/package.json').version; }
  displayConfig() { return JSON.stringify(this.options, null, 2); }
  async test(context) {
    const files = [];
    for (const [, specs] of (context.specFiles && context.specFiles.toArray ? context.specFiles.toArray() : [])) {
      for (const s of specs) files.push(s.path);
    }
    const { failures } = files.length ? await runMocha(files, this.options) : { failures: 0 };
    return { components: [], errors: failures ? [new Error(`${failures} failing`)] : [] };
  }
}

const MochaTester = {
  from: (options) => () => new MochaTesterInstance(options),
};

// a build task is an env handler object: `{ name, handler: context => task }`
const MochaTask = {
  from: (options) => ({
    name: (options && options.name) || 'MochaTest',
    handler: () => mochaTask(options),
  }),
};

function mochaTask(options) {
  return {
    aspectId: 'teambit.defender/tester',
    name: (options && options.name) || 'MochaTest',
    description: 'testing components using Mocha',
    async execute(context) {
      const componentsResults = [];
      for (const capsule of context.capsuleNetwork.seedersCapsules) {
        const files = specFiles(capsule.path);
        const startTime = Date.now();
        const { failures, error } = files.length ? await runMocha(files, options) : { failures: 0 };
        const errors = error ? [error] : failures ? [new Error(`${failures} failing`)] : [];
        componentsResults.push({ component: capsule.component, errors, startTime, endTime: Date.now() });
      }
      return { artifacts: [], componentsResults };
    },
  };
}

module.exports = { MochaTester, MochaTask };
"#;

const REACT_ENV_JS: &str = r#"'use strict';
// An offline stand-in for @teambit/react.react-env (bitx's e2e cases): an env class to extend.
const { TypescriptCompiler } = require('@teambit/typescript.typescript-compiler');

class ReactEnv {
  constructor() {
    this.name = 'react-env';
    this.icon = 'https://static.bit.dev/extensions-icons/react.svg';
  }

  compiler() {
    return TypescriptCompiler.from({
      tsconfig: require.resolve('./config/tsconfig.json'),
    });
  }
}

// the Jest config an env spreads into its own (`const { jestConfig } = require('@teambit/react.react-env')`)
const jestConfig = require('./jest/jest.config');

module.exports = { ReactEnv, jestConfig };
"#;

const REACT_TSCONFIG: &str = r#"{
  "compilerOptions": {
    "lib": ["es2019", "DOM", "ES6", "DOM.Iterable"],
    "target": "es2015",
    "module": "commonjs",
    "jsx": "react",
    "declaration": true,
    "sourceMap": true,
    "experimentalDecorators": true,
    "skipLibCheck": true,
    "moduleResolution": "node",
    "esModuleInterop": true,
    "resolveJsonModule": true,
    "allowJs": true,
    "outDir": "dist"
  },
  "exclude": ["artifacts", "public", "dist", "node_modules", "package.json"]
}
"#;

const JEST_CONFIG_JS: &str = r#"'use strict';
// An offline stand-in for @teambit/react.react-env's Jest config (bitx's e2e cases): TS and JS through TypeScript.
module.exports = {
  testEnvironment: 'node',
  transform: { '^.+\\.[cm]?[jt]sx?$': require.resolve('./transform.js') },
  moduleFileExtensions: ['ts', 'tsx', 'js', 'jsx', 'mjs', 'cjs', 'json'],
};
"#;

const JEST_TRANSFORM_JS: &str = r#"'use strict';
// Jest's transform for the stand-in react env: TypeScript's transpileModule to CommonJS.
const ts = require('typescript');

module.exports = {
  process(src, filename) {
    const out = ts.transpileModule(src, {
      fileName: filename,
      compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2019, jsx: ts.JsxEmit.React, esModuleInterop: true, allowJs: true },
    });
    return { code: out.outputText };
  },
};
"#;

const NODE_ENV_JS: &str = r#"'use strict';
// An offline stand-in for @teambit/node.node (bitx's e2e cases): an env class to extend.
const { TypescriptCompiler } = require('@teambit/typescript.typescript-compiler');

class NodeEnv {
  constructor() {
    this.name = 'node';
    this.icon = 'https://static.bit.dev/extensions-icons/nodejs.svg';
  }

  compiler() {
    return TypescriptCompiler.from({
      tsconfig: require.resolve('./config/tsconfig.json'),
    });
  }
}

module.exports = { NodeEnv };
"#;

const NODE_TSCONFIG: &str = r#"{
  "compilerOptions": {
    "lib": ["es2019"],
    "target": "es2019",
    "module": "commonjs",
    "declaration": true,
    "sourceMap": true,
    "skipLibCheck": true,
    "moduleResolution": "node",
    "esModuleInterop": true,
    "resolveJsonModule": true,
    "allowJs": true,
    "outDir": "dist"
  },
  "exclude": ["artifacts", "public", "dist", "node_modules", "package.json"]
}
"#;

const MDX_ENV_JS: &str = r#"'use strict';
// An offline stand-in for @teambit/mdx.mdx-env (bitx's e2e cases): an env class to extend.
const { MDXMultiCompiler } = require('@teambit/mdx.compilers.mdx-multi-compiler');

class MdxEnv {
  constructor() {
    this.name = 'mdx';
    this.icon = 'https://static.bit.dev/extensions-icons/mdx-icon-small.svg';
  }

  compiler() {
    return MDXMultiCompiler.from({});
  }
}

module.exports = { MdxEnv };
"#;

const MDX_MULTI_COMPILER_JS: &str = r#"'use strict';
// An offline stand-in for @teambit/mdx.compilers.mdx-multi-compiler (bitx's e2e cases): MDX files through the MDX
// compiler, the rest through Babel with ./config/babel.config.js.
const path = require('path');
const { MDXCompiler } = require('@teambit/mdx.compilers.mdx-compiler');
const { BabelCompiler } = require('@teambit/compilation.babel-compiler');

const babelConfig = path.join(__dirname, 'config', 'babel.config.js');

class MDXMultiCompilerInstance {
  constructor(options) {
    this.id = 'teambit.mdx/compilers/mdx-multi-compiler';
    this.displayName = 'MDX';
    this.distDir = 'dist';
    this.mdx = MDXCompiler.create(options || {});
    this.babel = BabelCompiler.create({ babelConfig });
  }
  isFileSupported(filePath) { return this.mdx.isFileSupported(filePath) || this.babel.isFileSupported(filePath); }
  transpileFile(content, options) {
    if (this.mdx.isFileSupported(options.filePath)) return this.mdx.transpileFile(content, options);
    return this.babel.transpileFile(content, options);
  }
}

const MDXMultiCompiler = {
  from: (options) => () => new MDXMultiCompilerInstance(options),
  create: (options) => new MDXMultiCompilerInstance(options),
};

module.exports = { MDXMultiCompiler };
"#;

const MDX_BABEL_CONFIG_JS: &str = r#"'use strict';
// The stand-in MDX multi-compiler's Babel config: TypeScript and JSX to CommonJS.
module.exports = {
  presets: [require.resolve('@babel/preset-typescript'), require.resolve('@babel/preset-react')],
  plugins: [require.resolve('@babel/plugin-transform-modules-commonjs')],
};
"#;

const MDX_COMPILER_JS: &str = r#"'use strict';
// An offline stand-in for @teambit/mdx.compilers.mdx-compiler (bitx's e2e cases): an .mdx / .md file as a module
// whose default export renders its text.
const IGNORED = /\.docs\./;

class MDXCompilerInstance {
  constructor(options) {
    this.id = 'teambit.mdx/compilers/mdx-compiler';
    this.displayName = 'MDX';
    this.distDir = 'dist';
    this.options = options || {};
  }
  isFileSupported(filePath) { return /\.(mdx|md)$/.test(filePath) && !IGNORED.test(filePath); }
  transpileFile(content, options) {
    if (!this.isFileSupported(options.filePath)) return null;
    const outputText = `'use strict';\nfunction MDXContent() { return ${JSON.stringify(content)}; }\nmodule.exports = { default: MDXContent };\n`;
    return [{ outputText, outputPath: `${options.filePath}.js` }];
  }
}

const MDXCompiler = {
  from: (options) => () => new MDXCompilerInstance(options),
  create: (options) => new MDXCompilerInstance(options),
};

module.exports = { MDXCompiler };
"#;

const BABEL_COMPILER_JS: &str = r#"'use strict';
// An offline stand-in for @teambit/compilation.babel-compiler (bitx's e2e cases): @babel/core with the given config.
const babel = require('@babel/core');

const SUPPORTED = /\.(ts|tsx|js|jsx|mjs|cjs)$/;

class BabelCompilerInstance {
  constructor(options) {
    this.id = 'teambit.compilation/babel';
    this.displayName = 'Babel';
    this.distDir = 'dist';
    this.options = options || {};
  }
  isFileSupported(filePath) { return SUPPORTED.test(filePath) && !filePath.endsWith('.d.ts'); }
  transpileFile(content, options) {
    if (!this.isFileSupported(options.filePath)) return null;
    const out = babel.transformSync(content, { filename: options.filePath, cwd: options.componentDir, configFile: this.options.babelConfig, babelrc: false });
    if (!out || out.code == null) return null;
    return [{ outputText: out.code, outputPath: options.filePath.replace(SUPPORTED, '.js') }];
  }
}

const BabelCompiler = {
  from: (options) => () => new BabelCompilerInstance(options),
  create: (options) => new BabelCompilerInstance(options),
};

module.exports = { BabelCompiler };
"#;

const JEST_TESTER_JS: &str = r#"'use strict';
// An offline stand-in for @teambit/defender.jest-tester (bitx's e2e cases): runs Jest with the env's config on spec
// files - the component's `*.spec.*` / `*.test.*`, or what the env's `resolveSpecPaths(component, context)` gives.
const path = require('path');

const DEFAULT_SPECS = ['**/*.spec.+(js|ts|jsx|tsx|mjs|cjs)', '**/*.test.+(js|ts|jsx|tsx|mjs|cjs)'];

/** one Jest run: the env's config over the given root and spec globs; Jest prints its own report */
async function runJest(configPath, rootDir, testMatch) {
  const envConfig = require(configPath);
  const { runCLI } = require('jest');
  const config = {
    ...envConfig,
    rootDir,
    roots: [rootDir],
    testMatch,
    testPathIgnorePatterns: ['/node_modules/', '/dist/'],
  };
  const { results } = await runCLI({ config: JSON.stringify(config), ci: true, watchman: false, passWithNoTests: true, verbose: true }, [rootDir]);
  return results;
}

class JestTesterInstance {
  constructor(options) {
    this.id = 'teambit.defender/jest-tester';
    this.displayName = 'Jest';
    this.options = options || {};
  }
  version() { return require('jest/package.json').version; }
  displayConfig() { return JSON.stringify(this.options, null, 2); }

  /** the spec globs of a component in `dir` */
  specsOf(component, dir) {
    if (!this.options.resolveSpecPaths) return DEFAULT_SPECS.map((p) => path.join(dir, p));
    // the tester context a spec resolver reads: the component's dir by its patterns entry
    const context = { patterns: { get: (c) => [c, { componentDir: dir }] } };
    return [].concat(this.options.resolveSpecPaths(component, context) || []);
  }

  /** a Jest run per component dir: { errors } */
  async testDirs(entries) {
    const errors = [];
    for (const { component, dir } of entries) {
      try {
        const results = await runJest(this.options.config, dir, this.specsOf(component, dir));
        if (!results.success) errors.push(new Error(`${results.numFailedTests} failing, ${results.numRuntimeErrorTestSuites} suites failed to run`));
      } catch (err) {
        console.error(err && err.stack ? err.stack : String(err));
        errors.push(err);
      }
    }
    return { errors };
  }

  async test(context) {
    const entries = [];
    for (const [component, specs] of (context.specFiles && context.specFiles.toArray ? context.specFiles.toArray() : [])) {
      const first = specs[0];
      if (first) entries.push({ component, dir: path.dirname(first.path) });
    }
    const { errors } = await this.testDirs(entries);
    return { components: [], errors };
  }
}

const JestTester = {
  from: (options) => () => new JestTesterInstance(options),
};

/** a build task running `testers` (tester instances) on each capsule, one after another */
function testerTask(name, testers) {
  return {
    aspectId: 'teambit.defender/tester',
    name,
    description: 'testing components using Jest',
    async execute(context) {
      const componentsResults = [];
      for (const capsule of context.capsuleNetwork.seedersCapsules) {
        const startTime = Date.now();
        const errors = [];
        for (const tester of testers) {
          const r = await tester.testDirs([{ component: capsule.component, dir: capsule.path }]);
          errors.push(...r.errors);
        }
        componentsResults.push({ component: capsule.component, errors, startTime, endTime: Date.now() });
      }
      return { artifacts: [], componentsResults };
    },
  };
}

// a build task is an env handler object: `{ name, handler: context => task }`
const JestTask = {
  from: (options) => {
    const name = (options && options.name) || 'JestTest';
    return { name, handler: () => testerTask(name, [new JestTesterInstance(options)]) };
  },
};

module.exports = { JestTester, JestTask, testerTask };
"#;

const MULTI_TESTER_JS: &str = r#"'use strict';
// An offline stand-in for @teambit/defender.testers.multi-tester (bitx's e2e cases): several testers (env handlers
// of the stand-in Jest tester), run one after another.
const { testerTask } = require('@teambit/defender.jest-tester');

class MultiTesterInstance {
  constructor(testers) {
    this.id = 'teambit.defender/testers/multi-tester';
    this.displayName = 'MultiTester';
    this.testers = testers;
  }
  async test(context) {
    const errors = [];
    for (const tester of this.testers) {
      const r = await tester.test(context);
      errors.push(...(r.errors || []));
    }
    return { components: [], errors };
  }
}

const MultiTester = {
  fromTesterHandlers: ({ testers }) => (context) => new MultiTesterInstance(testers.map((handler) => handler(context))),
};

// a build task is an env handler object: `{ name, handler: context => task }`
const MultiTesterTask = {
  fromTesterHandlers: ({ testers, name = 'MultiTester' }) => ({
    name,
    handler: (context) => testerTask(name, testers.map((handler) => handler(context))),
  }),
};

module.exports = { MultiTester, MultiTesterTask };
"#;
