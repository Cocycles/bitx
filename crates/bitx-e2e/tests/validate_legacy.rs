//! `bit validate` (e2e/harmony/validate.e2e.ts): type checking, linting and testing in one command, over new and
//! modified components by default (`--unmodified` / the deprecated `--all` for all), a pattern, `--fail-fast`,
//! `--skip-tasks`, the deprecated `--continue-on-error`.
//!
//! Translation notes:
//! - Legacy's assertions are on the command's progress lines ("1/3 Type Checking", "2/3 Linting", "3/3 Testing"),
//!   which are the only record of which checks ran, and on its result line; they are kept as is, with the exit code
//!   (`runCmd` succeeds, `runWithTryCatch` on a failure: non-zero).
//! - `reInitWorkspace()` + `populateComponents(n)`: `Helper::new` + `populate(n)`; `tagAllWithoutBuild`: `tag`.

#[allow(unused_imports)]
use crate::common;

use common::*;

fn ok(h: &Helper, line: &str) -> String {
    h.bit(line)
}

fn failing(h: &Helper, line: &str) -> String {
    h.fails(line)
}

fn clean() -> Helper {
    let h = Helper::new();
    h.populate(1);
    h
}

fn with_type_error() -> Helper {
    let h = clean();
    h.write("comp1/comp1.ts", "const x: number = \"string\";");
    h
}

fn with_lint_error() -> Helper {
    let h = clean();
    h.write("comp1/comp1.js", "console.log(undefinedVariable);");
    h
}

fn all_unmodified() -> Helper {
    let h = Helper::new();
    h.populate(2);
    h.bit("tag");
    h
}

/// validating components without errors › should pass all validation checks
#[test]
fn passes_all_checks() {
    let out = ok(&clean(), "validate");
    for s in [
        "1/3 Type Checking",
        "2/3 Linting",
        "3/3 Testing",
        "All validation checks passed",
    ] {
        assert!(out.contains(s), "{s}: {out}");
    }
}

/// validating components without errors › with the deprecated --continue-on-error flag, should show a deprecation
/// warning and still run successfully
#[test]
fn continue_on_error_is_deprecated() {
    let out = ok(&clean(), "validate --continue-on-error");
    assert!(out.contains("--continue-on-error is deprecated"), "{out}");
    assert!(out.contains("All validation checks passed"), "{out}");
}

/// validating components with type errors › should continue to run all checks by default
#[test]
fn type_error_runs_all_checks() {
    let out = failing(&with_type_error(), "validate");
    for s in [
        "1/3 Type Checking",
        "2/3 Linting",
        "3/3 Testing",
        "Validation failed",
    ] {
        assert!(out.contains(s), "{s}: {out}");
    }
}

/// validating components with type errors › with --fail-fast, should stop at the first failure and not run
/// subsequent checks
#[test]
fn type_error_fail_fast_stops() {
    let out = failing(&with_type_error(), "validate --fail-fast");
    assert!(out.contains("1/3 Type Checking"), "{out}");
    assert!(out.contains("Validation failed"), "{out}");
    assert!(!out.contains("2/3 Linting"), "{out}");
    assert!(!out.contains("3/3 Testing"), "{out}");
}

/// validating components with lint errors › should continue to run all checks by default and show the lint error
/// details
#[test]
fn lint_error_runs_all_checks() {
    let out = failing(&with_lint_error(), "validate");
    for s in [
        "1/3 Type Checking",
        "2/3 Linting",
        "3/3 Testing",
        "Validation failed",
        "error",
    ] {
        assert!(out.contains(s), "{s}: {out}");
    }
}

/// validating components with lint errors › with --fail-fast, should stop at linting and not run testing
#[test]
fn lint_error_fail_fast_stops_at_linting() {
    let out = failing(&with_lint_error(), "validate --fail-fast");
    for s in ["1/3 Type Checking", "2/3 Linting", "Validation failed"] {
        assert!(out.contains(s), "{s}: {out}");
    }
    assert!(!out.contains("3/3 Testing"), "{out}");
}

/// validating components with lint errors › with --skip-tasks flag › should pass when skipping the lint task
#[test]
fn skip_lint_passes() {
    let out = ok(&with_lint_error(), "validate --skip-tasks lint");
    assert!(!out.contains("Linting"), "{out}");
    assert!(out.contains("All validation checks passed"), "{out}");
}

/// validating components with lint errors › with --skip-tasks flag › should support comma-separated skip-tasks
#[test]
fn skip_tasks_comma_separated() {
    let out = ok(&with_lint_error(), "validate --skip-tasks lint,test");
    assert!(!out.contains("Linting"), "{out}");
    assert!(!out.contains("Testing"), "{out}");
    assert!(out.contains("Type Checking"), "{out}");
}

/// validating components with lint errors › with --skip-tasks flag › should show warning when all tasks are skipped
#[test]
fn skipping_every_task_warns() {
    let out = ok(
        &with_lint_error(),
        "validate --skip-tasks check-types,lint,test",
    );
    assert!(out.contains("All validation tasks were skipped"), "{out}");
}

/// validating components with lint errors › with --skip-tasks flag › should error on invalid skip-tasks value
#[test]
fn unknown_skip_task_is_an_error() {
    let out = failing(&with_lint_error(), "validate --skip-tasks lnt");
    assert!(out.contains("unknown skip-tasks: lnt"), "{out}");
}

/// validating with --unmodified flag › should validate no components by default when all components are unmodified
#[test]
fn nothing_to_validate_when_unmodified() {
    let out = ok(&all_unmodified(), "validate");
    assert!(out.contains("No components found to validate"), "{out}");
}

/// validating with --unmodified flag › should validate all components with --unmodified
#[test]
fn unmodified_validates_all() {
    let out = ok(&all_unmodified(), "validate --unmodified");
    assert!(out.contains("Validating 2 component(s)"), "{out}");
    assert!(out.contains("All validation checks passed"), "{out}");
}

/// validating with --unmodified flag › should still support the deprecated --all flag and show a deprecation warning
#[test]
fn all_is_deprecated_for_unmodified() {
    let out = ok(&all_unmodified(), "validate --all");
    assert!(
        out.contains("--all is deprecated, use --unmodified instead"),
        "{out}"
    );
    assert!(out.contains("Validating 2 component(s)"), "{out}");
    assert!(out.contains("All validation checks passed"), "{out}");
}

/// validating with component pattern › should validate only matching components
#[test]
fn a_pattern_validates_only_matching() {
    let h = Helper::new();
    h.populate(2);
    let out = ok(&h, "validate comp1");
    assert!(out.contains("Validating 1 component(s)"), "{out}");
    assert!(out.contains("All validation checks passed"), "{out}");
}

/// validating with no components › should show no components message
#[test]
fn no_components_message() {
    let out = ok(&Helper::new(), "validate");
    assert!(out.contains("No components found to validate"), "{out}");
}
