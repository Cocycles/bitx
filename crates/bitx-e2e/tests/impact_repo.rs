//! `bitx impact --repo <path>`: what the workspace's API changes do to another repository that uses its packages -
//! read, never installed or built there: each use of what changed, by file and line.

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
    assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
}

/// `@acme/checkout-flow` (exports `PaymentError` and `retryPayment`), committed, then changed: `PaymentError`
/// removed and `retryPayment`'s `attempts` required. And `../app`, a repository using it.
fn workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    h.write("packages/checkout-flow/package.json", &json!({ "name": "@acme/checkout-flow", "version": "1.4.2", "main": "index.ts" }).to_string());
    h.write("packages/checkout-flow/index.ts", "export interface PaymentError { code: string }\nexport function retryPayment(orderId: string): Promise<boolean> { return Promise.resolve(true); }\nexport function other(): number { return 1; }\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h.write("packages/checkout-flow/index.ts", "export function retryPayment(orderId: string, attempts: number): Promise<boolean> { return Promise.resolve(attempts > 0); }\nexport function other(): number { return 1; }\n");
    let app = h.root.join("app");
    let w = |rel: &str, src: &str| {
        let p = app.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, src).unwrap();
    };
    w("src/pay.ts", "import { PaymentError, retryPayment } from '@acme/checkout-flow';\n\nexport const show = (e: PaymentError) => e.code;\nexport const retry = (id: string) => retryPayment(id);\n");
    w("src/admin.tsx", "import * as checkout from '@acme/checkout-flow';\nexport const Retry = ({ id }: { id: string }) => <button onClick={() => checkout.retryPayment(id, 3)}>retry</button>;\n");
    w("src/misc.js", "const { other } = require('@acme/checkout-flow');\nmodule.exports = other;\n");
    // never read: installed and built code
    w("node_modules/@acme/checkout-flow/index.js", "export { PaymentError } from '@acme/checkout-flow';\n");
    w("dist/pay.js", "import { PaymentError } from '@acme/checkout-flow';\n");
    h
}

#[test]
fn each_use_of_what_changed_is_found_by_file_and_line() {
    let h = workspace();
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline --repo ../app"));
    assert!(out.contains("REPO"), "{out}");
    assert!(out.contains("breaks"), "{out}");
    // the import of the removed export, its use as a type, and the call passing one argument
    assert!(out.contains("src/pay.ts:1,3") && out.contains("`PaymentError` was removed"), "{out}");
    assert!(out.contains("src/pay.ts:4") && out.contains("passes 1 argument"), "{out}");
    // a namespace call passing both arguments, and a require of what didn't change: safe
    assert!(!out.contains("admin.tsx") && !out.contains("misc.js:"), "{out}");
    assert!(out.contains("2 other files use the packages safely"), "{out}");
    assert!(!out.contains("node_modules") && !out.contains("dist/"), "{out}");
}

/// `--markdown`: the same report for a pull request - the verdict, the API changes' table, each repository once with
/// a line per reason and its uses' full locations, and the signatures as diffs.
#[test]
fn markdown_is_the_pull_request_report() {
    let h = workspace();
    let md = h.bit("impact --base HEAD --offline --repo ../app --markdown");
    assert!(md.starts_with("### 🔴 2 API changes · 2 breaking (major)\n"), "{md}");
    assert!(md.contains("| Component | Change | Verdict | Bump |") && md.contains("`PaymentError` "), "{md}");
    assert!(md.contains("🔴 **Breaks `../app`** · 3 uses\n\n- `PaymentError` was removed · 2 uses: `src/pay.ts:1`, `src/pay.ts:3`\n"), "{md}");
    assert!(md.contains("- `retryPayment`: passes 1 argument"), "{md}");
    assert_eq!(md.matches("**Breaks `../app`**").count(), 1, "the repository once: {md}");
    assert!(md.contains("```diff\n- retryPayment(orderId: string): Promise<boolean>\n+ retryPayment(orderId: string, attempts: number): Promise<boolean>\n```"), "{md}");
    assert!(!md.contains('\x1b'), "no terminal colors: {md}");
}

