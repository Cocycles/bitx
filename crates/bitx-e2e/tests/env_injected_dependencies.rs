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
    lay_out(&h, "my-scope");
    h.bit("install");
    h
}

/// The case's components, their packages under `@<scope>/`: `lint-config` (a CommonJS `eslintrc.js`), `my-env` (on
/// `teambit.envs/env`, its ESLint config extending lint-config's) and `widget` (on my-env).
fn lay_out(h: &Helper, scope: &str) {
    h.write("package.json", "{ \"type\": \"module\" }\n");
    h.write("lint-config/eslintrc.js", "module.exports = { rules: { 'no-debugger': 'error' } };\n");
    h.write("lint-config/index.ts", "export const lintConfig = 1;\n");
    h.write("my-env/my-env.bit-env.ts", "export class MyEnv {\n  name = 'my-env';\n}\nexport default new MyEnv();\n");
    h.write("my-env/index.ts", "export { MyEnv } from './my-env.bit-env';\n");
    h.write("my-env/config/eslintrc.js", &format!("module.exports = {{\n  extends: [require.resolve('@{scope}/lint-config/eslintrc.js')],\n}};\n"));
    h.write("widget/index.ts", "export const widget = () => 1;\n");
    h.bit("add lint-config my-env widget");
    h.bit("env set my-env teambit.envs/env");
    h.bit(&format!("env set widget {scope}/my-env"));
}

fn node_missing() -> bool {
    Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true)
}

