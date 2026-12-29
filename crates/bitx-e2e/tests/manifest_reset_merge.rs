//! A manifest-mode workspace (bit.lock, no .bitmap) undoing its own work: `bitx reset` puts back the versions a tag
//! wrote into the manifests (pyproject.toml, package.json, Cargo.toml and Cargo.lock, pom.xml, and the pins other
//! packages have on them) without touching what was edited since, and `reset --soft` those of a soft tag; `lane
//! merge` saves bit.lock and the lane state for `lane merge-abort`, which puts the workspace back.

use crate::common;

use common::Helper;
use serde_json::{json, Value};

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap() + "\n"
}

/// What `bitx init` writes in a new workspace: it takes Python and Java components.
fn enable_languages(h: &Helper) {
    let ws = h.read("workspace.jsonc");
    let edited = ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\", \"java\"],", 1);
    assert_ne!(ws, edited, "no teambit.workspace/workspace in {ws}");
    h.write("workspace.jsonc", &edited);
}

fn commit(h: &Helper) {
    h.git(&["init", "-q"]);
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "init"]);
}

const MONEY: &str = "[project]\nname = \"acme-money\"\nversion = \"1.2.0\" # the release\n";
const BILLING: &str = "[project]\nname = \"billing\"\nversion = \"0.1.0\"\ndependencies = [\n  \"acme-money==1.2.0\",\n]\n";

/// Two Python projects (a uv workspace): `acme-money` 1.2.0 and `billing` pinning it at `==1.2.0`. Committed.
fn python_workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    enable_languages(&h);
    h.write("pyproject.toml", "[tool.uv.workspace]\nmembers = [\"py/*\"]\n");
    h.write("py/money/pyproject.toml", MONEY);
    h.write("py/money/src/acme_money/__init__.py", "def fmt(amount: int) -> str:\n    return f\"${amount}\"\n");
    h.write("py/billing/pyproject.toml", BILLING);
    h.write("py/billing/billing/__init__.py", "from acme_money import fmt\n\n\ndef invoice() -> str:\n    return fmt(3)\n");
    commit(&h);
    h
}

fn lock_version(h: &Helper, dir: &str) -> String {
    let lock = h.read("bit.lock");
    let v: Value = serde_json::from_str(&lock[lock.find('{').unwrap()..]).unwrap();
    v["components"][dir]["version"].as_str().unwrap_or_default().to_string()
}

#[test]
fn reset_puts_back_the_pyproject_versions_a_tag_wrote() {
    let h = python_workspace();
    // a first tag continues the manifest's version: 1.2.0 is the last release, the tag is the next one
    h.bit("tag -m first");
    assert!(h.read("py/money/pyproject.toml").contains("version = \"1.2.1\" # the release"));
    assert!(h.read("py/billing/pyproject.toml").contains("\"acme-money==1.2.1\""));
    let out = common::strip_ansi(&h.bit("reset --all"));
    assert_eq!(h.read("py/money/pyproject.toml"), MONEY);
    assert_eq!(h.read("py/billing/pyproject.toml"), BILLING);
    assert!(!out.contains("your files are unchanged:"), "{out}");
    assert!(out.contains("py/money/pyproject.toml") && out.contains("py/billing/pyproject.toml"), "{out}");
    assert_eq!(lock_version(&h, "py/money"), "");
    // the next tag starts again from the manifest's version
    let out = h.bit("tag -m again");
    assert!(out.contains("1.2.1"), "{out}");
    assert!(h.read("py/money/pyproject.toml").contains("version = \"1.2.1\""));
}

#[test]
fn reset_keeps_what_was_edited_in_a_manifest_after_the_tag() {
    let h = python_workspace();
    h.bit("tag -m first");
    // a dependency added after the tag: the file isn't as the tag left it, only its version goes back
    let edited = h.read("py/money/pyproject.toml").replace("# the release\n", "# the release\ndependencies = [\"attrs>=23\"]\n");
    h.write("py/money/pyproject.toml", &edited);
    h.bit("reset --all");
    assert_eq!(h.read("py/money/pyproject.toml"), "[project]\nname = \"acme-money\"\nversion = \"1.2.0\" # the release\ndependencies = [\"attrs>=23\"]\n");
    // (billing's file was as the tag left it: back whole)
    assert_eq!(h.read("py/billing/pyproject.toml"), BILLING);
}

#[test]
fn reset_keeps_a_manifest_version_changed_after_the_tag() {
    let h = python_workspace();
    h.bit("tag -m first");
    let edited = h.read("py/money/pyproject.toml").replace("1.2.1", "5.0.0");
    h.write("py/money/pyproject.toml", &edited);
    let out = common::strip_ansi(&h.bit("reset --all"));
    assert!(h.read("py/money/pyproject.toml").contains("version = \"5.0.0\""));
    assert!(out.contains("my-scope/acme-money: its manifest says 5.0.0, changed since the tag: left as is"), "{out}");
}

#[test]
fn reset_of_the_latest_tag_puts_back_the_one_before() {
    let h = python_workspace();
    h.bit("tag -m first");
    h.write("py/money/src/acme_money/__init__.py", "def fmt(amount: int) -> str:\n    return f\"USD {amount}\"\n");
    h.bit("tag -m second --patch");
    assert!(h.read("py/money/pyproject.toml").contains("version = \"1.2.2\""));
    // --head: the latest tag only, back to the first's version
    h.bit("reset --all --head");
    assert!(h.read("py/money/pyproject.toml").contains("version = \"1.2.1\" # the release"));
    assert!(h.read("py/billing/pyproject.toml").contains("\"acme-money==1.2.1\""));
    // then the first
    h.bit("reset --all");
    assert_eq!(h.read("py/money/pyproject.toml"), MONEY);
    assert_eq!(h.read("py/billing/pyproject.toml"), BILLING);
}

