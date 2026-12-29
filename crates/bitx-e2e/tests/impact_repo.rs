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
    // (no TypeScript here: syntax finds each use, and can't tell whether it breaks - said first)
    assert!(out.contains("TypeScript didn't run") && out.contains("review · 3 uses to check"), "{out}");
    // the import of the removed export, its use as a type, and the call passing one argument
    assert!(out.contains("src/pay.ts:1,3") && out.contains("`PaymentError` was removed"), "{out}");
    assert!(out.contains("src/pay.ts:4") && out.contains("passes 1 argument"), "{out}");
    // a namespace call passing both arguments, and a require of what didn't change: nothing found - by syntax alone,
    // so not said to be safe
    assert!(!out.contains("admin.tsx") && !out.contains("misc.js:"), "{out}");
    assert!(out.contains("2 other files use the package: nothing found by syntax") && !out.contains("safely"), "{out}");
    // (installed and built code isn't read: the TypeScript line names `node_modules` only as where it looked)
    assert!(!out.contains("node_modules/@acme") && !out.contains("dist/"), "{out}");
}

/// `--markdown`: the same report for a pull request - the verdict, the API changes' table, each repository once with
/// a line per reason and its uses' full locations, and the signatures as diffs.
#[test]
fn markdown_is_the_pull_request_report() {
    let h = workspace();
    let md = h.bit("impact --base HEAD --offline --repo ../app --markdown");
    assert!(md.starts_with("### 🔴 2 API changes · 2 breaking (major)\n"), "{md}");
    assert!(md.contains("| Component | Change | Verdict | Bump |") && md.contains("`PaymentError` "), "{md}");
    // (no TypeScript here: said first, and what syntax found is to review - never "Breaks")
    assert!(md.contains("> ⚠️ TypeScript didn't run (TypeScript isn't installed for this repository: not in its `node_modules`, the pnpm store (`node_modules/.pnpm`) or the directories above): syntax only, can't tell what breaks\n\n⚠️ **May break `../app`** · 3 uses\n\n- can't tell without a type check: `PaymentError` was removed · 2 uses: `src/pay.ts:1`, `src/pay.ts:3`\n"), "{md}");
    assert!(md.contains("- `retryPayment`: can't tell without a type check: passes 1 argument"), "{md}");
    assert_eq!(md.matches("**May break `../app`**").count(), 1, "the repository once: {md}");
    assert!(!md.contains("**Breaks"), "{md}");
    assert!(md.contains("```diff\n- retryPayment(orderId: string): Promise<boolean>\n+ retryPayment(orderId: string, attempts: number): Promise<boolean>\n```"), "{md}");
    assert!(!md.contains('\x1b'), "no terminal colors: {md}");
}

