//! `bitx status --quick` (legacy's: new and modified components from their files alone), and `bitx status` never
//! waiting for the workspace's TypeScript: the API verdicts it gave an earlier run from the cache, syntax's for the
//! rest - marked so, and judged in the background for the next status.

use crate::common;

use common::*;
use std::path::PathBuf;

fn ids(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str().map(str::to_string))
        .collect()
}

/// comp1 requires comp2 requires comp3, all tagged; comp1 edited, comp3 given a dependency in its config only, and
/// comp4 added (new).
fn quick_case() -> Helper {
    let h = Helper::new();
    h.populate(3);
    h.bit("tag -m first");
    h.write("comp2/index.js", "const comp3 = require('@my-scope/comp3');\nmodule.exports = () => 'comp2 changed and ' + comp3();");
    h.bit("deps set comp3 lodash@4.17.21");
    h.write("comp4/index.js", "module.exports = () => 'comp4';");
    h.bit("add comp4");
    h
}

/// Legacy's `status --quick --json`: `{ modified, newComponents }` - modified from file contents only (a component
/// changed through its config, or through a dependency, isn't), new being the components without a version.
#[test]
fn quick_lists_new_and_file_modified_components_only() {
    let h = quick_case();
    let quick = h.json("status --quick");
    assert_eq!(ids(&quick["modified"]), vec!["my-scope/comp2"], "{quick}");
    assert_eq!(
        ids(&quick["newComponents"]),
        vec!["my-scope/comp4"],
        "{quick}"
    );
    assert_eq!(
        quick.as_object().map(|o| o.len()),
        Some(2),
        "only legacy's two fields: {quick}"
    );
    // the full status sees more: comp3's config change, comp1 pending auto-tag
    let full = h.status();
    let modified = ids(&full["modifiedComponents"]);
    assert!(
        modified.contains(&"my-scope/comp2".to_string())
            && modified.contains(&"my-scope/comp3".to_string()),
        "{full}"
    );
    assert!(
        ids(&full["autoTagPendingComponents"]).contains(&"my-scope/comp1".to_string()),
        "{full}"
    );
    // what --quick lists as modified is what the full status lists with file changes
    let with_files: Vec<String> = full["modifiedDetails"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["files"].as_array().is_some_and(|f| !f.is_empty()))
        .filter_map(|d| d["id"].as_str().map(String::from))
        .collect();
    assert_eq!(with_files, ids(&quick["modified"]), "{full}");
}

/// The text views: bitx's, and legacy's under `--classic` - and a workspace with no file changes says so.
#[test]
fn quick_text_views() {
    let h = quick_case();
    let out = h.bit("status --quick");
    assert!(
        out.contains("MODIFIED") && out.contains("my-scope/comp2"),
        "{out}"
    );
    assert!(
        out.contains("NEW") && out.contains("my-scope/comp4"),
        "{out}"
    );
    assert!(
        !out.contains("comp3") && !out.contains("comp1"),
        "files only: {out}"
    );
    let classic = h.bit("status --quick --classic");
    assert!(
        classic.contains("modified components (files only) (1)\n   › my-scope/comp2"),
        "{classic}"
    );
    assert!(
        classic.contains("new components (1)\n   › my-scope/comp4"),
        "{classic}"
    );

    let clean = Helper::new();
    clean.populate(1);
    clean.bit("tag -m first");
    let out = clean.bit("status --quick --classic");
    assert!(out.contains("no new or modified components (based on file changes only, use \"bit status\" for full check)"), "{out}");
    let out = clean.bit("status --quick");
    assert!(out.contains("no new or modified components"), "{out}");
    let json = clean.json("status --quick");
    assert_eq!(
        json,
        serde_json::json!({ "modified": [], "newComponents": [] })
    );
}

/// A TypeScript package to link into a case's workspace: the one Bit's runtime installs (under `~/.bitx/runtime`).
/// None when there's none - the case is skipped, not failed.
fn typescript() -> Option<PathBuf> {
    common::typescript_package()
}