#[test]
fn reset_of_one_package_leaves_the_others_tag_in_its_files() {
    let h = python_workspace();
    h.bit("tag -m first");
    // (billing's tag depends on money's: --force)
    h.bit("reset my-scope/acme-money --force");
    // money's version and billing's pin on it go back; billing's own version stays its tag's
    assert_eq!(h.read("py/money/pyproject.toml"), MONEY);
    let billing = h.read("py/billing/pyproject.toml");
    assert!(billing.contains("\"acme-money==1.2.0\"") && billing.contains("version = \"0.1.1\""), "{billing}");
}

#[test]
fn reset_puts_back_package_json_versions_and_ranges() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &pretty(&json!({ "name": "root", "private": true, "workspaces": ["packages/*"] })));
    let a = pretty(&json!({ "name": "a", "version": "1.4.2", "main": "index.js" }));
    let b = pretty(&json!({ "name": "b", "version": "2.0.0", "main": "index.js", "dependencies": { "a": "1.4.2" } }));
    h.write("packages/a/package.json", &a);
    h.write("packages/a/index.js", "export const a = 1;\n");
    h.write("packages/b/package.json", &b);
    h.write("packages/b/index.js", "import { a } from 'a';\nexport const b = a + 1;\n");
    commit(&h);
    h.bit("tag -m first");
    assert!(h.read("packages/a/package.json").contains("\"1.4.3\""));
    h.bit("reset --all");
    assert_eq!(h.read("packages/a/package.json"), a);
    assert_eq!(h.read("packages/b/package.json"), b);
}

#[test]
fn reset_puts_back_cargo_versions_and_the_lock() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    let x = "[package]\nname = \"x\"\nversion = \"0.3.1\" # the release\nedition = \"2021\"\n";
    let y = "[package]\nname = \"y\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\nx = { path = \"../x\", version = \"=0.3.1\" }\n";
    let lock = "# This file is automatically @generated by Cargo.\nversion = 4\n\n[[package]]\nname = \"x\"\nversion = \"0.3.1\"\n\n[[package]]\nname = \"y\"\nversion = \"1.0.0\"\ndependencies = [\n \"x\",\n]\n";
    h.write("crates/x/Cargo.toml", x);
    h.write("crates/x/src/lib.rs", "pub fn x() -> i32 { 1 }\n");
    h.write("crates/y/Cargo.toml", y);
    h.write("crates/y/src/lib.rs", "pub fn y() -> i32 { x::x() + 1 }\n");
    h.write("Cargo.lock", lock);
    commit(&h);
    h.bit("tag -m first");
    assert!(h.read("crates/x/Cargo.toml").contains("version = \"0.3.2\""));
    assert!(h.read("Cargo.lock").contains("version = \"0.3.2\""), "{}", h.read("Cargo.lock"));
    h.bit("reset --all");
    assert_eq!(h.read("crates/x/Cargo.toml"), x);
    assert_eq!(h.read("crates/y/Cargo.toml"), y);
    assert_eq!(h.read("Cargo.lock"), lock);
}

#[test]
fn reset_puts_back_pom_versions_and_the_pins_on_them() {
    let h = Helper::new();
    h.remove(".bitmap");
    enable_languages(&h);
    h.write("pom.xml", "<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n  <modelVersion>4.0.0</modelVersion>\n  <groupId>com.acme</groupId>\n  <artifactId>shop</artifactId>\n  <version>1.0.0</version>\n  <packaging>pom</packaging>\n  <modules>\n    <module>libs/money</module>\n    <module>services/billing</module>\n  </modules>\n</project>\n");
    let parent = "<parent><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version><relativePath>../../pom.xml</relativePath></parent>";
    let money = format!("<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n  <modelVersion>4.0.0</modelVersion>\n  {parent}\n  <artifactId>money</artifactId>\n  <version>0.3.1</version> <!-- the release -->\n</project>\n");
    let billing = format!("<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n  <modelVersion>4.0.0</modelVersion>\n  {parent}\n  <artifactId>billing</artifactId>\n  <dependencies>\n    <dependency><groupId>com.acme</groupId><artifactId>money</artifactId><version>0.3.1</version></dependency>\n  </dependencies>\n</project>\n");
    h.write("libs/money/pom.xml", &money);
    h.write("libs/money/src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money {\n    public static String fmt(int amount) { return \"$\" + amount; }\n}\n");
    h.write("services/billing/pom.xml", &billing);
    h.write("services/billing/src/main/java/com/acme/billing/Billing.java", "package com.acme.billing;\n\npublic class Billing {\n    public static void main(String[] args) { System.out.println(com.acme.money.Money.fmt(3)); }\n}\n");
    commit(&h);
    h.bit("tag -m first");
    assert!(h.read("libs/money/pom.xml").contains("<version>0.3.2</version>"));
    h.bit("reset --all");
    assert_eq!(h.read("libs/money/pom.xml"), money);
    assert_eq!(h.read("services/billing/pom.xml"), billing);
}

/// npm packages `a` 1.4.2 and `b` 2.0.0 pinning it exactly (`"a": "1.4.2"`), and `c` 3.0.0 on its own; committed
fn npm_workspace(h: Helper) -> (Helper, String, String, String) {
    h.remove(".bitmap");
    h.write("package.json", &pretty(&json!({ "name": "root", "private": true, "workspaces": ["packages/*"] })));
    let a = pretty(&json!({ "name": "a", "version": "1.4.2", "main": "index.js" }));
    let b = pretty(&json!({ "name": "b", "version": "2.0.0", "description": "b", "main": "index.js", "dependencies": { "a": "1.4.2" } }));
    let c = pretty(&json!({ "name": "c", "version": "3.0.0", "main": "index.js" }));
    h.write("packages/a/package.json", &a);
    h.write("packages/a/index.js", "export const a = 1;\n");
    h.write("packages/b/package.json", &b);
    h.write("packages/b/index.js", "import { a } from 'a';\nexport const b = a + 1;\n");
    h.write("packages/c/package.json", &c);
    h.write("packages/c/index.js", "export const c = 3;\n");
    commit(&h);
    (h, a, b, c)
}

