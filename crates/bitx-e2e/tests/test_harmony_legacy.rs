//! `bit test` on Harmony (e2e/harmony/test-harmony.e2e.ts): an empty spec file reported in the JUnit file, and test-file
//! paths given instead of component patterns (a non-test file, a file outside every component, paths mixed with
//! patterns). Assertions are on the exit code, the JUnit file and the identifying part of each error.
//!
//! Translation notes:
//! - `reInitWorkspace()` + `populateComponents(1)`: `Helper::new` + `populate(1)`.
//! - `runWithTryCatch` (the output, thrown or not): `run`; legacy's errors are thrown (non-zero exit), so the exit
//!   code is asserted too, and the error's identifying text is kept.

#[allow(unused_imports)]
use crate::common;

use common::*;

/// `passing test-file paths instead of a component pattern`: comp1 with a passing `comp1.spec.ts`.
fn comp1_with_a_spec() -> Helper {
    let h = Helper::new();
    h.populate(1);
    h.write(
        "comp1/comp1.spec.ts",
        "it('should pass', () => { expect(true).toBeTruthy(); });\n",
    );
    h
}

/// component with an empty test file › --junit should show the error
#[test]
fn junit_reports_an_empty_test_file() {
    let h = Helper::new();
    h.populate(1);
    h.write("comp1/comp1.spec.js", "");
    h.fails("test --junit junit.xml");
    let junit = h.read("junit.xml");
    assert!(junit.contains("errors=\"1\""), "{junit}");
    assert!(
        junit.contains("Your test suite must contain at least one test"),
        "{junit}"
    );
}

/// passing test-file paths instead of a component pattern › should throw a descriptive error when the file is not a
/// test file of the component
#[test]
fn a_non_test_file_of_a_component_is_an_error() {
    let h = comp1_with_a_spec();
    let r = h.run("test comp1/index.js");
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("is not a recognized test file"), "{}", r.out);
    assert!(r.out.contains("comp1.spec.ts"), "{}", r.out);
}

/// passing test-file paths instead of a component pattern › should throw when the file does not belong to any
/// component
#[test]
fn a_test_file_outside_every_component_is_an_error() {
    let h = comp1_with_a_spec();
    h.write("some-file.spec.ts", "");
    let r = h.run("test some-file.spec.ts");
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains("does not belong to any component"),
        "{}",
        r.out
    );
}

/// passing test-file paths instead of a component pattern › should throw when mixing test-file paths with component
/// patterns
#[test]
fn mixing_test_files_and_patterns_is_an_error() {
    let h = comp1_with_a_spec();
    let r = h.run("test comp1 comp1/comp1.spec.ts");
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out
            .contains("unable to mix test-file paths with component patterns"),
        "{}",
        r.out
    );
}
