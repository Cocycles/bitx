//! Manifest mode tags what a repo's own tools consider fine: what blocks a tag is what breaks a published package for
//! its consumers. A test's or config's import, any import in a package that isn't published (an app, a fixture), an
//! import into generated output, a package importing its own name, an optional dependency not installed, a module the
//! package's declaration files declare - none of them blocks. A folder whose only file is package.json isn't a
//! package to version.

use crate::common;

use common::Helper;
use serde_json::json;

fn workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string(),
    );
    h.write(".gitignore", "node_modules\ndist\n");
    h
}

#[test]
fn a_published_package_tags_despite_its_tests_and_generated_imports() {
    let h = workspace();
    h.write(
        "packages/utils/package.json",
        &json!({ "name": "@acme/utils", "version": "1.0.0", "main": "index.js" }).to_string(),
    );
    h.write("packages/utils/index.js", "export const u = 1;\n");
    h.write(
        "packages/lib/package.json",
        &json!({ "name": "@acme/lib", "version": "1.0.0", "main": "index.js", "optionalDependencies": { "some-platform-binary": "^1.0.0" } }).to_string(),
    );
    // source: its own name (self-reference), a declared virtual module, an optional dependency not installed
    h.write("packages/lib/index.js", "import '@acme/lib/package.json';\nimport 'virtual:env';\ntry { require('some-platform-binary'); } catch {}\nexport const l = 1;\n");
    h.write(
        "packages/lib/types/shims.d.ts",
        "declare module 'virtual:env';\ndeclare module '@acme/virtual-env' {}\n",
    );
    h.write(
        "packages/lib/types/api.d.ts",
        "export * from './model.js';\n",
    );
    h.write("packages/lib/types/model.d.ts", "export type M = 1;\n");
    // a test reaching a sibling package's source and a build output that isn't there yet
    h.write(
        "packages/lib/lib.test.js",
        "import { u } from '../utils/index.js';\nimport '../lib/dist/index.js';\n",
    );
    let out = h.bit("tag --message first");
    assert!(out.contains("tagged"), "{out}");
}

#[test]
fn an_unpublished_package_and_an_empty_one_dont_block() {
    let h = workspace();
    h.write(
        "packages/app/package.json",
        &json!({ "name": "@acme/app", "private": true, "main": "index.js" }).to_string(),
    );
    // a private app importing a package that doesn't exist and a file that isn't there: its own tools' to check
    h.write(
        "packages/app/index.js",
        "import 'does-not-exist-anywhere';\nimport './missing.js';\nexport const a = 1;\n",
    );
    // a fixture folder with nothing but a package.json: not a package to version
    h.write(
        "packages/fixture/package.json",
        &json!({ "private": true, "main": "../app/index.js" }).to_string(),
    );
    let status = h.bit("status");
    assert!(!status.contains("fixture"), "{status}");
    let out = h.bit("tag --message first");
    assert!(out.contains("tagged"), "{out}");
}

#[test]
fn a_published_package_with_a_missing_import_still_blocks() {
    let h = workspace();
    h.write(
        "packages/lib/package.json",
        &json!({ "name": "@acme/lib", "version": "1.0.0", "main": "index.js" }).to_string(),
    );
    h.write(
        "packages/lib/index.js",
        "import 'does-not-exist-anywhere';\nexport const l = 1;\n",
    );
    let out = h.fails("tag --message first");
    assert!(out.contains("does-not-exist-anywhere"), "{out}");
}