/// a whole-tag reset: the pin in a dependent's package.json edited since the tag goes back too
#[test]
fn dependent_edited_pin_goes_back() {
    let (h, a, _, _) = npm_workspace(Helper::new());
    h.bit("tag -m first");
    assert!(h.read("packages/b/package.json").contains("\"a\": \"1.4.3\""), "{}", h.read("packages/b/package.json"));
    let edited = h.read("packages/b/package.json").replace("\"description\": \"b\"", "\"description\": \"edited\"");
    h.write("packages/b/package.json", &edited);
    h.bit("reset --all");
    assert_eq!(h.read("packages/a/package.json"), a);
    let b = h.read("packages/b/package.json");
    assert!(b.contains("\"a\": \"1.4.2\"") && b.contains("\"version\": \"2.0.0\"") && b.contains("\"description\": \"edited\""), "{b}");
}

/// a whole-tag reset: a Cargo.lock edited since the tag still gets the crate's version back (cargo --locked)
#[test]
fn cargo_lock_changed_after_tag() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    let x = "[package]\nname = \"x\"\nversion = \"0.3.1\"\nedition = \"2021\"\n";
    h.write("crates/x/Cargo.toml", x);
    h.write("crates/x/src/lib.rs", "pub fn x() -> i32 { 1 }\n");
    h.write("Cargo.lock", "# This file is automatically @generated by Cargo.\nversion = 4\n\n[[package]]\nname = \"x\"\nversion = \"0.3.1\"\n");
    commit(&h);
    h.bit("tag -m first");
    assert!(h.read("Cargo.lock").contains("version = \"0.3.2\""), "{}", h.read("Cargo.lock"));
    let lock = h.read("Cargo.lock") + "\n[[package]]\nname = \"itoa\"\nversion = \"1.0.11\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    h.write("Cargo.lock", &lock);
    h.bit("reset --all");
    assert_eq!(h.read("crates/x/Cargo.toml"), x);
    let lock = h.read("Cargo.lock");
    assert!(lock.contains("name = \"x\"\nversion = \"0.3.1\"") && lock.contains("name = \"itoa\""), "{lock}");
}

/// a whole-tag reset: the crate's Cargo.lock version set by hand since stays, and another crate's line at the tag's
/// version isn't taken for it
#[test]
fn cargo_lock_another_crate_at_the_tags_version_is_left_alone() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    let x = "[package]\nname = \"x\"\nversion = \"0.3.1\"\nedition = \"2021\"\n";
    h.write("crates/x/Cargo.toml", x);
    h.write("crates/x/src/lib.rs", "pub fn x() -> i32 { 1 }\n");
    h.write("Cargo.lock", "# This file is automatically @generated by Cargo.\nversion = 4\n\n[[package]]\nname = \"x\"\nversion = \"0.3.1\"\n");
    commit(&h);
    h.bit("tag -m first");
    assert!(h.read("Cargo.lock").contains("name = \"x\"\nversion = \"0.3.2\""), "{}", h.read("Cargo.lock"));
    let lock = "# This file is automatically @generated by Cargo.\nversion = 4\n\n[[package]]\nname = \"w\"\nversion = \"0.3.2\"\n\n[[package]]\nname = \"x\"\nversion = \"0.4.0\"\n";
    h.write("Cargo.lock", lock);
    h.bit("reset --all");
    assert_eq!(h.read("crates/x/Cargo.toml"), x);
    assert_eq!(h.read("Cargo.lock"), lock);
}

/// a tag's packages reset one at a time: the dependent first, then its dependency - its pin follows
#[test]
fn partial_resets_in_sequence() {
    let (h, a, b, c) = npm_workspace(Helper::new());
    h.bit("tag -m first");
    h.bit("reset my-scope/b");
    assert!(h.read("packages/b/package.json").contains("\"version\": \"2.0.0\""), "{}", h.read("packages/b/package.json"));
    h.bit("reset my-scope/a");
    assert_eq!(h.read("packages/a/package.json"), a);
    assert_eq!(h.read("packages/b/package.json"), b);
    h.bit("reset my-scope/c");
    assert_eq!(h.read("packages/c/package.json"), c);
}

/// a tag of a and c, a exported alone, another tag (of b): the first tag's record stays for c, which a reset still
/// puts back - and a's file, exported, isn't touched
#[test]
fn partial_export_then_tag_then_reset() {
    let (h, _, _, c) = npm_workspace(Helper::with_remote("acme"));
    h.bit("tag acme/a acme/c --skip-auto-tag -m first");
    assert!(h.read("packages/c/package.json").contains("\"version\": \"3.0.1\""));
    h.bit("export acme/a");
    h.write("packages/b/index.js", "import { a } from 'a';\nexport const b = a + 2;\n");
    h.bit("tag acme/b -m second");
    h.bit("reset acme/c");
    assert_eq!(h.read("packages/c/package.json"), c);
    assert!(h.read("packages/a/package.json").contains("\"version\": \"1.4.3\""), "a was exported at 1.4.3: {}", h.read("packages/a/package.json"));
}