/// A workspace with TypeScript linked in, `comps/card` tagged with `src` and then edited to `edited`.
fn typescript_case(src: &str, edited: &str) -> Option<Helper> {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return None;
    };
    let h = Helper::new();
    std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&ts, h.ws.join("node_modules").join("typescript")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&ts, h.ws.join("node_modules").join("typescript")).unwrap();
    h.write("comps/card/index.ts", src);
    h.bit("add comps/card");
    h.bit("tag -m first");
    h.write("comps/card/index.ts", edited);
    Some(h)
}

const CARD: &str = "type Base = { id: string };\nexport type CardProps = Base & { title?: string };\nexport function Card(p: CardProps): string { return p.id; }\n";
const CARD_BREAKING: &str = "type Base = { id: string };\nexport type CardProps = Base & { title: number };\nexport function Card(p: CardProps): string { return p.id; }\n";
#[cfg_attr(windows, allow(dead_code))]
const CARD_COMPATIBLE: &str = "type Base = { id: string };\nexport type CardProps = Base & { title?: string; onStart?: () => void };\nexport function Card(p: CardProps): string { return p.id; }\n";

/// `bitx status --log` outside CI (where it judges the API verdicts the cache lacks in the background): its output.
#[cfg(not(windows))]
fn status_outside_ci(h: &Helper, line: &str) -> String {
    let out = h.command(line).env_remove("CI").output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    common::strip_ansi(&format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}

/// What says the workspace's TypeScript created its programs in this process (`judge_items`' log line).
#[cfg(not(windows))]
const TYPESCRIPT_RAN: &str = "programs created in";

/// The change syntax leaves to review: status shows syntax's verdict at once, marked as being checked, without running
/// TypeScript - which judges it in the background; the next status shows TypeScript's verdict, from the cache.
#[test]
#[cfg(not(windows))]
fn status_never_runs_typescript_and_judges_in_the_background() {
    let Some(h) = typescript_case(CARD, CARD_BREAKING) else {
        return;
    };
    let first = status_outside_ci(&h, "status --log");
    assert!(
        first.contains(" card ")
            && first.contains("? api review")
            && first.contains("(checking types…)"),
        "{first}"
    );
    assert!(
        !first.contains("⚠ breaking"),
        "syntax left it to review: {first}"
    );
    assert!(
        !first.contains(TYPESCRIPT_RAN) && first.contains("pending TypeScript (not run here)"),
        "no TypeScript in status: {first}"
    );
    assert!(
        first.contains("judged by TypeScript in the background (pid"),
        "{first}"
    );
    h.settle();
    let again = status_outside_ci(&h, "status --log");
    assert!(
        again.contains("⚠ breaking") && !again.contains("checking types"),
        "TypeScript's verdict, from the cache: {again}"
    );
    assert!(
        !again.contains(TYPESCRIPT_RAN) && !again.contains("in the background (pid"),
        "nothing left to judge: {again}"
    );
    // CI shows the same cached verdict
    let ci = h.bit("status");
    assert!(ci.contains("⚠ breaking"), "{ci}");
}

/// A verdict that clears the change: review while TypeScript hasn't judged it, then compatible.
#[test]
#[cfg(not(windows))]
fn status_shows_a_compatible_verdict_once_judged() {
    let Some(h) = typescript_case(CARD, CARD_COMPATIBLE) else {
        return;
    };
    let first = status_outside_ci(&h, "status");
    assert!(
        first.contains("? api review") && first.contains("(checking types…)"),
        "{first}"
    );
    h.settle();
    let judged = h.bit("status");
    assert!(
        judged.contains("api compatible")
            && !judged.contains("api review")
            && !judged.contains("breaking"),
        "{judged}"
    );
}

/// In CI status shows syntax's verdict, marked as not checked, and starts nothing in the background (no process left
/// behind a CI step) - as under `BITX_NO_BACKGROUND=1`.
#[test]
#[cfg(not(windows))]
fn ci_status_keeps_the_syntax_verdict_and_starts_nothing() {
    let Some(h) = typescript_case(CARD, CARD_BREAKING) else {
        return;
    };
    let ci = h.bit("status --log");
    assert!(
        ci.contains("? api review") && ci.contains("(types not checked)"),
        "{ci}"
    );
    assert!(
        !ci.contains(TYPESCRIPT_RAN) && !ci.contains("in the background (pid"),
        "{ci}"
    );
    let r = h
        .command("status --log")
        .env_remove("CI")
        .env("BITX_NO_BACKGROUND", "1")
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&r.stdout).to_string() + &String::from_utf8_lossy(&r.stderr);
    assert!(
        !out.contains(TYPESCRIPT_RAN) && !out.contains("in the background (pid"),
        "{out}"
    );
    // a CI that doesn't set `CI` (Jenkins): detected by its own variable
    let r = h
        .command("status --log")
        .env_remove("CI")
        .env("JENKINS_URL", "http://ci.example.com/")
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&r.stdout).to_string() + &String::from_utf8_lossy(&r.stderr);
    assert!(
        out.contains("(types not checked)") && !out.contains("in the background (pid"),
        "{out}"
    );
    assert!(
        !h.ws.join(".bit").join(".bitx-api-refresh.lock").exists(),
        "no refresh started"
    );
}

