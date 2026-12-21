//! What a tag bumps by the API: an auto-tagged dependent whose own API narrowed through a dependency it imports (its
//! text the same) is bumped like a component that changed itself - against the dependency's old version, with the
//! same rules below 1.0 - and the tag says why. The pull request comment's Bump column (`impact --markdown`, the same
//! renderer) says the version the tag gives. An API that couldn't be worked out stops a tag bumping by it, never
//! reading as "no API change".

use crate::common;

use common::Helper;
use std::path::{Path, PathBuf};

/// TypeScript from `~/.bitx/runtime`'s pnpm store, as Bit's runtime installs it. None: the case is skipped.
fn typescript() -> Option<PathBuf> {
    common::typescript_package()
}

const TOOLTIP: &str = "export interface TooltipProps { placement?: 'top' | 'right' | 'bottom' | 'left'; content?: string }\nexport const DELAY = 400;\n";
const TOOLTIP_NARROWED: &str = "export interface TooltipProps { placement?: 'top' | 'right' | 'bottom'; content?: string }\nexport const DELAY = 400;\n";
/// names the tooltip's props type in its own: narrows with it
const BUTTON: &str = "import type { TooltipProps } from '@my-scope/tooltip';\nexport interface ButtonProps { label: string; tooltip?: Omit<TooltipProps, 'content'> }\nexport function Button(p: ButtonProps): string { return p.label; }\n";
/// imports the tooltip for a value only: its API reads the same
const BADGE: &str = "import { DELAY } from '@my-scope/tooltip';\nexport function badge(n: number): number { return n + DELAY; }\n";

/// A workspace with TypeScript linked in: the tooltip, a button whose props name the tooltip's, and a badge using a
/// tooltip constant - tagged at the versions given (`tag ui/tooltip@1.0.0 …`).
fn workspace(tooltip: &str, button: &str, badge: &str) -> Option<Helper> {
    let Some(ts) = typescript() else {
        common::skipped_without_typescript(module_path!());
        return None;
    };
    let h = Helper::new();
    std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
    common::symlink(&ts, h.ws.join("node_modules").join("typescript")).unwrap();
    h.write("ui/tooltip/index.ts", TOOLTIP);
    h.write("ui/button/index.ts", BUTTON);
    h.write("ui/badge/index.ts", BADGE);
    for c in ["tooltip", "button", "badge"] {
        h.bit(&format!("add ui/{c}"));
    }
    h.bit("link");
    for (c, v) in [("tooltip", tooltip), ("button", button), ("badge", badge)] {
        h.bit(&format!("tag {c} --ver {v} -m first --skip-build"));
    }
    Some(h)
}

fn version(h: &Helper, id: &str) -> String {
    let b = h.bitmap();
    b[id]["version"].as_str().unwrap_or_default().to_string()
}

/// The `◆ <id>  <from> → <to>…` line a tag printed for `id`.
fn tag_line<'a>(out: &'a str, id: &str) -> &'a str {
    out.lines().find(|l| l.contains(&format!("◆ my-scope/{id} ")) || l.contains(&format!("◆ {id} "))).unwrap_or_default()
}

/// Above 1.0: the tooltip's placement narrows (major); the button, auto-tagged, narrows through it - a major too,
/// said with the reason; the badge's API reads the same - a patch.
#[test]
fn a_dependent_narrowed_through_its_dependency_gets_a_major() {
    let Some(h) = workspace("2.0.88", "2.1.20", "1.4.0") else {
        return;
    };
    h.write("ui/tooltip/index.ts", TOOLTIP_NARROWED);
    let out = h.bit("tag -m narrowed --skip-build");
    assert_eq!(version(&h, "tooltip"), "3.0.0", "{out}");
    assert_eq!(version(&h, "button"), "3.0.0", "the button's API narrowed through the tooltip's: {out}");
    assert_eq!(version(&h, "badge"), "1.4.1", "the badge's API reads the same: {out}");
    let button = tag_line(&out, "button");
    assert!(button.contains("dependency bumped") && button.contains("breaking") && button.contains("through `@my-scope/tooltip`"), "{out}");
    assert!(out.contains("API changed through the dependencies tagged with them"), "{out}");
    assert!(!tag_line(&out, "badge").contains("breaking"), "{out}");
}