/// `tag --soft` writes the versions it plans; `reset --soft` drops the plan and puts them back
#[test]
fn reset_soft_puts_back_the_versions_a_soft_tag_wrote() {
    let h = python_workspace();
    h.bit("tag --soft -m planned");
    assert!(h.read("py/money/pyproject.toml").contains("version = \"1.2.1\" # the release"));
    assert!(h.read("py/billing/pyproject.toml").contains("\"acme-money==1.2.1\""));
    let out = common::strip_ansi(&h.bit("reset --soft"));
    assert_eq!(h.read("py/money/pyproject.toml"), MONEY);
    assert_eq!(h.read("py/billing/pyproject.toml"), BILLING);
    assert!(out.contains("py/money/pyproject.toml"), "{out}");
}

/// a second soft tag over the first: `reset --soft` puts back what was there before both
#[test]
fn reset_soft_after_two_soft_tags_puts_back_the_original() {
    let h = python_workspace();
    h.bit("tag --soft -m planned");
    h.bit("tag --soft --minor -m revised");
    assert!(h.read("py/money/pyproject.toml").contains("version = \"1.3.0\""), "{}", h.read("py/money/pyproject.toml"));
    h.bit("reset --soft");
    assert_eq!(h.read("py/money/pyproject.toml"), MONEY);
    assert_eq!(h.read("py/billing/pyproject.toml"), BILLING);
}

/// edits after the soft tag stay; a version changed since stays, with a warning
#[test]
fn reset_soft_keeps_edits_and_changed_versions() {
    let h = python_workspace();
    h.bit("tag --soft -m planned");
    let money = h.read("py/money/pyproject.toml").replace("# the release\n", "# the release\ndependencies = [\"attrs>=23\"]\n");
    h.write("py/money/pyproject.toml", &money);
    let billing = h.read("py/billing/pyproject.toml").replace("0.1.1", "0.9.0");
    h.write("py/billing/pyproject.toml", &billing);
    let out = common::strip_ansi(&h.bit("reset --soft"));
    assert_eq!(h.read("py/money/pyproject.toml"), "[project]\nname = \"acme-money\"\nversion = \"1.2.0\" # the release\ndependencies = [\"attrs>=23\"]\n");
    let billing = h.read("py/billing/pyproject.toml");
    assert!(billing.contains("version = \"0.9.0\"") && billing.contains("\"acme-money==1.2.0\""), "{billing}");
    assert!(out.contains("my-scope/billing: its manifest says 0.9.0, changed since the tag: left as is"), "{out}");
}

/// the soft tag made real (`tag --persist`) owns what the soft tag wrote: a reset of it puts the files back, once
#[test]
fn reset_after_persisting_a_soft_tag_puts_back_what_the_soft_tag_wrote() {
    let h = python_workspace();
    h.bit("tag --soft -m planned");
    h.bit("tag --persist=skip-build");
    assert!(h.read("py/money/pyproject.toml").contains("version = \"1.2.1\""));
    assert_eq!(lock_version(&h, "py/money"), "1.2.1");
    // nothing left for reset --soft: the soft tag is a tag now
    let out = common::strip_ansi(&h.bit("reset --soft"));
    assert!(out.contains("no soft-tags to reset"), "{out}");
    assert!(h.read("py/money/pyproject.toml").contains("version = \"1.2.1\""));
    h.bit("reset --all");
    assert_eq!(h.read("py/money/pyproject.toml"), MONEY);
    assert_eq!(h.read("py/billing/pyproject.toml"), BILLING);
    // the record went with the reset: a new tag starts from the manifest again
    let out = h.bit("tag -m again");
    assert!(out.contains("1.2.1"), "{out}");
}

/// The projects snapped on a lane (never tagged on main, nothing exported: a fresh repo trying a change), back
/// on main: (the workspace, main's bit.lock, if any)
fn snapped_on_a_lane() -> (Helper, Option<String>) {
    let h = python_workspace();
    let lock_before = std::fs::read_to_string(h.path("bit.lock")).ok();
    h.bit("lane create dev");
    h.write("py/money/src/acme_money/__init__.py", "def fmt(amount: int) -> str:\n    return f\"USD {amount}\"\n");
    h.bit("snap -m on-dev");
    h.bit("switch main -x");
    (h, lock_before)
}

/// a snap on a lane merged into main, then the merge aborted: bit.lock, the lane state and the files back
#[test]
fn lane_merge_into_main_and_merge_abort() {
    let (h, _) = snapped_on_a_lane();
    let lock_main = std::fs::read_to_string(h.path("bit.lock")).ok();
    let money_main = std::fs::read_to_string(h.path("py/money/src/acme_money/__init__.py")).ok();
    let out = h.bit("lane merge dev -x");
    assert!(out.contains("acme-money"), "{out}");
    assert!(h.read("py/money/src/acme_money/__init__.py").contains("USD"), "the lane's file");
    assert_ne!(std::fs::read_to_string(h.path("bit.lock")).ok(), lock_main, "the merge moved money");
    h.bit("lane merge-abort");
    assert_eq!(std::fs::read_to_string(h.path("bit.lock")).ok(), lock_main);
    assert_eq!(std::fs::read_to_string(h.path("py/money/src/acme_money/__init__.py")).ok(), money_main, "main's file back");
    assert_eq!(h.read("py/money/pyproject.toml"), MONEY);
    assert!(common::strip_ansi(&h.bit("lane current")).contains("main"));
}

/// a lane merged into main with a snap (no abort): main's bit.lock records the merge snap
#[test]
fn lane_merge_into_main_with_a_snap() {
    let (h, _) = snapped_on_a_lane();
    h.bit("lane merge dev -m merged -x");
    assert!(h.read("py/money/src/acme_money/__init__.py").contains("USD"));
    assert!(!lock_version(&h, "py/money").is_empty(), "{}", h.read("bit.lock"));
}

