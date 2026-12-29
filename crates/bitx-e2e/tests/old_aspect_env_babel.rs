//! An old aspect env (a `*.main.runtime.js` provider, from before env classes) as many teams' envs were published:
//! `react.compose([react.overrideCompiler(babelCompiler), react.overrideCompilerTasks([babelCompiler.createTask()])])`,
//! with `babelCompiler = babel.createCompiler({ babelTransformOptions: require('./babel.config.json') })`.
//!
//! - Bit 2.2.164's BabelCompiler has no `createTask`: the provider threw, the env never loaded, and its components fell
//!   back to teambit.harmony/node (compiled as Node TypeScript, their tasks failing for it). bitx gives the compiler
//!   the method back (CompilerMain's `createTask(name, compiler)`), so they build with their own env's Babel.
//! - The config names its plugins and presets, which Babel resolves from the workspace root for an options object.
//!   They are the env's own dependencies: in the env's package (beside it in pnpm's store), or in pnpm's hidden hoist
//!   (`node_modules/.pnpm/node_modules`), not at the root. bitx resolves a name that doesn't resolve from the root
//!   from there.
//!
//! The env's plugin and preset each mark the output they compile.

use crate::common;
use crate::harmony_helpers;

use common::*;
use harmony_helpers::*;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

/// The env's aspect (`id`: its component id).
fn aspect(id: &str) -> String {
    format!("\"use strict\";\nObject.defineProperty(exports, \"__esModule\", {{ value: true }});\nconst {{ Aspect }} = require(\"@teambit/harmony\");\nexports.OldReactEnvAspect = Aspect.create({{ id: \"{id}\" }});\n")
}

const INDEX: &str = r#""use strict";
Object.defineProperty(exports, "__esModule", { value: true });
const { OldReactEnvAspect } = require("./old-react-env.aspect");
exports.OldReactEnvAspect = OldReactEnvAspect;
exports.default = OldReactEnvAspect;
"#;

/// The provider, as Babel compiled it when the env was published.
const MAIN_RUNTIME: &str = r#""use strict";
Object.defineProperty(exports, "__esModule", { value: true });
exports.OldReactEnvMain = void 0;
const { MainRuntime } = require("@teambit/cli");
const { EnvsAspect } = require("@teambit/envs");
const { ReactAspect } = require("@teambit/react");
const { BabelAspect } = require("@teambit/babel");
const { OldReactEnvAspect } = require("./old-react-env.aspect");
const babelConfig = require("./babel.config.json");
class OldReactEnvMain {
  static async provider([react, envs, babel]) {
    const babelCompiler = babel.createCompiler({
      babelTransformOptions: babelConfig
    });
    const reactExtension = react.compose([react.overrideCompiler(babelCompiler), react.overrideCompilerTasks([babelCompiler.createTask()])]);
    envs.registerEnv(reactExtension);
    return new OldReactEnvMain();
  }
}
exports.OldReactEnvMain = OldReactEnvMain;
OldReactEnvMain.dependencies = [ReactAspect, EnvsAspect, BabelAspect];
OldReactEnvMain.runtime = MainRuntime;
OldReactEnvAspect.addRuntime(OldReactEnvMain);
"#;

/// Its plugin a dependency of the env (`module:` and the full name), its preset in pnpm's hidden hoist (a short name:
/// `old-env-extra` is `babel-preset-old-env-extra`).
const BABEL_CONFIG: &str = r#"{
  "presets": ["old-env-extra"],
  "plugins": ["module:@acme/babel-plugin-old-env-mark"]
}"#;

const PLUGIN: &str = "@acme/babel-plugin-old-env-mark";
const PRESET_DIR: &str = "node_modules/.pnpm/node_modules/babel-preset-old-env-extra";

/// A Babel plugin leaving "marked by old-react-env's <by>" as a comment on each file it compiles.
fn marking_plugin(by: &str) -> String {
    format!("function () {{\n  return {{ visitor: {{ Program(p) {{ p.addComment('leading', \" marked by old-react-env's {by}\"); }} }} }};\n}}")
}

