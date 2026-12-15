//! Compiling with an env's own compiler, whatever it is (`compiler()` returning a Vue, Angular or framework compiler
//! bitx has no native counterpart for): the env's compiler instance runs on the component, as legacy's
//! ComponentCompiler runs it - `transpileFile` per supported file (unsupported files copied when the compiler copies
//! them), `transpileComponent` writing into the component's package. An env whose compiler can't be created fails the
//! compile with its error; it is never skipped as an env with no compiler.
//!
//! The envs are plain-JS workspace components (their own env the core empty-env), with stand-in compilers.

use crate::common;

use common::*;
use std::process::Command;

const EMPTY_ENV: &str = "teambit.harmony/empty-env";

/// A plain-JS env `name` (`<name>/<name>.bit-env.js` = `env_js`, plus `extra` files), and comp1 on it: an index.js
/// and the files in `comp_files`.
fn env_and_component(
    name: &str,
    env_js: &str,
    extra: &[(&str, &str)],
    comp_files: &[(&str, &str)],
) -> Helper {
    let h = Helper::new();
    // (no `"type": "module"` package.json: the envs and components here are CommonJS)
    h.remove("package.json");
    h.write(&format!("{name}/{name}.bit-env.js"), env_js);
    h.write(
        &format!("{name}/index.js"),
        &format!("module.exports = require('./{name}.bit-env');\n"),
    );
    for (f, s) in extra {
        h.write(&format!("{name}/{f}"), s);
    }
    h.bit(&format!("add {name}"));
    h.bit(&format!("envs set {name} {EMPTY_ENV}"));
    for (f, s) in comp_files {
        h.write(&format!("comp1/{f}"), s);
    }
    h.bit("add comp1");
    h.bit(&format!("envs set comp1 my-scope/{name}"));
    h
}

/// A compiler like VueCompiler's: transpileFile for `.tpl` files, the rest copied.
const PER_FILE_ENV: &str = r#"const path = require('path');
class TemplateCompiler {
  constructor(context) {
    this.envId = context.envId;
    this.shouldCopyNonSupportedFiles = true;
    this.distDir = 'dist';
  }
  isFileSupported(filePath) { return filePath.endsWith('.tpl'); }
  getDistPathBySrcPath(srcPath) { return path.join('dist', srcPath.replace(/\.tpl$/, '.js')); }
  async transpileFile(content, { filePath, componentDir }) {
    const text = `module.exports = ${JSON.stringify(content.trim().toUpperCase())};\n// ${this.envId.toStringWithoutVersion()} ${path.isAbsolute(componentDir)}\n`;
    return [{ outputPath: filePath.replace(/\.tpl$/, '.js'), outputText: text }];
  }
}
class TemplateEnv {
  constructor() { this.name = 'tpl-env'; }
  compiler() {
    return (context) => new TemplateCompiler(context);
  }
}
module.exports.default = new TemplateEnv();
"#;

#[test]
fn an_env_s_own_per_file_compiler_compiles_the_component() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = env_and_component(
        "tpl-env",
        PER_FILE_ENV,
        &[],
        &[
            ("index.js", "module.exports = require('./greeting');\n"),
            ("greeting.tpl", "hello\n"),
            ("notes.txt", "kept\n"),
        ],
    );
    let out = h.bit("compile");
    assert!(!out.contains("comp1 ... not compiled"), "{out}");
    let dist = "node_modules/@my-scope/comp1/dist";
    assert_eq!(
        h.read(&format!("{dist}/greeting.js")),
        "module.exports = \"HELLO\";\n// my-scope/tpl-env true\n"
    );
    // unsupported files copied as they are, a transpiled one not
    assert_eq!(
        h.read(&format!("{dist}/index.js")),
        "module.exports = require('./greeting');\n"
    );
    assert_eq!(h.read(&format!("{dist}/notes.txt")), "kept\n");
    assert!(!h.path(&format!("{dist}/greeting.tpl")).exists());
    // and the next compile has nothing to do
    let again = h.bit("compile");
    assert!(
        again.contains("1 up to date") || again.contains("up to date"),
        "{again}"
    );
    assert_eq!(
        h.read(&format!("{dist}/greeting.js")),
        "module.exports = \"HELLO\";\n// my-scope/tpl-env true\n"
    );
}