/// Below 1.0 the same rules as a component's own change: breaking bumps the minor (0.0.71 → 0.1.0, not 0.0.72), and
/// the comment's Bump column (impact --markdown, the PR comment's renderer) gives the versions the tag gives.
#[test]
fn below_one_a_narrowed_dependent_bumps_the_minor_and_the_comment_says_the_tags_version() {
    let Some(h) = workspace("0.1.26", "0.0.71", "0.0.5") else {
        return;
    };
    h.write("ui/tooltip/index.ts", TOOLTIP_NARROWED);
    let md = h.bit("impact tooltip --offline --markdown");
    let row = md.lines().find(|l| l.starts_with("| ") && l.contains("tooltip")).unwrap_or_default().to_string();
    assert!(row.contains("minor · 0.1.26 → 0.2.0") && row.contains("0.x: a breaking change bumps the minor"), "{md}");
    let out = h.bit("tag -m narrowed --skip-build");
    assert_eq!(version(&h, "tooltip"), "0.2.0", "{out}");
    assert!(row.contains(&format!("→ {}", version(&h, "tooltip"))), "the comment's Bump is the tag's version: {row} / {out}");
    assert_eq!(version(&h, "button"), "0.1.0", "{out}");
    assert_eq!(version(&h, "badge"), "0.0.6", "{out}");
}

/// A feature below 1.0 bumps the patch, and the comment says so rather than "minor".
#[test]
fn below_one_a_feature_is_a_patch_in_the_comment_and_the_tag() {
    let Some(h) = workspace("0.1.26", "0.0.71", "0.0.5") else {
        return;
    };
    h.write("ui/tooltip/index.ts", &format!("{TOOLTIP}export function hide(): void {{}}\n"));
    let md = h.bit("impact tooltip --offline --markdown");
    let row = md.lines().find(|l| l.starts_with("| ") && l.contains("tooltip")).unwrap_or_default().to_string();
    assert!(row.contains("patch · 0.1.26 → 0.1.27") && row.contains("0.x: a feature bumps the patch"), "{md}");
    let out = h.bit("tag -m feature --skip-build");
    assert_eq!(version(&h, "tooltip"), "0.1.27", "{out}");
    assert_eq!(version(&h, "button"), "0.0.72", "{out}");
}

/// reads the tooltip as a whole module: its type is the module object's, which grows with an export added
const ALL: &str = "import * as tooltip from '@my-scope/tooltip';\nexport const all: typeof tooltip = tooltip;\n";

/// What the case's bitx logged since `clear_log`.
fn log(h: &Helper) -> String {
    std::fs::read_to_string(h.root.join("home/.bitx/logs/bitx.log")).unwrap_or_default()
}

fn clear_log(h: &Helper) {
    let _ = std::fs::write(h.root.join("home/.bitx/logs/bitx.log"), "");
}

/// A dependency whose change only adds an export (its comments reworded beside), another whose API stays the same:
/// their dependents aren't compared - no old versions written, no TypeScript - and get the patch the full comparison
/// gives them (one reaching the dependency through another dependent too). One reading it as a whole module
/// (`import * as`) still is.
#[test]
fn dependents_of_a_dependency_that_only_added_exports_are_not_compared() {
    let Some(h) = workspace("2.0.88", "2.1.20", "1.4.0") else {
        return;
    };
    h.write("ui/label/index.ts", LABEL);
    h.write("ui/field/index.ts", FIELD);
    h.write("ui/all/index.ts", ALL);
    for c in ["label", "field", "all"] {
        h.bit(&format!("add ui/{c}"));
    }
    h.bit("link");
    for (c, v) in [("label", "1.1.0"), ("field", "0.3.2"), ("all", "1.0.0")] {
        h.bit(&format!("tag {c} --ver {v} -m first --skip-build"));
    }
    h.write("ui/tooltip/index.ts", &format!("// the tooltip: where it shows, and what\n{TOOLTIP}export function hide(): void {{}}\n"));
    // (the label's comment only: its API the same - the field reaches the tooltip through it)
    h.write("ui/label/index.ts", &format!("{LABEL}// a label\n"));
    clear_log(&h);
    let out = h.bit("tag -m feature --skip-build");
    for (id, v) in [("tooltip", "2.1.0"), ("button", "2.1.21"), ("badge", "1.4.1"), ("label", "1.1.1"), ("field", "0.3.3")] {
        assert_eq!(version(&h, id), v, "{id}: {out}");
    }
    assert!(tag_line(&out, "all").contains("dependency bumped"), "{out}");
    let log = log(&h);
    assert!(log.contains("3 dependent(s) not compared: their changed dependencies only added exports"), "{log}");
    assert!(!log.contains("/button written") && !log.contains("/badge written") && !log.contains("/field written"), "{log}");
    assert!(log.contains("/all written"), "the one reading the tooltip whole is compared: {log}");
}