/// a package the user adds before the merge survives merge-abort
#[test]
fn lane_merge_abort_keeps_a_package_added_before_the_merge() {
    let (h, _) = snapped_on_a_lane();
    h.write("py/mine/pyproject.toml", "[project]\nname = \"mine\"\nversion = \"0.1.0\"\n");
    h.write("py/mine/mine/__init__.py", "X = 1\n");
    h.bit("lane merge dev -x");
    h.bit("lane merge-abort");
    assert_eq!(h.read("py/mine/mine/__init__.py"), "X = 1\n");
    assert!(h.path("py/mine/pyproject.toml").exists());
}

/// a package the user adds after the merge survives merge-abort
#[test]
fn lane_merge_abort_keeps_a_package_added_after_the_merge() {
    let (h, _) = snapped_on_a_lane();
    h.bit("lane merge dev -x");
    h.write("py/mine/pyproject.toml", "[project]\nname = \"mine\"\nversion = \"0.1.0\"\n");
    h.write("py/mine/mine/__init__.py", "X = 1\n");
    h.bit("lane merge-abort");
    assert_eq!(h.read("py/mine/mine/__init__.py"), "X = 1\n");
    assert!(h.path("py/mine/pyproject.toml").exists());
}

/// a package new on the lane: merge-abort leaves the workspace's directories as they were before the merge, and a
/// directory the merge created that got a file of the user's stays
#[test]
fn lane_merge_abort_removes_only_what_the_merge_created() {
    let h = python_workspace();
    h.bit("lane create dev");
    h.write("py/extra/pyproject.toml", "[project]\nname = \"extra\"\nversion = \"0.1.0\"\n");
    h.write("py/extra/extra/__init__.py", "E = 1\n");
    h.bit("snap -m on-dev");
    h.bit("switch main -x");
    // main's checkout doesn't have it (as a git branch without the package)
    std::fs::remove_dir_all(h.path("py/extra")).unwrap();
    let out = h.bit("lane merge dev -x");
    assert!(out.contains("extra"), "{out}");
    let candidates = ["py/extra", "my-scope/extra", "extra"];
    let created: Vec<&str> = candidates.iter().copied().filter(|d| h.path(d).exists()).collect();
    assert!(!created.is_empty(), "the merge writes the new package");
    let out = common::strip_ansi(&h.bit("lane merge-abort"));
    for d in &created {
        assert!(!h.path(d).exists(), "{d}: created by the merge: {out}");
    }
    assert!(h.path("py/money/pyproject.toml").exists() && h.path("py/billing/pyproject.toml").exists());
    // again, with a file of the user's in the created directory: it stays, and merge-abort says so
    h.bit("lane merge dev -x");
    let d = candidates.iter().copied().find(|d| h.path(d).exists()).expect("the merge's directory");
    h.write(&format!("{d}/notes.txt"), "mine\n");
    let out = common::strip_ansi(&h.bit("lane merge-abort"));
    assert_eq!(h.read(&format!("{d}/notes.txt")), "mine\n");
    assert!(out.contains("kept: it has files the merge didn't write"), "{out}");
}

/// pins set on purpose after the tag survive a reset (and are reported): b's pin moved to 1.3.0, a new c on ^2.0.0
#[test]
fn r_probe_deliberate_pins_survive_reset() {
    let (h, a, _, _) = npm_workspace(Helper::new());
    h.bit("tag -m first");
    let b = h.read("packages/b/package.json").replace("\"a\": \"1.4.3\"", "\"a\": \"1.3.0\"");
    h.write("packages/b/package.json", &b);
    let d = pretty(&json!({ "name": "d", "version": "1.0.0", "main": "index.js", "dependencies": { "a": "^2.0.0" } }));
    h.write("packages/d/package.json", &d);
    h.write("packages/d/index.js", "export const d = 4;\n");
    let out = common::strip_ansi(&h.bit("reset --all"));
    assert_eq!(h.read("packages/a/package.json"), a);
    let b = h.read("packages/b/package.json");
    assert!(b.contains("\"a\": \"1.3.0\"") && b.contains("\"version\": \"2.0.0\""), "{b}");
    assert_eq!(h.read("packages/d/package.json"), d);
    assert!(out.contains("packages/b/package.json: `\"a\": \"1.4.3\"` changed since the tag: left as is"), "{out}");
}

/// a pin set to a range after the tag (`<1.4.0`) isn't rewritten by a reset
#[test]
fn r_probe_lt_pin() {
    let (h, _, _, _) = npm_workspace(Helper::new());
    h.bit("tag -m first");
    let b = h.read("packages/b/package.json").replace("\"a\": \"1.4.3\"", "\"a\": \"<1.4.0\"");
    h.write("packages/b/package.json", &b);
    h.bit("reset --all");
    let b = h.read("packages/b/package.json");
    assert!(b.contains("\"a\": \"<1.4.0\""), "{b}");
}

/// a package the merge would overwrite whose files the user changed, while Bit doesn't version it yet: the merge
/// stops before writing anything
#[test]
fn lane_merge_refuses_to_overwrite_a_users_unversioned_package() {
    let h = python_workspace();
    h.bit("lane create dev");
    h.write("py/extra/pyproject.toml", "[project]\nname = \"extra\"\nversion = \"0.1.0\"\n");
    h.write("py/extra/extra/__init__.py", "E = 1\n");
    h.bit("snap -m on-dev");
    h.bit("switch main -x");
    // (files kept on main) replaced by the user's own
    h.write("py/extra/pyproject.toml", "[project]\nname = \"extra\"\nversion = \"9.0.0\"\n");
    h.write("py/extra/extra/__init__.py", "USER = 1\n");
    h.write("py/extra/extra/mine.py", "MINE = 1\n");
    let lock = std::fs::read_to_string(h.path("bit.lock")).ok();
    let err = h.fails("lane merge dev -x");
    assert!(err.contains("would overwrite files of packages Bit doesn't version here") && err.contains("py/extra/extra/__init__.py"), "{err}");
    assert_eq!(h.read("py/extra/extra/__init__.py"), "USER = 1\n");
    assert_eq!(h.read("py/extra/extra/mine.py"), "MINE = 1\n");
    assert!(h.read("py/extra/pyproject.toml").contains("9.0.0"));
    assert_eq!(std::fs::read_to_string(h.path("bit.lock")).ok(), lock);
    // nothing to abort
    h.fails("lane merge-abort");
}

