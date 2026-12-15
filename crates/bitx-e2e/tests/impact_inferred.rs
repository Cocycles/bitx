//! Exports whose types are left to inference: syntax can't see a change behind them (an internal helper's return
//! type flowing into `export const total = () => helper()`). TypeScript compares them when the workspace has it;
//! without it, `impact` and `tag` say they weren't compared instead of reporting no change.

use crate::common;

use common::Helper;
use serde_json::json;
use std::process::Command;

fn git(h: &Helper, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(&h.ws)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `lib` with two exports whose types are inferred from a helper (`total`, `sum`) and one written out (`ann`)
fn workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string(),
    );
    h.write(
        "packages/lib/package.json",
        &json!({ "name": "lib", "version": "1.0.0", "main": "index.ts" }).to_string(),
    );
    h.write("packages/lib/index.ts", "function helper() { return 42; }\nexport const total = () => helper();\nexport function sum(a: number) { return helper() + a; }\nexport function ann(a: number): number { return a; }\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h
}

#[test]
fn without_typescript_inferred_exports_are_said_not_compared() {
    let h = workspace();
    // the helper's return type changes: `total` and `sum` change with it, though their source reads the same
    h.write("packages/lib/index.ts", "function helper() { return 'forty-two'; }\nexport const total = () => helper();\nexport function sum(a: number) { return helper() + a; }\nexport function ann(a: number): number { return a; }\n");
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline"));
    assert!(
        out.contains("2 exports with inferred types not compared"),
        "{out}"
    );
    assert!(out.contains("sum, total"), "{out}");
    // not counted as unchanged: it isn't known to be
    assert!(!out.contains("with no public API change"), "{out}");
}

#[test]
fn a_written_out_change_is_still_judged_next_to_the_uncompared_ones() {
    let h = workspace();
    h.write("packages/lib/index.ts", "function helper() { return 42; }\nexport const total = () => helper();\nexport function sum(a: number) { return helper() + a; }\nexport function ann(a: number, b: number): number { return a + b; }\n");
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline"));
    assert!(out.contains("required parameter `b` added"), "{out}");
    assert!(out.contains("breaking"), "{out}");
    assert!(out.contains("not compared"), "{out}");
}

#[test]
fn json_lists_the_uncompared_exports() {
    let h = workspace();
    h.write("packages/lib/index.ts", "function helper() { return 'x'; }\nexport const total = () => helper();\nexport function sum(a: number) { return helper() + a; }\nexport function ann(a: number): number { return a; }\n");
    let v = h.json("impact --base HEAD --offline");
    let mut names: Vec<String> = v["typescript"]["uncompared"]["my-scope/lib"]
        .as_array()
        .unwrap_or_else(|| panic!("{v}"))
        .iter()
        .map(|n| n.as_str().unwrap().to_string())
        .collect();
    names.sort();
    assert_eq!(names, ["sum", "total"]);
}