/// A dependency whose change narrows an export (and adds one): every dependent is compared, as before.
#[test]
fn dependents_of_a_narrowed_dependency_are_all_compared() {
    let Some(h) = workspace("2.0.88", "2.1.20", "1.4.0") else {
        return;
    };
    h.write("ui/tooltip/index.ts", &format!("{TOOLTIP_NARROWED}export function hide(): void {{}}\n"));
    clear_log(&h);
    let out = h.bit("tag -m narrowed --skip-build");
    assert_eq!(version(&h, "tooltip"), "3.0.0", "{out}");
    assert_eq!(version(&h, "button"), "3.0.0", "{out}");
    assert_eq!(version(&h, "badge"), "1.4.1", "{out}");
    let log = log(&h);
    assert!(!log.contains("not compared: their changed dependencies only added exports"), "{log}");
    assert!(log.contains("/button written") && log.contains("/badge written"), "{log}");
}

/// `--auto-tag-increment patch` keeps the dependents' patch - and the tag warns that the button's API broke.
#[test]
fn an_auto_tag_increment_given_keeps_its_bump_and_warns() {
    let Some(h) = workspace("2.0.88", "2.1.20", "1.4.0") else {
        return;
    };
    h.write("ui/tooltip/index.ts", TOOLTIP_NARROWED);
    let out = h.bit("tag -m narrowed --skip-build --auto-tag-increment patch");
    assert_eq!(version(&h, "button"), "2.1.21", "{out}");
    assert!(tag_line(&out, "button").contains("⚠"), "{out}");
    assert!(out.contains("with breaking API changes") && out.contains("button"), "{out}");
}

/// A label naming the tooltip's props, a field naming the label's (through it), a card naming the button's: dependents
/// sharing the tooltip's old version, and one reaching it through another dependent.
const LABEL: &str = "import type { TooltipProps } from '@my-scope/tooltip';\nexport interface LabelProps { text: string; hint?: TooltipProps }\nexport function label(p: LabelProps): string { return p.text; }\n";
const FIELD: &str = "import type { LabelProps } from '@my-scope/label';\nimport { DELAY } from '@my-scope/tooltip';\nexport interface FieldProps { label: LabelProps; delay?: number }\nexport function field(p: FieldProps): number { return p.delay ?? DELAY; }\n";
const CARD: &str = "import type { ButtonProps } from '@my-scope/button';\nexport interface CardProps { action: ButtonProps }\nexport function card(p: CardProps): string { return p.action.label; }\n";

/// Each component's version and the line the tag printed for it.
fn tagged(h: &Helper, out: &str, ids: &[&str]) -> Vec<(String, String, String)> {
    ids.iter().map(|id| (id.to_string(), version(h, id), tag_line(out, id).trim().to_string())).collect()
}

/// The dependents' bumps don't depend on what's cached: a tag with no cache (`BITX_NO_CACHE=1`) and one with the
/// caches of an earlier tag of the same change give every component the same version and the same reason - the
/// dependents sharing the tooltip's old version, and the one reaching it through another dependent, included.
#[test]
fn dependent_bumps_are_the_same_cold_and_warm() {
    let Some(h) = workspace("2.0.88", "2.1.20", "1.4.0") else {
        return;
    };
    h.write("ui/label/index.ts", LABEL);
    h.write("ui/field/index.ts", FIELD);
    h.write("ui/card/index.ts", CARD);
    for c in ["label", "field", "card"] {
        h.bit(&format!("add ui/{c}"));
    }
    h.bit("link");
    for (c, v) in [("label", "1.1.0"), ("field", "0.3.2"), ("card", "4.0.1")] {
        h.bit(&format!("tag {c} --ver {v} -m first --skip-build"));
    }
    h.write("ui/tooltip/index.ts", TOOLTIP_NARROWED);
    let ids = ["tooltip", "button", "badge", "label", "field", "card"];
    let cold = h.run_with("tag -m narrowed --skip-build", &[("BITX_NO_CACHE", "1")]);
    assert!(cold.ok, "{}", cold.out);
    let cold_tagged = tagged(&h, &cold.out, &ids);
    let expected = [("tooltip", "3.0.0"), ("button", "3.0.0"), ("badge", "1.4.1"), ("label", "2.0.0"), ("field", "0.4.0"), ("card", "5.0.0")];
    for (id, v) in expected {
        assert_eq!(version(&h, id), v, "{id}: {}", cold.out);
    }
    // the same change tagged again: once to fill the caches, then from them
    h.bit("reset --all --head");
    assert_eq!(version(&h, "card"), "4.0.1", "reset");
    h.bit("tag -m narrowed --skip-build");
    h.bit("reset --all --head");
    let warm = h.bit("tag -m narrowed --skip-build");
    assert_eq!(tagged(&h, &warm, &ids), cold_tagged, "cold:\n{}\nwarm:\n{warm}", cold.out);
}