/// a file the user adds inside a merged package after the merge survives merge-abort; the merged files go back
#[test]
fn lane_merge_abort_keeps_a_user_file_added_after_the_merge() {
    let (h, _) = snapped_on_a_lane();
    let money = h.read("py/money/src/acme_money/__init__.py");
    h.bit("lane merge dev -x");
    h.write("py/money/src/acme_money/user_after.py", "AFTER = 1\n");
    h.bit("lane merge-abort");
    assert_eq!(h.read("py/money/src/acme_money/user_after.py"), "AFTER = 1\n");
    assert_eq!(h.read("py/money/src/acme_money/__init__.py"), money);
}

/// money and tax pinned on one line of billing's: resetting money alone leaves tax's pin at its tag
#[test]
fn r_probe_partial_reset_keeps_a_shared_lines_other_version() {
    let h = Helper::new();
    h.remove(".bitmap");
    enable_languages(&h);
    h.write("pyproject.toml", "[tool.uv.workspace]\nmembers = [\"py/*\"]\n");
    h.write("py/money/pyproject.toml", MONEY);
    h.write("py/money/src/acme_money/__init__.py", "def fmt(amount: int) -> str:\n    return f\"${amount}\"\n");
    h.write("py/tax/pyproject.toml", "[project]\nname = \"acme-tax\"\nversion = \"0.1.0\"\n");
    h.write("py/tax/src/acme_tax/__init__.py", "RATE = 17\n");
    h.write("py/billing/pyproject.toml", "[project]\nname = \"billing\"\nversion = \"0.1.0\"\ndependencies = [\"acme-money==1.2.0\", \"acme-tax==0.1.0\"]\n");
    h.write("py/billing/billing/__init__.py", "from acme_money import fmt\nfrom acme_tax import RATE\n\n\ndef invoice() -> str:\n    return fmt(RATE)\n");
    commit(&h);
    h.bit("tag -m first");
    assert!(h.read("py/billing/pyproject.toml").contains("[\"acme-money==1.2.1\", \"acme-tax==0.1.1\"]"), "{}", h.read("py/billing/pyproject.toml"));
    h.bit("reset my-scope/acme-money --force");
    let billing = h.read("py/billing/pyproject.toml");
    assert!(billing.contains("[\"acme-money==1.2.0\", \"acme-tax==0.1.1\"]"), "{billing}");
    assert_eq!(h.read("py/money/pyproject.toml"), MONEY);
    assert!(h.read("py/tax/pyproject.toml").contains("version = \"0.1.1\""));
}

/// a one-line package.json: resetting its dependency alone leaves its own (still tagged) version
#[test]
fn r_probe_partial_reset_of_a_one_line_manifest() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &pretty(&json!({ "name": "root", "private": true, "workspaces": ["packages/*"] })));
    h.write("packages/a/package.json", &pretty(&json!({ "name": "a", "version": "1.4.2", "main": "index.js" })));
    h.write("packages/a/index.js", "export const a = 1;\n");
    h.write("packages/b/package.json", "{\"name\":\"b\",\"version\":\"2.0.0\",\"main\":\"index.js\",\"dependencies\":{\"a\":\"1.4.2\"}}\n");
    h.write("packages/b/index.js", "import { a } from 'a';\nexport const b = a + 1;\n");
    commit(&h);
    h.bit("tag -m first");
    assert_eq!(h.read("packages/b/package.json"), "{\"name\":\"b\",\"version\":\"2.0.1\",\"main\":\"index.js\",\"dependencies\":{\"a\":\"1.4.3\"}}\n");
    h.bit("reset my-scope/a --force");
    assert_eq!(h.read("packages/b/package.json"), "{\"name\":\"b\",\"version\":\"2.0.1\",\"main\":\"index.js\",\"dependencies\":{\"a\":\"1.4.2\"}}\n");
}

/// x bumped by hand after the tag, while a registry crate in Cargo.lock has the tag's version too: the reset leaves
/// that crate alone (and x's lock entry, changed since)
#[test]
fn r_probe_cargo_lock_twin_version_is_left_alone() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    h.write("crates/x/Cargo.toml", "[package]\nname = \"x\"\nversion = \"0.3.1\"\nedition = \"2021\"\n");
    h.write("crates/x/src/lib.rs", "pub fn x() -> i32 { 1 }\n");
    let zz = "[[package]]\nname = \"zz\"\nversion = \"0.3.2\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    h.write("Cargo.lock", &format!("# This file is automatically @generated by Cargo.\nversion = 4\n\n[[package]]\nname = \"x\"\nversion = \"0.3.1\"\n\n{zz}"));
    commit(&h);
    h.bit("tag -m first");
    assert!(h.read("Cargo.lock").contains("name = \"x\"\nversion = \"0.3.2\""));
    h.write("crates/x/Cargo.toml", &h.read("crates/x/Cargo.toml").replace("0.3.2", "0.4.0"));
    h.write("Cargo.lock", &h.read("Cargo.lock").replacen("name = \"x\"\nversion = \"0.3.2\"", "name = \"x\"\nversion = \"0.4.0\"", 1));
    h.bit("reset --all");
    let lock = h.read("Cargo.lock");
    assert!(lock.contains(zz) && lock.contains("name = \"x\"\nversion = \"0.4.0\""), "{lock}");
}

