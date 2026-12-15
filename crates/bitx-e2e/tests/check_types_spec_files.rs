//! `bitx check-types` checks a component's spec files too: legacy's check-types (TypescriptMain
//! getSupportedFilesForTsserver) takes every .ts/.tsx file of the component, and Ripple's capsule compiles its specs
//! with the rest, so a type error only a spec has fails both.

use crate::common;

use common::*;

#[test]
fn a_type_error_in_a_spec_file_is_reported() {
    let h = Helper::new();
    h.write("comp1/comp1.ts", "export const one: number = 1;\n");
    h.write(
        "comp1/comp1.spec.ts",
        "import { one } from './comp1';\nconst wrong: string = one;\nexport default wrong;\n",
    );
    h.write("comp1/index.ts", "export { one } from './comp1';\n");
    h.bit("add comp1");
    // the workspace's own TypeScript, what check-types runs
    h.bit("install typescript@5.5.3");
    // (errors exit non-zero with --strict only, as in legacy)
    let out = h.bit("check-types comp1");
    assert!(out.contains("comp1.spec.ts"), "{out}");
    assert!(out.contains("TS2322") || out.contains("2322"), "{out}");
}
