//! `bitx check-types` type-checks as legacy's does (CheckTypesCmd: TypescriptMain's tsserver, TsserverClient's
//! geterr): with Bit's own TypeScript, whatever the workspace installs.

use crate::common;

use common::*;

/// A workspace with nothing installed (no typescript, no @teambit packages under node_modules): checked with Bit's
/// own TypeScript, as legacy's tsserver is, not a crash looking for node_modules/@teambit/bit.
#[test]
fn checks_a_workspace_with_no_teambit_packages_installed() {
    let h = Helper::new();
    h.write("comp1/comp1.ts", "export const one: number = 'one';\n");
    h.write("comp1/index.ts", "export { one } from './comp1';\n");
    h.bit("add comp1");
    assert!(!h.path("node_modules/@teambit").exists());
    let out = h.bit("check-types comp1");
    assert!(!out.contains("type checking failed") && !out.contains("ENOENT"), "{out}");
    assert!(out.contains("comp1/comp1.ts") && out.contains("TS2322"), "{out}");
}