/// A compiler like Angular's: transpileComponent only, writing into the package itself, asking Bit's workspace for
/// its path and reading the component's files.
const WHOLE_COMPONENT_ENV: &str = r#"const fs = require('fs');
const path = require('path');
class BundleCompiler {
  constructor(context) {
    this.envId = context.envId;
    this.workspace = context.getAspect('teambit.workspace/workspace');
    this.apps = context.getAspect('teambit.harmony/application');
    this.shouldCopyNonSupportedFiles = false;
  }
  isFileSupported(filePath) { return filePath.endsWith('.js'); }
  getDistPathBySrcPath(srcPath) { return srcPath; }
  async transpileComponent({ component, componentDir, outputDir }) {
    const dist = path.join(outputDir, 'dist');
    fs.mkdirSync(dist, { recursive: true });
    const files = component.filesystem.byGlob(['*.js']).map((f) => f.relative).sort();
    const data = {
      id: component.id.toStringWithoutVersion(),
      files,
      env: this.envId.toStringWithoutVersion(),
      inWorkspace: componentDir.startsWith(this.workspace.path),
      isApp: !!this.apps.listAppsById(component.id),
    };
    fs.writeFileSync(path.join(dist, 'bundle.js'), `module.exports = ${JSON.stringify(data)};\n`);
  }
}
class BundleEnv {
  constructor() { this.name = 'bundle-env'; }
  compiler() {
    return (context) => new BundleCompiler(context);
  }
}
module.exports.default = new BundleEnv();
"#;

#[test]
fn an_env_s_own_whole_component_compiler_writes_the_dist() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = env_and_component(
        "bundle-env",
        WHOLE_COMPONENT_ENV,
        &[],
        &[
            ("index.js", "module.exports = 1;\n"),
            ("util.js", "module.exports = 2;\n"),
            ("readme.md", "# comp1\n"),
        ],
    );
    h.bit("compile");
    let dist = h.path("node_modules/@my-scope/comp1/dist");
    let mut files: Vec<String> = std::fs::read_dir(&dist)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    files.sort();
    // what the compiler wrote, and nothing copied (it doesn't copy unsupported files)
    assert_eq!(files, ["bundle.js"]);
    let out = Command::new("node")
        .args([
            "-e",
            &format!(
                "console.log(JSON.stringify(require({:?})))",
                dist.join("bundle.js")
            ),
        ])
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
    assert_eq!(
        v,
        json!({ "id": "my-scope/comp1", "files": ["index.js", "util.js"], "env": "my-scope/bundle-env", "inWorkspace": true, "isApp": false })
    );
}

/// A compiler like the VS Code extension env's EsbuildCompiler: its dist dir is `out` (getDistDir), where
/// transpileComponent bundles the component, and it copies the unsupported files there too.
const OUT_DIR_ENV: &str = r#"const fs = require('fs');
const path = require('path');
class OutCompiler {
  constructor() {
    this.distDir = 'out';
    this.shouldCopyNonSupportedFiles = true;
  }
  getDistDir() { return this.distDir; }
  isFileSupported(filePath) { return filePath.endsWith('.js'); }
  getDistPathBySrcPath(srcPath) { return path.join(this.distDir, 'extension.js'); }
  async transpileComponent({ component, outputDir }) {
    const out = path.join(outputDir, this.distDir);
    fs.mkdirSync(out, { recursive: true });
    const files = component.filesystem.byGlob(['*.js']).map((f) => f.relative).sort();
    fs.writeFileSync(path.join(out, 'extension.js'), `module.exports = ${JSON.stringify(files)};\n`);
  }
}
class OutEnv {
  constructor() { this.name = 'out-env'; }
  compiler() { return new OutCompiler(); }
  getPackageJsonProps() { return { main: 'out/extension.js' }; }
}
module.exports.default = new OutEnv();
"#;

