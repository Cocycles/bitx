//! `api --diff` against git: on a repository whose components have no version yet it compares with where the branch
//! left main (impact's default), and `--base <rev>` compares with any revision - a branch, a tag or a sha.

use crate::common;

use common::Helper;
use serde_json::{json, Value};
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

const BEFORE: &str = "export function retry(id: string): boolean { return id.length > 0; }\nexport interface PaymentError { code: string }\n";

/// `payments` and `money` (no versions recorded by bitx), committed on main
fn workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string(),
    );
    h.write(
        "packages/payments/package.json",
        &json!({ "name": "payments", "version": "1.0.0", "main": "index.ts" }).to_string(),
    );
    h.write("packages/payments/index.ts", BEFORE);
    h.write(
        "packages/money/package.json",
        &json!({ "name": "money", "version": "1.0.0", "main": "index.ts" }).to_string(),
    );
    h.write(
        "packages/money/index.ts",
        "export function format(n: number): string { return String(n); }\n",
    );
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h
}

#[test]
fn without_versions_api_diff_compares_with_main() {
    let h = workspace();
    // an internal rewrite in money, a breaking change in payments
    h.write(
        "packages/money/index.ts",
        "export function format(n: number): string { return n.toFixed(2); }\n",
    );
    h.write("packages/payments/index.ts", "export function retry(id: string, attempts: number): boolean { return id.length > attempts; }\nexport interface PaymentError { code: string }\n");
    let out = common::strip_ansi(&h.bit("api --diff --syntax"));
    assert!(out.contains("since main"), "{out}");
    assert!(out.contains("required parameter `attempts` added"), "{out}");
    assert!(out.contains("breaking · major"), "{out}");
    // not 'new component': the repository's history is the baseline
    assert!(!out.contains("new component"), "{out}");
    // money changed files but no API
    assert!(out.contains("1 component with no api change"), "{out}");
}

#[test]
fn base_compares_with_a_release_tag() {
    let h = workspace();
    git(&h, &["tag", "v1.0.0"]);
    h.write(
        "packages/payments/index.ts",
        "export function retry(id: string): boolean { return id.length > 0; }\n",
    );
    git(&h, &["commit", "-qam", "drop PaymentError"]);
    let out = common::strip_ansi(&h.bit("api --diff --syntax --base v1.0.0"));
    assert!(out.contains("since v1.0.0"), "{out}");
    assert!(out.contains("PaymentError"), "{out}");
    let v: Value =
        serde_json::from_str(&h.bit("api --diff --syntax --base v1.0.0 --json")).unwrap();
    let payments = v
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"].as_str().is_some_and(|id| id.ends_with("payments")))
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(payments["bump"], "major", "{v}");
    assert_eq!(payments["changes"][0]["verdict"], "breaking", "{v}");
}

#[test]
fn nothing_changed_since_the_base() {
    let h = workspace();
    let out = common::strip_ansi(&h.bit("api --diff --base main"));
    assert!(out.contains("no component changed since main"), "{out}");
    assert_eq!(h.bit("api --diff --base main --json").trim(), "[]");
}

#[test]
fn a_base_that_isnt_a_commit_fails() {
    let h = workspace();
    let out = common::strip_ansi(&h.fails("api --diff --base nope"));
    assert!(out.contains("not a commit in this repository"), "{out}");
}