#[test]
fn json_has_each_use() {
    let h = workspace();
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = &v["consumers"][0];
    assert_eq!(c["target"], "../app");
    let uses: Vec<(String, u64, String)> = c["uses"].as_array().unwrap().iter().map(|u| (u["file"].as_str().unwrap().to_string(), u["line"].as_u64().unwrap(), u["export"].as_str().unwrap().to_string())).collect();
    assert_eq!(uses, [("src/pay.ts".into(), 1, "PaymentError".into()), ("src/pay.ts".into(), 3, "PaymentError".into()), ("src/pay.ts".into(), 4, "retryPayment".into())]);
    assert_eq!(c["filesUsing"], 3);
    assert_eq!(c["filesSafe"], 2);
}

#[test]
fn a_repo_that_does_not_import_the_changes_is_said_so() {
    let h = workspace();
    let other = h.root.join("other");
    std::fs::create_dir_all(other.join("src")).unwrap();
    std::fs::write(other.join("src/a.ts"), "export const a = 1;\n").unwrap();
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline --repo ../other"));
    assert!(out.contains("doesn't import what changed"), "{out}");
}

#[test]
fn a_missing_repo_is_an_error_in_its_section_not_a_failure() {
    let h = workspace();
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline --repo ../nowhere"));
    assert!(out.contains("isn't a directory"), "{out}");
}

#[test]
fn a_git_url_is_cloned_and_brought_up_to_date() {
    let h = workspace();
    // the app as a git repository, reached by URL
    let app = h.root.join("app");
    let git_in = |dir: &std::path::Path, args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(dir).env("GIT_AUTHOR_NAME", "dev").env("GIT_AUTHOR_EMAIL", "dev@example.com").env("GIT_COMMITTER_NAME", "dev").env("GIT_COMMITTER_EMAIL", "dev@example.com").output().unwrap();
        assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
    };
    git_in(&app, &["init", "-q"]);
    git_in(&app, &["add", "-A"]);
    git_in(&app, &["commit", "-qm", "app"]);
    let url = format!("file://{}", app.display());
    let out = common::strip_ansi(&h.bit(&format!("impact --base HEAD --offline --repo {url}")));
    assert!(out.contains("src/pay.ts:4") && out.contains("passes 1 argument"), "{out}");
    // the app fixes its call: the next run sees the new commit
    std::fs::write(app.join("src/pay.ts"), "import { retryPayment } from '@acme/checkout-flow';\nexport const retry = (id: string) => retryPayment(id, 2);\n").unwrap();
    git_in(&app, &["commit", "-qam", "fix"]);
    let out = common::strip_ansi(&h.bit(&format!("impact --base HEAD --offline --repo {url}")));
    // (the API changes above still name them: the repo's own lines don't)
    assert!(!out.contains("passes 1 argument") && !out.contains("was removed"), "{out}");
    assert!(out.contains("safe"), "{out}");
}

#[test]
fn an_unreachable_url_is_reported_without_a_prompt() {
    let h = workspace();
    let out = common::strip_ansi(&h.bit(&format!("impact --base HEAD --offline --repo file://{}/no-such-repo", h.root.display())));
    assert!(out.contains("couldn't clone"), "{out}");
}

#[test]
fn without_base_a_never_versioned_workspace_is_measured_from_the_default_branch() {
    let h = workspace();
    // nothing versioned yet: no last version to compare with, so the branch point with the default branch
    let out = common::strip_ansi(&h.bit("impact --offline --repo ../app"));
    assert!(out.contains("PaymentError") && out.contains("breaking"), "{out}");
    assert!(out.contains("src/pay.ts:4"), "{out}");
}
