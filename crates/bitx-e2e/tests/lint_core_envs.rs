//! `bitx lint` / `bitx format` on components of every core env, natively (legacy defender's LinterService and
//! FormatterService, each env's own linter and formatter): the MDX and readme envs are merged with the React env
//! (mdx.main.runtime.ts, readme.main.runtime.ts) and lint/format with its tools; the core env ids Bit lists but
//! doesn't ship (react-native, html, bit-custom-aspect) fall back to the default env, teambit.harmony/node; the
//! empty env has no linter or formatter, so it reports nothing. None of it runs another `bit`.

#[allow(unused_imports)]
use crate::common;

use common::*;

/// comp1 with an ESLint error (an undefined variable, `no-undef` in the React env's config), on `env`
fn on_env(env: &str) -> Helper {
    let h = Helper::new();
    h.populate(1);
    h.write(
        "comp1/index.js",
        "module.exports = () => undefinedVariable;\n",
    );
    h.bit(&format!("envs set comp1 {env}"));
    h
}

/// `lint --json`'s output (it exits 1 on errors), parsed
fn lint_json(h: &Helper) -> (Value, bool) {
    let r = h.run("lint --json");
    assert!(!r.out.contains("installed bit"), "{}", r.out);
    let start = r
        .out
        .find('{')
        .unwrap_or_else(|| panic!("no JSON:\n{}", r.out));
    (
        serde_json::from_str(&r.out[start..]).unwrap_or_else(|e| panic!("{e}\n{}", r.out)),
        r.ok,
    )
}

fn assert_linted_with_error(env: &str) {
    let h = on_env(env);
    let (out, ok) = lint_json(&h);
    assert!(!ok, "a lint error fails the command: {out}");
    let results = out["lintResults"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "{out}");
    assert_eq!(
        results[0]["componentId"]["_legacy"]["name"], "comp1",
        "{out}"
    );
    assert!(
        out["lintResults"]["totalErrorCount"].as_u64().unwrap() >= 1,
        "{out}"
    );
    assert!(
        out["lintResults"]["errors"].as_array().unwrap().is_empty(),
        "nothing unsupported: {out}"
    );
}

#[test]
fn lints_an_mdx_env_component_with_the_react_envs_linter() {
    assert_linted_with_error("teambit.mdx/mdx");
}

#[test]
fn lints_a_readme_env_component_with_the_react_envs_linter() {
    assert_linted_with_error("teambit.mdx/readme");
}

#[test]
fn lints_an_html_env_component_with_the_default_envs_linter() {
    assert_linted_with_error("teambit.html/html");
}

#[test]
fn lints_a_react_native_env_component_with_the_default_envs_linter() {
    assert_linted_with_error("teambit.react/react-native");
}

#[test]
fn lints_an_aspect_env_component() {
    assert_linted_with_error("teambit.harmony/aspect");
}

#[test]
fn empty_env_has_no_linter_and_reports_nothing() {
    let h = on_env("teambit.harmony/empty-env");
    let (out, ok) = lint_json(&h);
    assert!(ok, "{out}");
    assert!(
        out["lintResults"]["results"].as_array().unwrap().is_empty(),
        "{out}"
    );
    assert!(
        out["lintResults"]["errors"].as_array().unwrap().is_empty(),
        "{out}"
    );
    let text = h.bit("lint");
    assert!(!text.contains("installed bit"), "{text}");
}

#[test]
fn formats_an_mdx_env_component_with_the_react_envs_formatter() {
    let h = on_env("teambit.mdx/mdx");
    h.write("comp1/index.js", "module.exports = ()   =>   1\n");
    let r = h.run("format --check --json");
    assert!(!r.out.contains("installed bit"), "{}", r.out);
    assert!(!r.ok, "an unformatted file fails --check:\n{}", r.out);
    let out: Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap();
    let files = out["results"][0]["results"]
        .as_array()
        .unwrap_or_else(|| panic!("{out}"));
    assert!(files.iter().any(|f| f["hasIssues"] == true), "{out}");
    h.bit("format");
    assert_eq!(h.read("comp1/index.js"), "module.exports = () => 1;\n");
}