#[test]
fn an_env_compiler_with_its_own_dist_dir_compiles_into_it() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = env_and_component(
        "out-env",
        OUT_DIR_ENV,
        &[],
        &[
            ("index.js", "module.exports = 1;\n"),
            ("readme.md", "# comp1\n"),
        ],
    );
    h.bit("compile");
    let pkg = h.path("node_modules/@my-scope/comp1");
    let mut files: Vec<String> = std::fs::read_dir(pkg.join("out"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    files.sort();
    // the bundle, and the unsupported file copied beside it (legacy's ComponentCompiler, into getDistDir())
    assert_eq!(files, ["extension.js", "readme.md"]);
    assert_eq!(
        std::fs::read_to_string(pkg.join("out/extension.js")).unwrap(),
        "module.exports = [\"index.js\"];\n"
    );
    assert!(
        !pkg.join("dist").exists(),
        "a dist the compiler never writes"
    );
    // up to date the second time, and a change compiles again into out
    assert!(h.bit("compile").contains("up to date"));
    h.write("comp1/util.js", "module.exports = 2;\n");
    h.bit("compile");
    assert_eq!(
        std::fs::read_to_string(pkg.join("out/extension.js")).unwrap(),
        "module.exports = [\"index.js\",\"util.js\"];\n"
    );
    // compiled: status has no MissingDists for a package whose output is `out` (its main, from the env's package.json
    // props once linked with the env set), not `dist`
    h.bit("link");
    assert!(h
        .read("node_modules/@my-scope/comp1/package.json")
        .contains("\"main\": \"out/extension.js\""));
    let s = h.status();
    assert!(!s.to_string().contains("MissingDists"), "{s}");
    // its output removed: still no MissingDists - legacy reports it only for an env with getCompiler(), and this
    // harmony-style env has compiler() (compiler.main.runtime addMissingDistsIssue)
    h.remove("node_modules/@my-scope/comp1/out");
    let s = h.status();
    assert!(!s.to_string().contains("MissingDists"), "{s}");
}

/// An env compiler whose dist dir isn't a directory inside the package (`../out`), in an env bitx can't read (its
/// compiler() inherited from a file of its own): the compile fails with why, the component isn't skipped as having no
/// compiler.
#[test]
fn an_env_compiler_with_a_dist_dir_outside_the_package_is_an_error_not_a_skip() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let base = OUT_DIR_ENV
        .replace("this.distDir = 'out';", "this.distDir = '../out';")
        .replace("class OutEnv {", "class BaseEnv {")
        .replace(
            "module.exports.default = new OutEnv();",
            "module.exports = { BaseEnv };",
        );
    let env = "const { BaseEnv } = require('./base-env');\nclass DerivedEnv extends BaseEnv {}\nmodule.exports.default = new DerivedEnv();\n";
    let h = env_and_component(
        "escape-env",
        env,
        &[("base-env.js", &base)],
        &[("index.js", "module.exports = 1;\n")],
    );
    let r = h.run("compile");
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out
            .contains("not a directory inside the component's package"),
        "{}",
        r.out
    );
    assert!(!r.out.contains("comp1 ... not compiled"), "{}", r.out);
}

/// An env inheriting its compiler() from a base class in a file of its own (`require('./base-env')`), which reading the
/// env file doesn't follow: the env is asked whether it has a compiler.
#[test]
fn an_inherited_compiler_bitx_can_t_trace_is_still_run() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let base = PER_FILE_ENV
        .replace("class TemplateEnv {", "class BaseEnv {")
        .replace(
            "module.exports.default = new TemplateEnv();",
            "module.exports = { BaseEnv };",
        );
    let env = "const { BaseEnv } = require('./base-env');\nclass DerivedEnv extends BaseEnv {\n  constructor() {\n    super();\n    this.name = 'derived-env';\n  }\n}\nmodule.exports.default = new DerivedEnv();\n";
    let h = env_and_component(
        "derived-env",
        env,
        &[("base-env.js", &base)],
        &[
            ("index.js", "module.exports = require('./greeting');\n"),
            ("greeting.tpl", "hi\n"),
        ],
    );
    let out = h.bit("compile");
    assert!(!out.contains("comp1 ... not compiled"), "{out}");
    assert_eq!(
        h.read("node_modules/@my-scope/comp1/dist/greeting.js"),
        "module.exports = \"HI\";\n// my-scope/derived-env true\n"
    );
}

/// An env whose compiler can't be created: the compile fails with its error, the component isn't skipped as having no
/// compiler.
#[test]
fn an_env_compiler_that_fails_is_an_error_not_a_skip() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let env = "class BrokenEnv {\n  compiler() {\n    return () => { throw new Error('the stand-in compiler is broken'); };\n  }\n}\nmodule.exports.default = new BrokenEnv();\n";
    let h = env_and_component(
        "broken-env",
        env,
        &[],
        &[("index.js", "module.exports = 1;\n")],
    );
    let r = h.run("compile");
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains("the stand-in compiler is broken"),
        "{}",
        r.out
    );
    assert!(!r.out.contains("comp1 ... not compiled"), "{}", r.out);
}

/// A per-file compiler whose transpileFile runs `body` (on `.tpl` files)
fn compiler_env(body: &str) -> String {
    format!(
        "class C {{\n  constructor() {{ this.shouldCopyNonSupportedFiles = true; this.distDir = 'dist'; }}\n  isFileSupported(p) {{ return p.endsWith('.tpl'); }}\n  getDistPathBySrcPath(p) {{ return 'dist/' + p.replace(/\\.tpl$/, '.js'); }}\n  async transpileFile(content, {{ filePath }}) {{\n    {body}\n    return [{{ outputPath: filePath.replace(/\\.tpl$/, '.js'), outputText: 'module.exports = 1;\\n' }}];\n  }}\n}}\nclass E {{\n  compiler() {{ return () => new C(); }}\n}}\nmodule.exports.default = new E();\n"
    )
}

