//! An env's compiler loads the packages pnpm would give it: a range in the env's dependency graph doesn't take a
//! lower version only because another branch of the install pinned it (see install_preferred_versions). As with a
//! React env pinning an old @babel/core whose presets bring a newer class-features plugin: the plugin peers on the
//! env's @babel/core and calls `core.types.getAssignmentIdentifiers`, which only newer @babel/types have - the old
//! core's `@babel/types: ^7.13.0` must be the newest 7.x (legacy's layout), not the 7.15.0 styled-jsx pins exactly on
//! another branch of the graph.
//!
//! Offline: stand-ins for those packages from the case's local npm registry:
//! - @ci/babel-types 1.0.0 (no `getAssignmentIdentifiers`), 1.1.0 (with it), 2.0.0 (latest, outside ^1);
//! - @ci/babel-core 1.0.0: `types` is its `@ci/babel-types: ^1.0.0`;
//! - @ci/class-plugin 1.0.0: peers on @ci/babel-core and calls `core.types.getAssignmentIdentifiers()`;
//! - @ci/preset 1.0.0: @ci/babel-core 1.0.0 exactly and the plugin (as preset-typescript brings the plugin);
//! - @ci/pin 1.0.0: @ci/babel-types 1.0.0 exactly (as styled-jsx 4 pins @babel/types 7.15.0).

use crate::common;

use common::*;
use std::process::Command;

const EMPTY_ENV: &str = "teambit.harmony/empty-env";

fn publish_packages(h: &Helper, reg: &NpmRegistry) {
    reg.publish(
        h,
        &Package::new("@ci/babel-types", "1.0.0").file("index.js", "module.exports = {};\n"),
    );
    reg.publish(
        h,
        &Package::new("@ci/babel-types", "1.1.0").file(
            "index.js",
            "module.exports = { getAssignmentIdentifiers: () => 'assignment identifiers' };\n",
        ),
    );
    reg.publish(
        h,
        &Package::new("@ci/babel-types", "2.0.0").file(
            "index.js",
            "module.exports = { getAssignmentIdentifiers: () => 'v2' };\n",
        ),
    );
    reg.publish(
        h,
        &Package::new("@ci/babel-core", "1.0.0")
            .manifest(json!({ "dependencies": { "@ci/babel-types": "^1.0.0" } }))
            .file(
                "index.js",
                "exports.types = require('@ci/babel-types');\nexports.version = '1.0.0';\n",
            ),
    );
    reg.publish(
        h,
        &Package::new("@ci/class-plugin", "1.0.0")
            .manifest(json!({ "peerDependencies": { "@ci/babel-core": "^1.0.0" } }))
            .file("index.js", "const core = require('@ci/babel-core');\nmodule.exports = (code) => `${code}// ${core.types.getAssignmentIdentifiers()}\\n`;\n"),
    );
    reg.publish(
        h,
        &Package::new("@ci/preset", "1.0.0")
            .manifest(json!({ "dependencies": { "@ci/babel-core": "1.0.0", "@ci/class-plugin": "^1.0.0" } }))
            .file("index.js", "module.exports = { plugin: require('@ci/class-plugin') };\n"),
    );
    reg.publish(
        h,
        &Package::new("@ci/pin", "1.0.0")
            .manifest(json!({ "dependencies": { "@ci/babel-types": "1.0.0" } }))
            .file("index.js", "module.exports = require('@ci/babel-types');\n"),
    );
}

/// A plain-JS env whose compiler runs the preset's plugin on each .js file, as an env's Babel compiler runs its config's
/// plugins; it requires @ci/pin too (as an env's config names styled-jsx/babel).
const ENV_JS: &str = r#"const path = require('path');
require('@ci/pin');
const { plugin } = require('@ci/preset');
class PluginCompiler {
  constructor() {
    this.shouldCopyNonSupportedFiles = true;
    this.distDir = 'dist';
  }
  isFileSupported(filePath) { return filePath.endsWith('.js'); }
  getDistPathBySrcPath(srcPath) { return path.join('dist', srcPath); }
  async transpileFile(content, { filePath }) {
    return [{ outputPath: filePath, outputText: plugin(content) }];
  }
}
class PluginEnv {
  constructor() { this.name = 'plugin-env'; }
  compiler() {
    return () => new PluginCompiler();
  }
}
module.exports.default = new PluginEnv();
"#;

/// The env's old core gets the newest @ci/babel-types its ^1.0.0 allows (1.1.0), not the 1.0.0 @ci/pin pins, so the
/// plugin peering on it finds the API it calls and the component compiles - after an install from scratch too.
#[test]
fn an_env_s_old_core_gets_the_newest_types_its_range_allows_and_its_plugin_compiles() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = Helper::new();
    let reg = h.npm_registry(&["@ci"]);
    publish_packages(&h, &reg);
    h.keep(reg);
    // (no `"type": "module"` package.json: the env and the component are CommonJS)
    h.remove("package.json");
    h.write("plugin-env/plugin-env.bit-env.js", ENV_JS);
    h.write(
        "plugin-env/index.js",
        "module.exports = require('./plugin-env.bit-env');\n",
    );
    h.bit("add plugin-env");
    h.bit(&format!("envs set plugin-env {EMPTY_ENV}"));
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    h.bit("envs set comp1 my-scope/plugin-env");
    h.bit("install @ci/pin@1.0.0 @ci/preset@1.0.0");
    for fresh in [false, true] {
        if fresh {
            h.remove("node_modules");
            h.bit("install");
        }
        // the old core's own @ci/babel-types, as pnpm links it: the newest 1.x
        let types = h.path(
            "node_modules/.pnpm/@ci+babel-core@1.0.0/node_modules/@ci/babel-types/package.json",
        );
        let pj: Value = serde_json::from_str(
            &std::fs::read_to_string(&types).unwrap_or_else(|e| panic!("{}: {e}", types.display())),
        )
        .unwrap();
        assert_eq!(pj["version"], "1.1.0", "fresh: {fresh}");
        // (and @ci/pin keeps the version it pins)
        let pinned =
            h.path("node_modules/.pnpm/@ci+pin@1.0.0/node_modules/@ci/babel-types/package.json");
        let pj: Value = serde_json::from_str(&std::fs::read_to_string(&pinned).unwrap()).unwrap();
        assert_eq!(pj["version"], "1.0.0", "fresh: {fresh}");
        let out = h.bit("compile");
        assert!(!out.contains("not a function"), "{out}");
        assert_eq!(
            h.read("node_modules/@my-scope/comp1/dist/index.js"),
            "module.exports = 1;\n// assignment identifiers\n",
            "{out}"
        );
    }
}
