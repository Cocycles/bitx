//! A workspace env's workspace dependencies are injected into it, as legacy's install injects workspace components
//! into their dependents (pnpm `injectWorkspacePackages`) and loads the env from such a copy (#243).
//!
//! An env's ESLint config extends a CommonJS config of another workspace component
//! (`require.resolve('@my-scope/lint-config/eslintrc.js')`), in a workspace whose root package.json has
//! `"type": "module"` (which `init` writes). Resolved through the workspace's link of that component, the file is a
//! link to its source, whose nearest package.json is the workspace's: Node loads it as an ES module and it fails
//! ("module is not defined in ES module scope"). Legacy's env resolves a real copy of the component, with a
//! package.json of its own: CommonJS.

use crate::common;

use common::*;
use std::process::Command;

fn env_with_config_dependency() -> Helper {
    let h = Helper::new();
    h.write("package.json", "{ \"type\": \"module\" }\n");
    h.write("lint-config/eslintrc.js", "module.exports = { rules: { 'no-debugger': 'error' } };\n");
    h.write("lint-config/index.ts", "export const lintConfig = 1;\n");
    h.write("my-env/my-env.bit-env.ts", "export class MyEnv {\n  name = 'my-env';\n}\nexport default new MyEnv();\n");
    h.write("my-env/index.ts", "export { MyEnv } from './my-env.bit-env';\n");
    h.write("my-env/config/eslintrc.js", "module.exports = {\n  extends: [require.resolve('@my-scope/lint-config/eslintrc.js')],\n};\n");
    h.write("widget/index.ts", "export const widget = () => 1;\n");
    h.bit("add lint-config my-env widget");
    h.bit("env set my-env teambit.envs/env");
    h.bit("env set widget my-scope/my-env");
    h.bit("install");
    h
}

/// What `require` of the config the env's own config extends gives, resolved from the env's files: `ok`, or the error.
fn load_from_env(h: &Helper) -> String {
    let script = "const p = require.resolve('@my-scope/lint-config/eslintrc.js', { paths: [process.argv[1]] });\ntry { require(p); console.log('ok ' + p); } catch (e) { console.log('failed ' + p + ': ' + e.message); }\n";
    let out = Command::new("node").args(["-e", script, &h.path("node_modules/@my-scope/my-env/dist").to_string_lossy()]).current_dir(&h.ws).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn a_workspace_env_resolves_a_real_copy_of_its_workspace_dependency() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = env_with_config_dependency();
    let copy = h.path("node_modules/@my-scope/my-env/node_modules/@my-scope/lint-config");
    let meta = std::fs::symlink_metadata(copy.join("eslintrc.js")).unwrap();
    assert!(!meta.file_type().is_symlink(), "a real file, not a link to the source");
    assert!(copy.join("package.json").is_file() && copy.join("dist").is_dir());
    // (Windows: Node prints the path with backslashes)
    let loaded = load_from_env(&h).replace('\\', "/");
    assert!(loaded.starts_with("ok ") && loaded.contains("my-env/node_modules/"), "{loaded}");

    // a compile gives the copy the new dist
    h.write("lint-config/index.ts", "export const lintConfig = 2;\n");
    h.bit("compile");
    let dist = std::fs::read_to_string(copy.join("dist/index.js")).unwrap();
    assert!(dist.contains('2'), "{dist}");

    // the env no longer on teambit.envs/env and used by none: its copy goes at the next install
    h.bit("env set widget teambit.harmony/node");
    h.bit("env set my-env teambit.harmony/node");
    h.bit("install");
    assert!(std::fs::symlink_metadata(&copy).is_err(), "{}", copy.display());
}
