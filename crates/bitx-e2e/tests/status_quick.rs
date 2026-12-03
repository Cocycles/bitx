//! `bitx status --quick` (legacy's: new and modified components from their files alone), and `bitx status` in a
//! terminal - shown at once, the API verdicts the workspace's TypeScript gives added when they're ready - with its
//! complete output (`--json`, redirected) unchanged.

mod common;

use common::*;
use std::path::PathBuf;

fn ids(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|e| e.as_str().map(str::to_string)).collect()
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
    assert_eq!(ids(&quick["newComponents"]), vec!["my-scope/comp4"], "{quick}");
    assert_eq!(quick.as_object().map(|o| o.len()), Some(2), "only legacy's two fields: {quick}");
    // the full status sees more: comp3's config change, comp1 pending auto-tag
    let full = h.status();
    let modified = ids(&full["modifiedComponents"]);
    assert!(modified.contains(&"my-scope/comp2".to_string()) && modified.contains(&"my-scope/comp3".to_string()), "{full}");
    assert!(ids(&full["autoTagPendingComponents"]).contains(&"my-scope/comp1".to_string()), "{full}");
    // what --quick lists as modified is what the full status lists with file changes
    let with_files: Vec<String> = full["modifiedDetails"].as_array().into_iter().flatten().filter(|d| d["files"].as_array().is_some_and(|f| !f.is_empty())).filter_map(|d| d["id"].as_str().map(String::from)).collect();
    assert_eq!(with_files, ids(&quick["modified"]), "{full}");
}

/// The text views: bitx's, and legacy's under `--classic` - and a workspace with no file changes says so.
#[test]
fn quick_text_views() {
    let h = quick_case();
    let out = h.bit("status --quick");
    assert!(out.contains("MODIFIED") && out.contains("my-scope/comp2"), "{out}");
    assert!(out.contains("NEW") && out.contains("my-scope/comp4"), "{out}");
    assert!(!out.contains("comp3") && !out.contains("comp1"), "files only: {out}");
    let classic = h.bit("status --quick --classic");
    assert!(classic.contains("modified components (files only) (1)\n   › my-scope/comp2"), "{classic}");
    assert!(classic.contains("new components (1)\n   › my-scope/comp4"), "{classic}");

    let clean = Helper::new();
    clean.populate(1);
    clean.bit("tag -m first");
    let out = clean.bit("status --quick --classic");
    assert!(out.contains("no new or modified components (based on file changes only, use \"bit status\" for full check)"), "{out}");
    let out = clean.bit("status --quick");
    assert!(out.contains("no new or modified components"), "{out}");
    let json = clean.json("status --quick");
    assert_eq!(json, serde_json::json!({ "modified": [], "newComponents": [] }));
}

/// A TypeScript package to link into a case's workspace: the one Bit's runtime installs (under `~/.bitx/runtime`).
/// None when there's none - the case is skipped, not failed.
fn typescript() -> Option<PathBuf> {
    let runtime = PathBuf::from(std::env::var("HOME").ok()?).join(".bitx").join("runtime");
    for r in std::fs::read_dir(runtime).ok()?.flatten() {
        let pnpm = r.path().join("node_modules").join(".pnpm");
        for e in std::fs::read_dir(&pnpm).into_iter().flatten().flatten() {
            let ts = e.path().join("node_modules").join("typescript");
            if e.file_name().to_string_lossy().starts_with("typescript@") && ts.join("lib").join("typescript.js").is_file() {
                return Some(ts);
            }
        }
    }
    None
}

/// A workspace with TypeScript linked in, `comps/card` tagged with `src` and then edited to `edited`.
fn typescript_case(src: &str, edited: &str) -> Option<Helper> {
    let Some(ts) = typescript() else {
        eprintln!("skipped: no TypeScript under ~/.bitx/runtime");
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
const CARD_COMPATIBLE: &str = "type Base = { id: string };\nexport type CardProps = Base & { title?: string; onStart?: () => void };\nexport function Card(p: CardProps): string { return p.id; }\n";

/// The output of a live `bitx status` (`BITX_STATUS_LIVE=1`: a terminal's, which a pipe can't be redrawn in - the
/// verdicts come as rows below it).
fn live(h: &Helper) -> String {
    let r = h.run_with("status", &[("BITX_STATUS_LIVE", "1")]);
    assert!(r.ok, "{}", r.out);
    r.out
}

/// Live: the status comes first, the component TypeScript is judging marked as such - then its verdict, the one the
/// complete output gives. A second run has it from the cache: nothing to wait for, one status.
#[test]
fn live_status_shows_the_verdict_typescript_gives_after_the_status() {
    let Some(h) = typescript_case(CARD, CARD_BREAKING) else { return };
    let out = live(&h);
    let (first, rest) = out.split_once("\n API\n").unwrap_or_else(|| panic!("the verdicts follow the status: {out}"));
    assert!(first.contains(" card ") && first.contains("checking API…"), "{out}");
    assert!(!first.contains("breaking"), "syntax left it to review - TypeScript's verdict comes after: {out}");
    assert!(rest.contains(" card ") && rest.contains("⚠ breaking"), "{out}");
    // the complete output gives the same verdict
    let full = h.bit("status");
    assert!(full.contains("⚠ breaking") && !full.contains("checking API"), "{full}");
    let again = live(&h);
    assert!(!again.contains("checking API") && !again.contains("\n API\n"), "{again}");
    assert!(again.contains("⚠ breaking"), "{again}");
}

/// A verdict that clears the change: "checking API…", then compatible - as the complete output says.
#[test]
fn live_status_shows_a_compatible_verdict() {
    let Some(h) = typescript_case(CARD, CARD_COMPATIBLE) else { return };
    let out = live(&h);
    let (first, rest) = out.split_once("\n API\n").unwrap_or_else(|| panic!("{out}"));
    assert!(first.contains("checking API…"), "{out}");
    assert!(rest.contains("api compatible"), "{out}");
    let full = h.bit("status");
    assert!(full.contains("api compatible") && !full.contains("api review") && !full.contains("breaking"), "{full}");
}

/// `--json` is the complete output, verdicts included, whether or not the status is live - and the same on a run
/// that judges and on one that reads the verdict from the cache.
#[test]
fn json_is_complete_and_unchanged() {
    let Some(h) = typescript_case(CARD, CARD_BREAKING) else { return };
    let stdout = |env: &[(&str, &str)]| -> String {
        let out = h.command("status --json").envs(env.iter().copied()).output().unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    let judged = stdout(&[("BITX_STATUS_LIVE", "1")]);
    let cached = stdout(&[]);
    assert_eq!(judged, cached);
    assert!(!judged.contains("checking API"), "{judged}");
    let v: Value = serde_json::from_str(&judged).unwrap();
    let card = v["modifiedDetails"].as_array().unwrap().iter().find(|d| d["id"] == "my-scope/card").cloned().unwrap_or_else(|| panic!("{v}"));
    assert_eq!(card["api"]["bump"], "major", "{card}");
    assert!(card["api"]["changes"].as_array().unwrap().iter().any(|c| c["reason"].as_str().is_some_and(|r| r.contains("(TypeScript)"))), "{card}");
}