/// A refresh already running (its lock held) that doesn't cover the component: status starts no second one, and
/// says a later run checks its types.
#[test]
#[cfg(not(windows))]
fn a_running_refresh_is_not_doubled() {
    let Some(h) = typescript_case(CARD, CARD_BREAKING) else {
        return;
    };
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(h.ws.join(".bit").join(".bitx-api-refresh.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let out = status_outside_ci(&h, "status --log");
    assert!(
        out.contains("? api review") && out.contains("(types checked next run)"),
        "{out}"
    );
    assert!(
        !out.contains("in the background (pid") && !out.contains(TYPESCRIPT_RAN),
        "{out}"
    );
    drop(lock);
}

/// `--json` keeps its shape: syntax's verdict before TypeScript judged the change, TypeScript's after - the same keys.
#[test]
#[cfg(not(windows))]
fn json_shows_the_cached_verdict_in_the_same_shape() {
    let Some(h) = typescript_case(CARD, CARD_BREAKING) else {
        return;
    };
    let card = |v: &Value| {
        v["modifiedDetails"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == "my-scope/card")
            .cloned()
            .unwrap_or_else(|| panic!("{v}"))
    };
    let out = h
        .command("status --json")
        .env_remove("CI")
        .output()
        .unwrap();
    let before: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(card(&before)["api"]["bump"], "review", "{before}");
    assert_eq!(card(&before)["api"]["typesChecked"], false, "{before}");
    h.settle();
    let after = h.status();
    assert_eq!(card(&after)["api"]["bump"], "major", "{after}");
    assert_eq!(card(&after)["api"]["typesChecked"], true, "{after}");
    assert!(
        card(&after)["api"]["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["reason"]
                .as_str()
                .is_some_and(|r| r.contains("(TypeScript)"))),
        "{after}"
    );
    let keys = |v: &Value| {
        v.as_object()
            .map(|o| o.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
    };
    assert_eq!(keys(&before), keys(&after));
    assert_eq!(keys(&card(&before)), keys(&card(&after)));
}

/// Windows: the background refresh isn't used yet - status judges with TypeScript itself, as before: TypeScript's
/// verdict at once, no "checking types" hint, no `typesChecked` field (the JSON as before).
#[test]
#[cfg(windows)]
fn windows_status_judges_with_typescript_inline() {
    let Some(h) = typescript_case(CARD, CARD_BREAKING) else {
        return;
    };
    let out = h.bit("status");
    assert!(
        out.contains("⚠ breaking")
            && !out.contains("checking types")
            && !out.contains("types not checked"),
        "{out}"
    );
    let v = h.status();
    let card = v["modifiedDetails"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == "my-scope/card")
        .cloned()
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(card["api"]["bump"], "major", "{card}");
    assert!(card["api"].get("typesChecked").is_none(), "{card}");
}