/// What `require` of the config the env's own config extends gives, resolved from the env's files: `ok`, or the error.
fn load_from_env(h: &Helper) -> String {
    let script = "const p = require.resolve('@my-scope/lint-config/eslintrc.js', { paths: [process.argv[1]] });\ntry { require(p); console.log('ok ' + p); } catch (e) { console.log('failed ' + p + ': ' + e.message); }\n";
    let out = Command::new("node").args(["-e", script, &h.path("node_modules/@my-scope/my-env/dist").to_string_lossy()]).current_dir(&h.ws).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn a_workspace_env_resolves_a_real_copy_of_its_workspace_dependency() {
    if node_missing() {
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

/// The env's copy links the component's dist: what the env imports of it (its preview mounter wrapping compositions in
/// a context provider of that component) resolves to the files the compositions import, so Node and a bundler (which
/// both resolve links) load one instance of it, as legacy's env and its root resolve one injected copy.
#[test]
fn the_env_and_the_workspace_load_one_instance_of_its_workspace_dependency() {
    if node_missing() {
        return;
    }
    let h = env_with_config_dependency();
    h.bit("compile");
    let copy = h.path("node_modules/@my-scope/my-env/node_modules/@my-scope/lint-config");
    assert!(std::fs::symlink_metadata(copy.join("dist")).unwrap().file_type().is_symlink(), "the copy's dist is a link");
    let script = "const fs = require('fs');\nconst a = require.resolve('@my-scope/lint-config', { paths: [process.argv[1]] });\nconst b = require.resolve('@my-scope/lint-config', { paths: [process.cwd()] });\nconsole.log(fs.realpathSync(a) === fs.realpathSync(b) && require(a) === require(b) ? 'one' : 'two ' + a + ' ' + b);\n";
    let out = Command::new("node").args(["-e", script, &h.path("node_modules/@my-scope/my-env/dist").to_string_lossy()]).current_dir(&h.ws).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "one", "{}", String::from_utf8_lossy(&out.stderr));
}

/// A component reached only through a dev dependency (a spec's import) isn't injected, the env's own or one of its
/// dependencies': pnpm installs an injected package's dependencies and peers, not its dev dependencies.
#[test]
fn a_dev_dependency_is_not_injected() {
    let h = Helper::new();
    lay_out(&h, "my-scope");
    h.write("test-util/index.ts", "export const testUtil = 1;\n");
    h.write("spec-only/index.ts", "export const specOnly = 1;\n");
    h.write("lint-config/index.spec.ts", "import { testUtil } from '@my-scope/test-util';\nit('loads', () => testUtil);\n");
    h.write("my-env/my-env.spec.ts", "import { specOnly } from '@my-scope/spec-only';\nit('loads', () => specOnly);\n");
    h.bit("add test-util spec-only");
    // (dev files are what the components' snapped Versions record: a new component has none yet)
    h.bit("snap -m first");
    h.bit("install");
    let nm = h.path("node_modules/@my-scope/my-env/node_modules/@my-scope");
    assert!(nm.join("lint-config").is_dir(), "the runtime dependency is injected");
    for dev in ["test-util", "spec-only"] {
        assert!(!std::fs::symlink_metadata(nm.join(dev)).is_ok_and(|m| m.is_dir()), "{dev} is injected");
    }
}

/// A copy of a component the workspace no longer has goes at the next install, as the workspace's link does: Node
/// would resolve the deleted component's content from it.
#[test]
fn a_removed_dependency_s_copy_goes_at_the_next_install() {
    let h = env_with_config_dependency();
    let copy = h.path("node_modules/@my-scope/my-env/node_modules/@my-scope/lint-config");
    assert!(copy.is_dir());
    h.bit("remove lint-config --force --silent");
    h.bit("install");
    assert!(std::fs::symlink_metadata(&copy).is_err(), "{}", copy.display());
}

/// One left by an earlier install under a name the workspace no longer has (a component renamed since) goes too, by an
/// install with nothing else to do: what's in the env's node_modules is checked, not only the workspace's packages.
#[test]
fn a_copy_under_a_name_the_workspace_no_longer_has_goes_at_the_next_install() {
    let h = env_with_config_dependency();
    let old = h.path("node_modules/@my-scope/my-env/node_modules/@my-scope/old-name");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("package.json"), "{ \"name\": \"@my-scope/old-name\", \"componentId\": { \"scope\": \"my-scope\", \"name\": \"old-name\" }, \"_bit_local\": true }\n").unwrap();
    // (a registry package there isn't touched: no `_bit_local`)
    let foreign = h.path("node_modules/@my-scope/my-env/node_modules/@my-scope/from-registry");
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(foreign.join("package.json"), "{ \"name\": \"@my-scope/from-registry\", \"componentId\": { \"scope\": \"my-scope\", \"name\": \"from-registry\" } }\n").unwrap();
    h.bit("install");
    assert!(std::fs::symlink_metadata(&old).is_err(), "{}", old.display());
    assert!(foreign.join("package.json").is_file());
}

/// A source an editor saved by replacing the file (no longer the copy's hard link), and a file added since, reach the
/// copy at the next install, though it has nothing else to do.
#[test]
fn a_replaced_or_added_source_file_reaches_the_copy_at_the_next_install() {
    let h = env_with_config_dependency();
    let copy = h.path("node_modules/@my-scope/my-env/node_modules/@my-scope/lint-config");
    // (an atomic save: a new file renamed over the old one)
    let tmp = h.path("lint-config/.eslintrc.js.tmp");
    std::fs::write(&tmp, "module.exports = { rules: { 'no-console': 'error' } };\n").unwrap();
    std::fs::rename(&tmp, h.path("lint-config/eslintrc.js")).unwrap();
    h.write("lint-config/prettier.cjs", "module.exports = {};\n");
    h.bit("install");
    assert!(std::fs::read_to_string(copy.join("eslintrc.js")).unwrap().contains("no-console"));
    assert!(copy.join("prettier.cjs").is_file());
}

/// An ejected component (now a package from the registry, no longer the workspace's) loses its copy in the env.
#[test]
fn an_ejected_dependency_s_copy_goes_at_the_next_install() {
    let h = Helper::with_remote("remote-scope");
    lay_out(&h, "remote-scope");
    h.bit("install");
    let copy = h.path("node_modules/@remote-scope/my-env/node_modules/@remote-scope/lint-config");
    assert!(copy.is_dir());
    h.bit("tag");
    h.bit("export");
    // (-x: the remote is a bare file:// scope, nothing published to install)
    h.bit("eject lint-config -x");
    h.run("install");
    assert!(std::fs::symlink_metadata(&copy).is_err(), "{}", copy.display());
}