/// The env's plugin, as a package in `dir`, and its preset, in pnpm's hidden hoist.
fn write_plugin_and_preset(h: &Helper, dir: &str) {
    h.write(&format!("{dir}/{PLUGIN}/package.json"), &format!(r#"{{ "name": "{PLUGIN}", "version": "1.0.0", "main": "index.js" }}"#));
    h.write(&format!("{dir}/{PLUGIN}/index.js"), &format!("module.exports = {};\n", marking_plugin("plugin")));
    h.write(&format!("{PRESET_DIR}/package.json"), r#"{ "name": "babel-preset-old-env-extra", "version": "1.0.0", "main": "index.js" }"#);
    h.write(&format!("{PRESET_DIR}/index.js"), &format!("module.exports = function () {{\n  return {{ plugins: [{}] }};\n}};\n", marking_plugin("preset")));
}

fn assert_marked(js: &str, what: &str) {
    assert!(js.contains("marked by old-react-env's plugin"), "{what}: not compiled with the env's plugin:\n{js}");
    assert!(js.contains("marked by old-react-env's preset"), "{what}: not compiled with the env's preset:\n{js}");
}

fn has_node() -> bool {
    Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success())
}

/// `bitx compile`: comp1, on the env installed as a published package (a stand-in in pnpm's layout - the store copy,
/// the root's link to it - with its plugin beside it in the store), compiles with the env's Babel config and the plugin
/// and preset the env brings, not with teambit.harmony/node's TypeScript.
#[test]
fn compile_uses_the_old_envs_babel_with_the_plugins_it_brings() {
    if !has_node() {
        return;
    }
    const PKG: &str = "@acme/legacy.envs.old-react-env";
    const STORE: &str = "node_modules/.pnpm/@acme+legacy.envs.old-react-env@1.0.0/node_modules";
    let h = Helper::new_with_scope(R);
    no_bit_cloud(&h);
    // (no `"type": "module"` package.json: the component is CommonJS)
    h.remove("package.json");
    let pkg = format!("{STORE}/{PKG}");
    h.write(
        &format!("{pkg}/package.json"),
        &serde_json::to_string_pretty(&json!({
            "name": PKG,
            "version": "1.0.0",
            "main": "dist/index.js",
            "componentId": { "scope": "acme.legacy", "name": "envs/old-react-env", "version": "1.0.0" },
            "dependencies": { PLUGIN: "1.0.0" }
        }))
        .unwrap(),
    );
    h.write(&format!("{pkg}/dist/index.js"), INDEX);
    h.write(&format!("{pkg}/dist/old-react-env.aspect.js"), &aspect("acme.legacy/envs/old-react-env"));
    h.write(&format!("{pkg}/dist/old-react-env.main.runtime.js"), MAIN_RUNTIME);
    h.write(&format!("{pkg}/dist/babel.config.json"), BABEL_CONFIG);
    write_plugin_and_preset(&h, STORE);
    std::fs::create_dir_all(h.path("node_modules/@acme")).unwrap();
    symlink(h.path(&pkg).canonicalize().unwrap(), h.path(&format!("node_modules/{PKG}"))).unwrap();
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.bit("add comp1");
    add_ext_to_variant(&h, "comp1", "teambit.envs/envs", json!({ "env": "acme.legacy/envs/old-react-env" }));

    let out = h.bit("compile");
    assert!(!out.contains("teambit.harmony/node"), "{out}");
    let js = std::fs::read_to_string(h.path(&format!("node_modules/@{R}/comp1/dist/index.js"))).unwrap_or_else(|e| panic!("{e}\n{out}"));
    assert_marked(&js, "compile");
}

/// `bitx build`: comp1 on the env as a workspace aspect, which Bit's runtime loads - its provider's
/// `babelCompiler.createTask()` works - so the compile task is the env's own BabelCompiler (not teambit.harmony/node's
/// TSCompiler), with the plugin in the env's package and the preset in pnpm's hidden hoist.
#[test]
fn build_loads_the_old_env_and_compiles_with_its_babel_task() {
    if !has_node() {
        return;
    }
    let h = Helper::new_with_scope(R);
    h.remove("package.json");
    h.write("old-react-env/index.js", INDEX);
    h.write("old-react-env/old-react-env.aspect.js", &aspect(&format!("{R}/old-react-env")));
    h.write("old-react-env/old-react-env.main.runtime.js", MAIN_RUNTIME);
    h.write("old-react-env/babel.config.json", BABEL_CONFIG);
    h.bit("add old-react-env");
    h.bit("env set old-react-env teambit.harmony/aspect");
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.bit("add comp1");
    h.bit(&format!("env set comp1 {R}/old-react-env"));
    h.bit("install");
    // (after the install: the env's package dir is the one Bit loads it from)
    write_plugin_and_preset(&h, &format!("node_modules/@{R}/old-react-env/node_modules"));

    let dir = h.root.join("build-out");
    let r = h.run_with(&format!("build comp1 --tasks teambit.compilation/compiler --dir {}", dir.display()), &[("BITX_BIT_CLOUD", "off")]);
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("couldn't load the env"), "{}", r.out);
    // (comp1's own compile task, not the env's - a `[dependency]` one)
    assert!(r.out.lines().any(|l| l.starts_with("✔") && l.contains("[Compiler: BabelCompiler] Completed successfully")), "{}", r.out);
    assert!(!r.out.contains("teambit.harmony/node"), "{}", r.out);
    let dist = comp1_dist(&dir).unwrap_or_else(|| panic!("no comp1/dist/index.js under {}\n{}", dir.display(), r.out));
    assert_marked(&std::fs::read_to_string(&dist).unwrap(), "build");
}

/// comp1's `dist/index.js` under the build's output dir.
fn comp1_dist(root: &Path) -> Option<PathBuf> {
    for e in std::fs::read_dir(root).ok()?.flatten() {
        let p = e.path();
        if p.ends_with("comp1/dist/index.js") {
            return Some(p);
        }
        if p.is_dir() && !p.ends_with("node_modules") {
            if let Some(f) = comp1_dist(&p) {
                return Some(f);
            }
        }
    }
    None
}