/// pins moved since the tag (swapped) still go back
#[test]
fn r_probe_moved_pins_go_back() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &pretty(&json!({ "name": "root", "private": true, "workspaces": ["packages/*"] })));
    h.write("packages/a/package.json", &pretty(&json!({ "name": "a", "version": "1.4.2", "main": "index.js" })));
    h.write("packages/a/index.js", "export const a = 1;\n");
    h.write("packages/c/package.json", &pretty(&json!({ "name": "c", "version": "3.0.0", "main": "index.js" })));
    h.write("packages/c/index.js", "export const c = 3;\n");
    h.write("packages/b/package.json", &pretty(&json!({ "name": "b", "version": "2.0.0", "main": "index.js", "dependencies": { "a": "1.4.2", "c": "3.0.0" } })));
    h.write("packages/b/index.js", "import { a } from 'a';\nimport { c } from 'c';\nexport const b = a + c;\n");
    commit(&h);
    h.bit("tag -m first");
    let b = h.read("packages/b/package.json");
    assert!(b.contains("\"a\": \"1.4.3\",\n    \"c\": \"3.0.1\"\n"), "{b}");
    h.write("packages/b/package.json", &b.replace("\"a\": \"1.4.3\",\n    \"c\": \"3.0.1\"\n", "\"c\": \"3.0.1\",\n    \"a\": \"1.4.3\"\n"));
    h.bit("reset --all");
    let b = h.read("packages/b/package.json");
    assert!(b.contains("\"c\": \"3.0.0\",\n    \"a\": \"1.4.2\"\n") && b.contains("\"version\": \"2.0.0\""), "{b}");
}

/// npm packages released to the suite's local remote `acme`, in git
fn released_npm() -> Helper {
    let (h, _, _, _) = npm_workspace(Helper::with_remote("acme"));
    h.write(".gitignore", "node_modules\n");
    h.bit("tag -m first");
    h.bit("export");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "released"]);
    h.git(&["branch", "-M", "main"]);
    h
}

/// a package new on a lane, its files kept on main at the version this workspace has while the lane moved on
/// (a teammate's snap): the merge isn't refused - those files are Bit's own
#[test]
fn r_probe_lane_merge_over_kept_files_of_an_older_lane_version() {
    let h = released_npm();
    h.bit("lane create dev");
    h.write("packages/extra/package.json", &pretty(&json!({ "name": "extra", "version": "0.1.0", "main": "index.js" })));
    h.write("packages/extra/index.js", "export const extra = 1;\n");
    h.bit("snap -m extra");
    h.bit("export");
    let lock = h.read("bit.lock");
    let v: Value = serde_json::from_str(&lock[lock.find('{').unwrap()..]).unwrap();
    let first = v["components"]["packages/extra"]["version"].as_str().unwrap().to_string();
    // the lane moves on (as a teammate's snap would), and this workspace goes back to the first version
    h.write("packages/extra/index.js", "export const extra = 2;\n");
    h.bit("snap -m extra2");
    h.bit("export");
    h.bit(&format!("checkout {first} acme/extra -x"));
    assert_eq!(h.read("packages/extra/index.js"), "export const extra = 1;\n");
    h.bit("switch main -x");
    assert_eq!(h.read("packages/extra/index.js"), "export const extra = 1;\n", "kept on main");
    h.bit("lane merge acme/dev -x");
    assert_eq!(h.read("packages/extra/index.js"), "export const extra = 2;\n");
}

/// a package the lane deletes: merged into main, the deletion comes along
#[test]
fn r_probe_lane_merge_brings_a_deletion() {
    let h = released_npm();
    // the lane's work on a git branch of its own
    h.git(&["checkout", "-q", "-b", "dev"]);
    h.bit("lane create dev");
    h.git(&["rm", "-rq", "packages/c"]);
    h.git(&["commit", "-qm", "c: removed"]);
    let out = h.bit("snap -m removal");
    assert!(out.contains("c"), "{out}");
    h.git(&["checkout", "-q", "main"]);
    h.bit("switch main -x");
    assert!(h.path("packages/c/index.js").exists(), "main has it");
    h.bit("lane merge dev -x");
    assert!(!h.path("packages/c").exists(), "the lane's deletion merged");
    let st = h.json("status");
    let units = st["units"].to_string();
    assert!(!units.contains("acme/c\"") || units.contains("\"deleted\":true"), "{st}");
}

/// a merge that fails after writing some files: merge-abort puts them back
#[cfg(unix)]
#[test]
fn r_probe_merge_abort_after_a_merge_that_failed_midway() {
    use std::os::unix::fs::PermissionsExt;
    let h = released_npm();
    let (a0, b0) = (h.read("packages/a/index.js"), h.read("packages/b/index.js"));
    h.bit("lane create dev");
    h.write("packages/a/index.js", "export const a = 10;\n");
    h.write("packages/b/index.js", "import { a } from 'a';\nexport const b = a + 10;\n");
    h.bit("snap -m on-dev");
    h.bit("switch main -x");
    assert_eq!(h.read("packages/a/index.js"), a0);
    // one package's files can't be written
    let ro = |d: &str, mode: u32| std::fs::set_permissions(h.path(d), std::fs::Permissions::from_mode(mode)).unwrap();
    ro("packages/b/index.js", 0o444);
    ro("packages/b", 0o555);
    let merged = h.run("lane merge dev -x");
    ro("packages/b", 0o755);
    ro("packages/b/index.js", 0o644);
    assert!(!merged.ok, "{}", merged.out);
    h.bit("lane merge-abort");
    assert_eq!(h.read("packages/a/index.js"), a0);
    assert_eq!(h.read("packages/b/index.js"), b0);
}