/// An env compiler stuck in a loop: its host is stopped once silent for the limit, and the compile fails naming the
/// env and the request - it used to wait forever (install's compile step with it)
#[test]
fn an_env_compiler_that_never_returns_is_stopped() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = env_and_component(
        "stuck-env",
        &compiler_env("for (;;) {}"),
        &[],
        &[("index.js", "module.exports = 1;\n"), ("a.tpl", "x\n")],
    );
    let started = std::time::Instant::now();
    let r = h.run_with("compile", &[("BITX_ENV_HOST_TIMEOUT", "3")]);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(90),
        "{:?}",
        started.elapsed()
    );
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains("my-scope/stuck-env")
            && r.out.contains("env-compile")
            && r.out.contains("BITX_ENV_HOST_TIMEOUT"),
        "{}",
        r.out
    );
}

/// An env compiler that takes longer than the limit while its process stays responsive (awaiting its own work) is
/// waited for: the limit is on silence, not on how long a request takes
#[test]
fn a_slow_but_responsive_env_compiler_is_waited_for() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = env_and_component(
        "slow-env",
        &compiler_env("await new Promise((r) => setTimeout(r, 15000));"),
        &[],
        &[("index.js", "module.exports = 1;\n"), ("a.tpl", "x\n")],
    );
    // (a limit well above a loaded machine's pauses, a wait three times as long)
    let r = h.run_with("compile", &[("BITX_ENV_HOST_TIMEOUT", "5")]);
    assert!(r.ok, "{}", r.out);
    assert_eq!(
        h.read("node_modules/@my-scope/comp1/dist/a.js"),
        "module.exports = 1;\n"
    );
}

/// An env extending another workspace env that has to be compiled first (TypeScript, its env file only in its dist):
/// one compile compiles the base env before the env is loaded, and the components on it, in the same run - a fresh
/// clone or install leaves nothing for a second compile.
#[test]
fn an_env_extending_a_workspace_env_compiles_everything_in_one_pass() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = Helper::new();
    h.remove("package.json");
    let base = PER_FILE_ENV
        .replace("const path = require('path');", "import * as path from 'path';")
        .replace("class TemplateCompiler {", "class TemplateCompiler {\n  envId: any; shouldCopyNonSupportedFiles: boolean; distDir: string;")
        .replace("constructor(context) {", "constructor(context: any) {")
        .replace("isFileSupported(filePath)", "isFileSupported(filePath: string)")
        .replace("getDistPathBySrcPath(srcPath)", "getDistPathBySrcPath(srcPath: string)")
        .replace("async transpileFile(content, { filePath, componentDir })", "async transpileFile(content: string, { filePath, componentDir }: any)")
        .replace("class TemplateEnv {\n  constructor() { this.name = 'tpl-env'; }", "export class BaseEnv {\n  name = 'base-env';")
        .replace("return (context) => new TemplateCompiler(context);", "return (context: any) => new TemplateCompiler(context);")
        .replace("module.exports.default = new TemplateEnv();\n", "export default new BaseEnv();\n");
    h.write("base-env/base-env.bit-env.ts", &base);
    h.write(
        "base-env/index.ts",
        "export { BaseEnv } from './base-env.bit-env';\n",
    );
    h.bit("add base-env");
    h.bit("envs set base-env teambit.harmony/node");
    h.write(
        "derived-env/derived-env.bit-env.js",
        "const { BaseEnv } = require('@my-scope/base-env');\nclass DerivedEnv extends BaseEnv {\n  constructor() {\n    super();\n    this.name = 'derived-env';\n  }\n}\nmodule.exports.default = new DerivedEnv();\n",
    );
    h.write(
        "derived-env/index.js",
        "module.exports = require('./derived-env.bit-env');\n",
    );
    h.bit("add derived-env");
    h.bit(&format!("envs set derived-env {EMPTY_ENV}"));
    h.write(
        "comp1/index.js",
        "module.exports = require('./greeting');\n",
    );
    h.write("comp1/greeting.tpl", "hi\n");
    h.bit("add comp1");
    h.bit("envs set comp1 my-scope/derived-env");
    let out = h.bit("compile");
    assert!(
        !out.contains("comp1 ... not compiled") && !out.contains("failed"),
        "{out}"
    );
    assert!(
        h.path("node_modules/@my-scope/base-env/dist/base-env.bit-env.js")
            .is_file(),
        "{out}"
    );
    assert_eq!(
        h.read("node_modules/@my-scope/comp1/dist/greeting.js"),
        "module.exports = \"HI\";\n// my-scope/derived-env true\n"
    );
    // nothing left for a second compile
    let again = h.bit("compile");
    assert!(again.contains("compiled 0"), "{again}");
}