/// The object of a file of the tooltip's version, by its content's hash (a source's object hash is its sha1).
fn file_object(h: &Helper, content: &str) -> PathBuf {
    use std::io::Write;
    // (fed on stdin: GNU sha1sum escapes a file name with backslashes, a Windows path, and prefixes the hash with `\`)
    let mut child = std::process::Command::new(common::sha1_tool()).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(content.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let hash = String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap_or_default().to_string();
    h.ws.join(".bit").join("objects").join(&hash[..2]).join(&hash[2..])
}

fn remove_api_cache(h: &Helper) {
    let _ = std::fs::remove_dir_all(h.ws.join(".bit").join("cache"));
}

/// A version whose file object is missing can't be compared: the tag bumping by the API stops and says why
/// (nothing found isn't "no API change", tagged as a patch); a release type given tags anyway, saying the API wasn't
/// checked; the report says so too.
#[test]
fn an_api_that_cant_be_worked_out_stops_the_tag() {
    let Some(h) = workspace("2.0.88", "2.1.20", "1.4.0") else {
        return;
    };
    let obj = file_object(&h, TOOLTIP);
    assert!(obj.is_file(), "{}", obj.display());
    std::fs::remove_file(&obj).unwrap();
    remove_api_cache(&h);
    h.write("ui/tooltip/index.ts", TOOLTIP_NARROWED);
    let err = h.fails("tag -m narrowed --skip-build");
    assert!(err.contains("API not checked") && err.contains("missing from the local scope"), "{err}");
    assert_eq!(version(&h, "tooltip"), "2.0.88", "nothing tagged: {err}");
    let md = h.bit("impact tooltip --offline --markdown");
    assert!(md.contains("API not checked"), "{md}");
    assert!(!md.contains("No public API changes"), "{md}");
    let api = h.run("api --diff tooltip");
    assert!(!api.ok || api.out.contains("missing from the local scope"), "{}", api.out);
}

/// An interrupted commit's journal that can't be parsed fails (it was deleted, the commit left half done).
#[test]
fn a_corrupt_journal_fails_instead_of_being_dropped() {
    let h = Helper::new();
    h.write("comps/a/index.ts", "export const a = 1;\n");
    h.bit("add comps/a");
    let journal = h.ws.join(".bit").join("journal.json");
    std::fs::write(&journal, "[{\"from\": \"/x\", \"to\"").unwrap();
    let err = h.fails("status");
    assert!(err.contains("journal") && err.contains("corrupt"), "{err}");
    assert!(journal.is_file(), "the journal is kept");
}

/// A directory of a `--repo` that can't be read is listed as unreadable: "safe" doesn't rest on part of the tree
/// without saying so.
#[cfg(unix)]
#[test]
fn an_unreadable_directory_of_a_repo_is_listed() {
    use std::os::unix::fs::PermissionsExt;
    let Some(h) = workspace("2.0.88", "2.1.20", "1.4.0") else {
        return;
    };
    h.write("ui/tooltip/index.ts", TOOLTIP_NARROWED);
    let repo = h.root.join("consumer");
    std::fs::create_dir_all(repo.join("src").join("locked")).unwrap();
    std::fs::write(repo.join("src").join("ok.ts"), "import type { TooltipProps } from '@my-scope/tooltip';\nexport const p: TooltipProps = {};\n").unwrap();
    std::fs::set_permissions(repo.join("src").join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let v = h.json(&format!("impact tooltip --offline --repo {}", shell(&repo)));
    std::fs::set_permissions(repo.join("src").join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let unreadable = v["consumers"][0]["unreadable"].to_string();
    assert!(unreadable.contains("src/locked"), "{v}");
}

fn shell(p: &Path) -> String {
    common::shell_path(p)
}
