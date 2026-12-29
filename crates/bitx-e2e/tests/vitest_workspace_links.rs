//! `bitx test` with an env's Vitest tester where a package's own node_modules links a workspace dependency to its
//! source folder (a pnpm workspace's `workspace:^` link) whose package.json names a `dist/` nothing compiled there:
//! the dependency resolves to the package bitx links and compiles at the workspace root, as `pnpm test` resolves it
//! through the repository's own Vitest config - not "Failed to resolve entry for package".

use crate::common;

use common::*;
use std::process::Command;

const ENV: &str = r#"// (bitx reads the tester from the source: the env isn't loaded to run it)
const VitestTester = { from: (options) => options };
class VitestEnv {
  constructor() { this.name = 'vitest-env'; }
  tester() {
    return VitestTester.from({ config: require.resolve('./vitest.config.mjs') });
  }
}
module.exports.default = new VitestEnv();
"#;

#[test]
fn a_workspace_dependency_linked_to_its_source_folder_resolves_to_its_linked_package() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = Helper::new();
    h.remove("package.json");
    h.write("vitest-env/vitest-env.bit-env.js", ENV);
    h.write("vitest-env/vitest.config.mjs", "export default { test: { environment: 'node' } };\n");
    h.write("vitest-env/index.js", "module.exports = require('./vitest-env.bit-env');\n");
    h.bit("add vitest-env");
    h.bit("envs set vitest-env teambit.harmony/empty-env");
    // comp1: its source folder's package.json says its entry is a dist/ (built elsewhere: none here)
    h.write("comp1/index.js", "export const one = () => 1;\n");
    h.write("comp1/package.json", &json!({ "name": "@my-scope/comp1", "version": "1.0.0", "type": "module", "main": "dist/index.js", "exports": { ".": { "default": "./dist/index.js" } } }).to_string());
    h.bit("add comp1");
    h.write("comp2/index.js", "import { one } from '@my-scope/comp1';\nexport const two = () => one() + 1;\n");
    h.write("comp2/comp2.spec.js", "import { two } from './index.js';\nit('adds one', () => {\n  expect(two()).toBe(2);\n});\n");
    h.bit("add comp2");
    for c in ["comp1", "comp2"] {
        h.bit(&format!("envs set {c} my-scope/vitest-env"));
    }
    h.bit("install vitest@4.1.12");
    // a package manager's workspace link: comp2/node_modules/@my-scope/comp1 → comp1's source folder
    let link = h.ws.join("comp2/node_modules/@my-scope");
    std::fs::create_dir_all(&link).unwrap();
    std::os::unix::fs::symlink("../../../comp1", link.join("comp1")).unwrap();
    let r = h.run("test");
    assert!(r.ok, "{}", r.out);
    assert!(!r.out.contains("Failed to resolve entry"), "{}", r.out);
    assert!(r.out.contains("1 passed") || r.out.contains("passed"), "{}", r.out);
}