/// a key added just above a package's own version line since the tag: the version still goes back, and the next tag
/// makes the same version again
#[test]
fn r_probe_key_added_above_the_version_line() {
    let (h, _, _, _) = npm_workspace(Helper::new());
    h.bit("tag -m first");
    let tagged = h.read("packages/a/package.json");
    assert!(tagged.contains("\"version\": \"1.4.3\""), "{tagged}");
    h.write("packages/a/package.json", &tagged.replace("\"name\": \"a\",\n", "\"name\": \"a\",\n  \"description\": \"the a\",\n"));
    let out = h.bit("reset --all");
    let a = h.read("packages/a/package.json");
    assert!(a.contains("\"version\": \"1.4.2\"") && a.contains("\"description\": \"the a\""), "{a}\n{out}");
    assert!(!out.contains("left as is") && !out.contains("your files are unchanged"), "{out}");
    h.bit("tag -m again");
    assert!(h.read("packages/a/package.json").contains("\"version\": \"1.4.3\""));
}

/// `features` added between a TOML dependency table's path and version since the tag: the pin still goes back
#[test]
fn r_probe_key_added_in_a_dependency_table() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    h.write("crates/x/Cargo.toml", "[package]\nname = \"x\"\nversion = \"0.3.1\"\nedition = \"2021\"\n\n[features]\nf = []\n");
    h.write("crates/x/src/lib.rs", "pub fn x() -> i32 { 1 }\n");
    h.write("crates/y/Cargo.toml", "[package]\nname = \"y\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies.x]\npath = \"../x\"\nversion = \"=0.3.1\"\n");
    h.write("crates/y/src/lib.rs", "pub fn y() -> i32 { x::x() + 1 }\n");
    h.write("Cargo.lock", "# This file is automatically @generated by Cargo.\nversion = 4\n\n[[package]]\nname = \"x\"\nversion = \"0.3.1\"\n\n[[package]]\nname = \"y\"\nversion = \"1.0.0\"\ndependencies = [\n \"x\",\n]\n");
    commit(&h);
    h.bit("tag -m first");
    let y = h.read("crates/y/Cargo.toml");
    assert!(y.contains("version = \"=0.3.2\""), "{y}");
    h.write("crates/y/Cargo.toml", &y.replace("path = \"../x\"\n", "path = \"../x\"\nfeatures = [\"f\"]\n"));
    let out = h.bit("reset --all");
    let y = h.read("crates/y/Cargo.toml");
    assert!(y.contains("features = [\"f\"]\nversion = \"=0.3.1\"") && y.contains("version = \"1.0.0\""), "{y}\n{out}");
    assert!(h.read("crates/x/Cargo.toml").contains("version = \"0.3.1\""));
    assert!(!out.contains("left as is"), "{out}");
}

/// a local crate and a registry crate of the same name in Cargo.lock: the local one bumped by hand since the tag (and
/// re-sorted after the registry one, as cargo does), the reset leaves the registry one's version alone
#[test]
fn r_probe_cargo_lock_same_name_other_source_is_left_alone() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    h.write("crates/x/Cargo.toml", "[package]\nname = \"x\"\nversion = \"0.3.1\"\nedition = \"2021\"\n");
    h.write("crates/x/src/lib.rs", "pub fn x() -> i32 { 1 }\n");
    let reg = "[[package]]\nname = \"x\"\nversion = \"0.3.2\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    h.write("Cargo.lock", &format!("# This file is automatically @generated by Cargo.\nversion = 4\n\n[[package]]\nname = \"x\"\nversion = \"0.3.1\"\n\n{reg}"));
    commit(&h);
    h.bit("tag -m first");
    assert!(h.read("Cargo.lock").starts_with("# This file is automatically @generated by Cargo.\nversion = 4\n\n[[package]]\nname = \"x\"\nversion = \"0.3.2\"\n\n"), "{}", h.read("Cargo.lock"));
    h.write("crates/x/Cargo.toml", &h.read("crates/x/Cargo.toml").replace("0.3.2", "0.4.0"));
    let bumped = format!("# This file is automatically @generated by Cargo.\nversion = 4\n\n{reg}\n[[package]]\nname = \"x\"\nversion = \"0.4.0\"\n");
    h.write("Cargo.lock", &bumped);
    let out = h.bit("reset --all");
    assert_eq!(h.read("Cargo.lock"), bumped, "{out}");
    assert!(h.read("crates/x/Cargo.toml").contains("version = \"0.4.0\""));
}

/// a git-ignored file in a package the lane deleted: the merge removes the package, merge-abort brings the file back
#[test]
fn r_probe_ignored_file_of_a_deleted_package_comes_back_on_abort() {
    let h = released_npm();
    h.write(".gitignore", "node_modules\n*.log\n");
    h.git(&["commit", "-qam", "ignore logs"]);
    h.git(&["checkout", "-q", "-b", "dev"]);
    h.bit("lane create dev");
    h.git(&["rm", "-rq", "packages/c"]);
    h.git(&["commit", "-qm", "c: removed"]);
    h.bit("snap -m removal");
    h.git(&["checkout", "-q", "main"]);
    h.bit("switch main -x");
    h.write("packages/c/local.log", "mine\n");
    h.bit("lane merge dev -x");
    assert!(!h.path("packages/c/index.js").exists(), "the lane's deletion merged");
    h.bit("lane merge-abort");
    assert_eq!(h.read("packages/c/local.log"), "mine\n");
    assert!(h.path("packages/c/index.js").exists());
}