#[test]
fn json_has_each_use() {
    let h = workspace();
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = &v["consumers"][0];
    assert_eq!(c["target"], "../app");
    let uses: Vec<(String, u64, String)> = c["uses"].as_array().unwrap().iter().filter(|u| u["verdict"] != "safe").map(|u| (u["file"].as_str().unwrap().to_string(), u["line"].as_u64().unwrap(), u["export"].as_str().unwrap().to_string())).collect();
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

/// A change with no API change (an implementation edited) to a package the repository imports, with no TypeScript to
/// check it: the repository imports the changed package and nothing was found, but nothing was type-checked - "not
/// checked", never "safe", and never "doesn't import what changed": the files importing it counted (the verdict and
/// the counts agree, in the terminal, the JSON and the pull request's markdown).
#[test]
fn a_repo_importing_a_change_without_an_api_change_and_no_typescript_is_not_checked() {
    let h = workspace();
    h.write("packages/checkout-flow/index.ts", "export interface PaymentError { code: string }\nexport function retryPayment(orderId: string): Promise<boolean> { return Promise.resolve(orderId !== ''); }\nexport function other(): number { return 2; }\n");
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline --repo ../app"));
    assert!(!out.contains("doesn't import what changed"), "{out}");
    assert!(out.contains("not checked · 3 files import the package, none of them type-checked") && !out.contains("safe"), "{out}");
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = &v["consumers"][0];
    assert_eq!((c["filesUsing"].as_u64(), c["filesSafe"].as_u64()), (Some(3), Some(3)), "{v}");
    assert_eq!((c["verdict"].as_str(), c["confidence"].as_str()), (Some("not-checked"), Some("syntax-only")), "{v}");
    let md = h.bit("impact --base HEAD --offline --repo ../app --markdown");
    assert!(md.contains("not checked: 3 files import the package, none of them type-checked") && !md.contains("is safe") && !md.contains("doesn't import"), "{md}");
}

/// A repository importing only a subpath of the changed package (`@acme/checkout-flow/sub`), judged by syntax alone:
/// it imports the package - counted, not checked - not "doesn't import what changed".
#[test]
fn a_subpath_import_of_a_changed_package_is_an_import() {
    let h = workspace();
    h.write("packages/checkout-flow/index.ts", "export interface PaymentError { code: string }\nexport function retryPayment(orderId: string): Promise<boolean> { return Promise.resolve(orderId !== ''); }\nexport function other(): number { return 2; }\n");
    let sub = h.root.join("sub");
    std::fs::create_dir_all(sub.join("src")).unwrap();
    std::fs::write(sub.join("src/a.ts"), "import { helper } from '@acme/checkout-flow/sub';\nexport const a = helper;\n").unwrap();
    let r = h.run_with("impact --base HEAD --offline --repo ../sub --json", &[("BITX_IMPACT_TYPESCRIPT", "off")]);
    assert!(r.ok, "{}", r.out);
    let v: serde_json::Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap();
    assert_eq!((v["consumers"][0]["filesUsing"].as_u64(), v["consumers"][0]["filesSafe"].as_u64()), (Some(1), Some(1)), "{v}");
    let r = h.run_with("impact --base HEAD --offline --repo ../sub", &[("BITX_IMPACT_TYPESCRIPT", "off")]);
    let out = common::strip_ansi(&r.out);
    assert!(!out.contains("doesn't import what changed") && out.contains("not checked · 1 file imports the package") && out.contains("TypeScript didn't run"), "{out}");
}

/// Three changed packages, `web` → `menu` → `dough`: within the changes, dough is used by menu and only reached by
/// web, through menu - web doesn't import dough, so it isn't listed as using it.
#[test]
fn within_the_changes_a_component_reached_through_another_is_not_said_to_use_it() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    let pkg = |name: &str, deps: &[&str], src: &str| {
        let deps: serde_json::Map<String, serde_json::Value> = deps.iter().map(|d| (format!("@acme/{d}"), json!("workspace:*"))).collect();
        h.write(&format!("packages/{name}/package.json"), &json!({ "name": format!("@acme/{name}"), "version": "1.0.0", "main": "index.ts", "dependencies": deps }).to_string());
        h.write(&format!("packages/{name}/index.ts"), src);
    };
    pkg("dough", &[], "export const flour = 1;\n");
    pkg("menu", &["dough"], "import { flour } from '@acme/dough';\nexport const menu = flour;\n");
    pkg("web", &["menu"], "import { menu } from '@acme/menu';\nexport const page = menu;\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    for (name, src) in [("dough", "export const flour = 2;\n"), ("menu", "import { flour } from '@acme/dough';\nexport const menu = flour + 1;\n"), ("web", "import { menu } from '@acme/menu';\nexport const page = menu + 1;\n")] {
        h.write(&format!("packages/{name}/index.ts"), src);
    }
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline"));
    let line = out.lines().find(|l| l.trim_start().starts_with("general/dough") && l.contains("used by")).unwrap_or_else(|| panic!("{out}"));
    assert!(line.contains("used by general/menu ·") && line.contains("reached by general/web through general/menu"), "{out}");
    let v = h.json("impact --base HEAD --offline");
    let through: Vec<(String, String, String)> = v["withinThrough"].as_object().into_iter().flatten().flat_map(|(seed, m)| m.as_object().unwrap().iter().map(move |(u, via)| (seed.clone(), u.clone(), via.as_str().unwrap().to_string()))).collect();
    assert!(through.len() == 1 && through[0].0.ends_with("dough") && through[0].1.ends_with("web") && through[0].2.ends_with("menu"), "{v}");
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
    // (nothing found - by syntax: no TypeScript here)
    assert!(out.contains("not checked"), "{out}");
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

// ---------------------------------------------------------------- --fail-on

/// The fixtures `--fail-on` is read against: the `workspace()` changes (2 breaking, `../app` to review), a return type
/// changed alone (1 to review, `../app` to review), an implementation edited (no API change, `../app` not checked),
/// an export added (a feature, `../other` not importing it), and the last with a repository that can't be read
/// (unknown, as not checked).
fn fail_on_fixture(kind: &str) -> (Helper, &'static str) {
    let h = workspace();
    let index = "packages/checkout-flow/index.ts";
    match kind {
        "breaking" => (h, "../app"),
        "review" => {
            h.write(index, "export interface PaymentError { code: string }\nexport function retryPayment(orderId: string): Promise<string> { return Promise.resolve(orderId); }\nexport function other(): number { return 1; }\n");
            (h, "../app")
        }
        "not-checked" => {
            h.write(index, "export interface PaymentError { code: string }\nexport function retryPayment(orderId: string): Promise<boolean> { return Promise.resolve(orderId !== ''); }\nexport function other(): number { return 2; }\n");
            (h, "../app")
        }
        "clean" | "unknown" => {
            h.write(index, "export interface PaymentError { code: string }\nexport function retryPayment(orderId: string): Promise<boolean> { return Promise.resolve(true); }\nexport function other(): number { return 1; }\nexport function added(): number { return 3; }\n");
            let other = h.root.join("other");
            std::fs::create_dir_all(other.join("src")).unwrap();
            std::fs::write(other.join("src/a.ts"), "export const a = 1;\n").unwrap();
            (h, if kind == "clean" { "../other" } else { "../nowhere" })
        }
        _ => unreachable!(),
    }
}

/// `--fail-on` on each fixture: never (the default) always exits 0; breaking exits 1 on a breaking change (or a
/// consumer that breaks); review also on a change or consumer to review, one nothing was type-checked in, and one
/// that couldn't be read. The report is the same, a final line saying what failed.
#[test]
fn fail_on_exits_1_by_the_level_reached() {
    // (fixture, the failing line under breaking, under review)
    let cases: [(&str, Option<&str>, Option<&str>); 5] = [
        ("breaking", Some("failing: 2 breaking (--fail-on breaking)"), Some("failing: 2 breaking, 1 review (--fail-on review)")),
        ("review", None, Some("failing: 2 review (--fail-on review)")),
        ("not-checked", None, Some("failing: 1 not-checked (--fail-on review)")),
        ("clean", None, None),
        ("unknown", None, Some("failing: 1 not-checked (--fail-on review)")),
    ];
    for (kind, breaking, review) in cases {
        let (h, repo) = fail_on_fixture(kind);
        let line = format!("impact --base HEAD --offline --repo {repo}");
        let plain = h.run(&line);
        assert!(plain.ok, "{kind}: no --fail-on exits 0\n{}", plain.out);
        assert!(!plain.out.contains("failing:"), "{kind}: {}", plain.out);
        let never = h.run(&format!("{line} --fail-on never"));
        assert!(never.ok, "{kind}: --fail-on never exits 0\n{}", never.out);
        // (the header's timing aside)
        assert_eq!(never.out.lines().skip(1).collect::<Vec<_>>(), plain.out.lines().skip(1).collect::<Vec<_>>(), "{kind}: the same report");
        for (level, expected) in [("breaking", breaking), ("review", review)] {
            let r = h.run(&format!("{line} --fail-on {level}"));
            match expected {
                Some(want) => {
                    assert!(!r.ok, "{kind} --fail-on {level} exits 1\n{}", r.out);
                    let last = r.out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default();
                    assert_eq!(last.trim_start().trim_start_matches('✖').trim(), want, "{kind} --fail-on {level}\n{}", r.out);
                    assert_eq!(r.out.matches("failing:").count(), 1, "{}", r.out);
                }
                None => {
                    assert!(r.ok, "{kind} --fail-on {level} exits 0\n{}", r.out);
                    assert!(!r.out.contains("failing:"), "{kind} --fail-on {level}\n{}", r.out);
                }
            }
        }
    }
}

/// `--json` and `--markdown` with a policy that fails: stdout is the document alone (parsed as before), the failing
/// line is on stderr, and the exit is 1.
#[test]
fn fail_on_keeps_json_and_markdown_stdout_the_document() {
    let (h, repo) = fail_on_fixture("breaking");
    for format in ["--json", "--markdown"] {
        let out = h.command(&format!("impact --base HEAD --offline --repo {repo} --fail-on breaking {format}")).output().unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(!out.status.success(), "{format}: exits 1\n{stdout}\n{stderr}");
        assert!(!stdout.contains("failing:"), "{format}: {stdout}");
        assert!(stderr.lines().any(|l| l == "failing: 2 breaking (--fail-on breaking)"), "{format}: {stderr}");
        if format == "--json" {
            let v: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("stdout isn't JSON alone: {e}\n{stdout}"));
            assert_eq!(v["consumers"][0]["verdict"], "review", "{v}");
        } else {
            assert!(stdout.starts_with("### 🔴 2 API changes · 2 breaking (major)\n"), "{stdout}");
        }
    }
}
