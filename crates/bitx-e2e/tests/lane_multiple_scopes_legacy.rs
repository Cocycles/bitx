//! Lanes whose components belong to several scopes (e2e/harmony/lanes/lane-multiple-scopes.e2e.ts): exporting such a
//! lane (existing and new components, main ahead, a component's scope missing or lacking the component), importing it
//! in a fresh workspace, fetching a component's history from its own scope into the lane scope (`run-action`), and
//! a lane scope that doesn't have main's tags. Assertions are on state: `.bitmap`, the lane object (`cat-lane`), the
//! staged-config file, the remote scope directories (`index.json`, `cat-object`/`cat-component --scope`),
//! `status --json`, exit codes. Cases whose scenario hits a bitx bug or gap are kept with `#[ignore = "…"]`.
//!
//! Skipped:
//! - multiple scopes › when artifacts from older versions are missing locally › should not throw an error: it deletes
//!   the `teambit.pkg/pkg` artifact file of `bar2@0.0.1`, which only exists after a local build (`tag --build`); bitx
//!   doesn't build locally (Ripple does), so there is no artifact to delete.
//!
//! Translation notes:
//! - Every scope is a bare scope directory (`bitx init --bare`); legacy's `addRemoteScope(a, b)` (scope b knows scope
//!   a) is written into b's scope.json `remotes` (`wire`). `reInitWorkspace` + `addRemoteScope(...)` is a second
//!   workspace of the case (connected to the case's scopes).
//! - `bit scope set <scope> <id>` (`setScope`) on a new component: bitx has no `scope` command, so the component is
//!   added with `add --scope <scope>` instead (the same `.bitmap` defaultScope).
//! - `tagAllComponents`/`snapAllComponents` (with `--build`), `link --rewire`, `compile`: plain `tag`/`snap`/`link`
//!   (bitx doesn't build locally; compile output isn't part of any assertion).
//! - `workspaceJsonc.addToVariant('bar2', 'defaultScope', <scope>)` + `add bar2`: bitx's `add` doesn't apply a variant's
//!   defaultScope (pinned by `add_applies_a_variants_default_scope`), so bar2 is added with `add --scope`.
//! - `link --rewire` (rewrites bar1's `require("../bar2")` to bar2's package): covered by
//!   `link_rewire_rewrites_relative_requires`; the other setups write bar1 with the rewired require.
//! - `catScope(remotePath)` (the remote's components): the remote's `index.json` components.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";
const R2: &str = "another-remote";

// ---------------------------------------------------------------- helpers

/// Wait for bitx's detached background work (`refresh-heads`, `__complete-fetch`) to finish (see lanes.rs; matched by
/// sub-command only, so a binary not named `bit…` is waited for too).
fn settle() {
    settle_all();
}

/// `bit <line>`, then `settle`.
fn sw(h: &Helper, line: &str) -> String {
    let out = h.bit(line);
    settle();
    out
}

fn copy_dir(src: &Path, dst: &Path) {
    let _ = fs::remove_dir_all(dst);
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(src)
        .arg(dst)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", src.display());
}

/// A copy of the workspace (`cloneWorkspace`), restorable with `restore`.
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("snapshot-{name}"));
    copy_dir(&h.ws, &dst);
    dst
}

/// Put back a workspace copy taken by `snapshot` (`getClonedWorkspace`).
fn restore(h: &Helper, snap: &Path) {
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(snap, &h.ws);
}

/// A copy of the scope directory `scope` (`cloneRemoteScope`).
fn snapshot_scope(h: &Helper, scope: &str, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("scope-snapshot-{name}"));
    copy_dir(&h.root.join(scope), &dst);
    dst
}

/// Put back a scope copy taken by `snapshot_scope` (`getClonedRemoteScope`).
fn restore_scope(h: &Helper, scope: &str, snap: &Path) {
    settle();
    let dir = h.root.join(scope);
    fs::remove_dir_all(&dir).unwrap();
    copy_dir(snap, &dir);
}

/// `addRemoteScope(<dir of a>, <dir of b>)`: the scope `b` knows the scope `a` (its scope.json `remotes`).
fn wire(h: &Helper, a: &str, b: &str) {
    let p = h.root.join(b).join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][a] = Value::String(format!("file://{}", h.root.join(a).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

/// `setWorkspaceWithRemoteScope` + `getNewBareScope` (R2) + `addRemoteScope(R2)` + `addRemoteScope(R2, R)` and, when
/// `both`, `addRemoteScope(R, R2)`.
fn two_scopes(both: bool) -> Helper {
    let h = Helper::with_remote(R);
    h.remote(R2);
    wire(&h, R2, R);
    if both {
        wire(&h, R, R2);
    }
    h
}

/// `populateComponents(1)` + `setScope(scope, 'comp1')`: comp1 added with `--scope`.
fn comp1_in(h: &Helper, scope: &str) {
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit(&format!("add comp1 --scope {scope}"));
    h.bit("link");
}

/// workspace.jsonc without its comments.
fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars) = (String::new(), s.chars().peekable());
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// `workspaceJsonc.addToVariant(variant, key, val)`.
fn add_to_variant(h: &Helper, variant: &str, key: &str, val: Value) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    if !v["teambit.workspace/variants"].is_object() {
        v["teambit.workspace/variants"] = json!({});
    }
    if !v["teambit.workspace/variants"][variant].is_object() {
        v["teambit.workspace/variants"][variant] = json!({});
    }
    v["teambit.workspace/variants"][variant][key] = val;
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `expectStatusToBeClean`: every status section empty, except `componentsWithIssues`.
fn assert_clean(h: &Helper) {
    let s = h.status();
    for (k, v) in s.as_object().unwrap() {
        if k == "componentsWithIssues" || k == "currentLaneId" || k == "forkedLaneId" {
            continue;
        }
        if let Some(a) = v.as_array() {
            assert!(a.is_empty(), "status {k} is not empty: {s}");
        }
    }
}

/// The components listed in the scope directory's index.json: (scope, name).
fn scope_components(h: &Helper, scope: &str) -> Vec<(String, String)> {
    let idx: Value =
        serde_json::from_str(&fs::read_to_string(h.root.join(scope).join("index.json")).unwrap())
            .unwrap();
    idx["components"]
        .as_array()
        .unwrap_or_else(|| panic!("{scope}/index.json has no components: {idx}"))
        .iter()
        .map(|c| {
            (
                c["id"]["scope"].as_str().unwrap_or_default().to_string(),
                c["id"]["name"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// `catLane(lane)`: the local lane object.
fn cat_lane(h: &Helper, lane: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-lane {lane}"))).unwrap()
}

/// `cat-component <id> [--scope <dir of scope>]` parsed, or None when it fails.
fn cat_component(h: &Helper, id: &str, scope: Option<&str>) -> Option<Value> {
    let line = match scope {
        Some(s) => format!("cat-component {id} --scope {}", h.root.join(s).display()),
        None => format!("cat-component {id}"),
    };
    let r = h.run(&line);
    if !r.ok {
        return None;
    }
    serde_json::from_str(&r.out[r.out.find('{')?..]).ok()
}

fn sha1(s: &str) -> String {
    use std::io::Write;
    let mut c = Command::new(sha1_tool())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    let out = c.wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

/// The hash of the VersionHistory object of `id` (`scope/name`): sha1 of `<id>:VersionHistory`.
fn vh_hash(id: &str) -> String {
    sha1(&format!("{id}:VersionHistory"))
}

/// `catVersionHistory(id, <dir of scope>)`: an empty one when the object is missing (as legacy's command returns).
fn vh(h: &Helper, id: &str, scope: &str) -> Value {
    let r = h.run(&format!(
        "cat-object {} --scope {}",
        vh_hash(id),
        h.root.join(scope).display()
    ));
    if !r.ok {
        return json!({ "versions": [] });
    }
    serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap()
}

/// `fs.deleteRemoteObject(getHashPathOfObject(hash))`: the object file `objects/<2>/<38>` of the scope directory (when
/// there: bitx's lane export may not have sent it in the first place, which the case's "it's missing" check covers).
fn delete_object(h: &Helper, scope: &str, hash: &str) {
    let p = h
        .root
        .join(scope)
        .join("objects")
        .join(&hash[..2])
        .join(&hash[2..]);
    let _ = fs::remove_file(&p);
}

/// `runAction(name, remote, options)`: `bit run-action <name> <remote> '<options JSON>'` (run directly: the JSON
/// would lose its quotes in the harness's argument splitting).
fn run_action(h: &Helper, name: &str, remote: &str, options: &Value) {
    let out = Command::new(bin())
        .current_dir(&h.ws)
        .args(["run-action", name, remote, &options.to_string()])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "bit run-action {name} {remote} failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The versions of each `status --json` stagedComponents entry.
fn staged_versions(h: &Helper) -> Vec<(String, usize)> {
    h.status()["stagedComponents"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|c| {
            (
                c["id"].as_str().unwrap_or_default().to_string(),
                c["versions"].as_array().map(|a| a.len()).unwrap_or(0),
            )
        })
        .collect()
}

// ------------------------------------------------------------------------------------------------------------------
// multiple scopes

struct Multi {
    h: Helper,
    local: PathBuf,
    remote: PathBuf,
}

/// bar1 (scope R) and bar2 (scope R2, by a variant), tagged and exported; then a lane `dev` with both snapped (not
/// exported). The workspace and R are cloned at this point.
fn multiple_scopes() -> Multi {
    let h = two_scopes(true);
    h.write("bar1/foo1.js", "console.log(\"v1\");");
    h.write("bar2/foo2.js", "console.log(\"v1\");");
    h.bit("add bar1");
    h.bit(&format!("add bar2 --scope {R2}"));
    h.bit("link");
    h.bit("tag");
    sw(&h, "export");
    h.bit("lane create dev");
    h.write("bar1/foo1.js", "console.log(\"v2\");");
    h.write("bar2/foo2.js", "console.log(\"v2\");");
    h.bit("snap");
    let local = snapshot(&h, "local");
    let remote = snapshot_scope(&h, R, "remote");
    Multi { h, local, remote }
}

/// bit lane multiple scopes › multiple scopes › exporting the lane to the remote › should not throw an error; should
/// remove the content of the staged-config; the components scope should not be changed on the remote
#[test]
fn exporting_a_lane_with_components_of_two_scopes() {
    let m = multiple_scopes();
    let h = &m.h;
    sw(h, "export");
    let staged =
        h.ws.join(".bit")
            .join("staged-config")
            .join(R)
            .join("dev.json");
    let entries = fs::read_to_string(&staged)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_array().map(|a| a.len()))
        .unwrap_or(0);
    assert_eq!(
        entries,
        0,
        "the lane's staged-config is emptied by the export ({})",
        staged.display()
    );
    let comps = scope_components(h, R);
    let bar2: Vec<_> = comps.iter().filter(|(_, n)| n == "bar2").collect();
    assert!(!bar2.is_empty(), "bar2 is on the lane scope: {comps:?}");
    assert!(
        bar2.iter().all(|(s, _)| s == R2),
        "bar2 keeps its scope {R2} on the remote: {comps:?}"
    );
}

/// bit lane multiple scopes › multiple scopes › importing the lane › should not show the component as staged
#[test]
fn importing_a_lane_with_components_of_two_scopes_is_clean() {
    let m = multiple_scopes();
    let h = &m.h;
    restore(h, &m.local);
    restore_scope(h, R, &m.remote);
    sw(h, "export");
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev --get-all"));
    let bm = b.bitmap();
    assert!(
        bm.get("bar1").is_some() && bm.get("bar2").is_some(),
        "both lane components are in the workspace: {bm}"
    );
    assert_clean(&b);
}

/// legacy's `workspaceJsonc.addToVariant('bar2', 'defaultScope', <scope>)` + `bit add bar2` (the setup of "multiple
/// scopes" and of pattern.e2e.ts's "with multiple remote scopes"): the new component's .bitmap defaultScope is the
/// variant's.
#[test]
fn add_applies_a_variants_default_scope() {
    let h = two_scopes(true);
    h.write("bar2/foo2.js", "console.log(\"v1\");");
    add_to_variant(&h, "bar2", "defaultScope", json!(R2));
    h.bit("add bar2");
    assert_eq!(
        h.bitmap()["bar2"]["defaultScope"],
        R2,
        ".bitmap: {}",
        h.bitmap()
    );
}

/// The same variant, tagged: `defaultScope` (like `propagate` and `exclude`, legacy variants' INTERNAL_FIELDS)
/// configures the variant, so the Version records no extension named after it - legacy's Version.parse throws on one
/// ("scope is missing from a component-id \"defaultScope\"", as `tag --build` did when Bit's runtime loaded it).
#[test]
fn a_variants_default_scope_is_not_an_extension() {
    let h = two_scopes(true);
    h.write("bar2/foo2.js", "console.log(\"v1\");");
    add_to_variant(&h, "bar2", "defaultScope", json!(R2));
    h.bit("add bar2");
    h.bit("tag");
    let comp = cat_component(&h, &format!("{R2}/bar2"), None).unwrap();
    let hash = comp["versions"]["0.0.1"].as_str().unwrap();
    let version: Value = serde_json::from_str(&h.bit(&format!("cat-object {hash}"))).unwrap();
    let names: Vec<String> = version["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            e["name"]
                .as_str()
                .or_else(|| e["extensionId"]["name"].as_str())
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    assert!(
        !names.iter().any(|n| n == "defaultScope"),
        "extensions: {names:?}"
    );
}

/// legacy's `linkAndRewire()` (`bit link --rewire`, the setup of "multiple scopes when the components are new"): bar1's
/// relative `require("../bar2")` becomes bar2's package name.
#[test]
fn link_rewire_rewrites_relative_requires() {
    let h = two_scopes(false);
    h.write(
        "bar1/index.js",
        "const bar2 = require(\"../bar2\"); console.log(bar2);",
    );
    h.write("bar2/index.js", "console.log(\"v1\");");
    h.bit("add bar1");
    h.bit(&format!("add bar2 --scope {R2}"));
    h.bit("link --rewire");
    assert!(
        h.read("bar1/index.js").contains(&format!("@{R2}/bar2")),
        "bar1 requires bar2's package: {}",
        h.read("bar1/index.js")
    );
}

// ------------------------------------------------------------------------------------------------------------------
// multiple scopes when the components are new

/// bar1 requires bar2 (scope R2, `add --scope`; the require as `link --rewire` writes it), both new, snapped on a lane and exported.
fn new_components_of_two_scopes() -> Helper {
    let h = two_scopes(false);
    h.write(
        "bar1/index.js",
        &format!("const bar2 = require(\"@{R2}/bar2\"); console.log(bar2);"),
    );
    h.write("bar2/index.js", "console.log(\"v1\");");
    h.bit("add bar1");
    h.bit(&format!("add bar2 --scope {R2}"));
    h.bit("link");
    h.bit("lane create dev");
    h.bit("snap");
    sw(&h, "export");
    h
}

/// bit lane multiple scopes › multiple scopes when the components are new › exporting the lane to the remote › should
/// not change the scope of the components in .bitmap; should not change the scope-name in the lane object
#[test]
fn exporting_new_components_of_two_scopes_keeps_their_scopes() {
    let h = new_components_of_two_scopes();
    assert_eq!(h.bitmap()["bar2"]["scope"], R2, ".bitmap: {}", h.bitmap());
    let lane = cat_lane(&h, "dev");
    let bar2 = lane["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == "bar2")
        .unwrap_or_else(|| panic!("bar2 not on the lane: {lane}"));
    assert_eq!(bar2["id"]["scope"], R2, "lane object: {lane}");
}

/// bit lane multiple scopes › multiple scopes when the components are new › exporting the lane to the remote ›
/// importing the lane › should not show the component as staged
#[test]
fn importing_new_components_of_two_scopes_is_clean() {
    let h = new_components_of_two_scopes();
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("switch {R}/dev --get-all"));
    assert_clean(&b);
}

// ------------------------------------------------------------------------------------------------------------------
// multiple scopes when main is ahead

/// bit lane multiple scopes › multiple scopes when main is ahead › should be able to export (and import after it)
#[test]
fn export_and_import_when_main_is_ahead_in_the_other_scope() {
    let h = two_scopes(true);
    h.write("bar1/foo1.js", "console.log(\"v1\");");
    h.write("bar2/foo2.js", "console.log(\"v1\");");
    h.bit("add bar1");
    h.bit(&format!("add bar2 --scope {R2}"));
    h.bit("tag");
    sw(&h, "export");
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    sw(&h, "export");
    let local = snapshot(&h, "local");

    // another workspace (knowing only R2) tags bar2 on main
    let b = h.another_workspace("ws2", R);
    sw(&b, &format!("import {R2}/bar2"));
    b.bit("tag --unmodified");
    sw(&b, "export");

    restore(&h, &local);
    sw(&h, "import");
    h.bit("snap --unmodified");
    sw(&h, "export");
    sw(&h, "import");
}

// ------------------------------------------------------------------------------------------------------------------
// multiple scopes when a component in the origin is different than on the lane

/// bit lane multiple scopes › multiple scopes when a component in the origin is different than on the lane › bit
/// export should throw an error ("unable to export a lane with a new component" that exists on its scope)
#[test]
fn exporting_a_lane_with_a_new_component_that_its_scope_already_has_fails() {
    let h = two_scopes(true);
    comp1_in(&h, R2);
    let before_export = snapshot(&h, "before-export");
    h.bit("tag");
    sw(&h, "export");
    restore(&h, &before_export);
    h.bit("lane create dev");
    h.bit("snap");
    h.fails("export");
    let idx: Value = serde_json::from_str(
        &fs::read_to_string(h.root.join(R).join("index.json")).unwrap_or_else(|_| "{}".into()),
    )
    .unwrap();
    let lanes = idx["lanes"].as_array().cloned().unwrap_or_default();
    assert!(
        lanes.iter().all(|l| l["id"]["name"] != "dev"),
        "the lane isn't exported: {idx}"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// multiple scopes when a scope of the component does not exist

/// bit lane multiple scopes › multiple scopes when a scope of the component does not exist › bit export should succeed
#[test]
fn exporting_a_lane_with_a_component_of_a_missing_scope() {
    let h = Helper::with_remote(R);
    comp1_in(&h, "non-exist-scope");
    h.bit("lane create dev");
    h.bit("snap");
    sw(&h, "export");
    let idx: Value =
        serde_json::from_str(&fs::read_to_string(h.root.join(R).join("index.json")).unwrap())
            .unwrap();
    assert!(
        idx["lanes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|l| l["id"]["name"] == "dev"),
        "the lane is on the remote: {idx}"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// multiple scopes when the origin-scope exits but does not have the component. only lane-scope has it

/// bit lane multiple scopes › multiple scopes when the origin-scope exits but does not have the component. only
/// lane-scope has it › bit import should not throw an error
#[test]
fn import_when_only_the_lane_scope_has_the_component() {
    let h = two_scopes(true);
    comp1_in(&h, R2);
    h.bit("lane create dev");
    h.bit("snap");
    sw(&h, "import");
}

// ------------------------------------------------------------------------------------------------------------------
// multiple scopes - fetching missing history into the lane-scope

struct History {
    h: Helper,
    first_tag: String,
    remote_after_export: PathBuf,
}

/// comp1 (scope R2) tagged twice and exported, then snapped on a lane (scope R) and exported; R cloned.
fn history_in_two_scopes() -> History {
    let h = two_scopes(true);
    comp1_in(&h, R2);
    h.bit("tag");
    h.bit("tag --unmodified");
    sw(&h, "export");
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    sw(&h, "export");
    let comp = cat_component(&h, &format!("{R2}/comp1"), None).unwrap();
    let first_tag = comp["versions"]["0.0.1"].as_str().unwrap().to_string();
    let remote_after_export = snapshot_scope(&h, R, "after-export");
    History {
        h,
        first_tag,
        remote_after_export,
    }
}

fn first_tag_on_lane_scope(h: &Helper) -> Option<Value> {
    cat_component(h, &format!("{R2}/comp1@0.0.1"), Some(R))
}

/// bit lane multiple scopes › multiple scopes - fetching missing history into the lane-scope › using the
/// FetchMissingHistory action › the remote should have the history of a component from the other remote
#[test]
fn fetch_missing_history_action() {
    let s = history_in_two_scopes();
    let h = &s.h;
    restore_scope(h, R, &s.remote_after_export);
    delete_object(h, R, &s.first_tag);
    assert!(
        first_tag_on_lane_scope(h).is_none(),
        "0.0.1 is gone from the lane scope"
    );
    run_action(
        h,
        "FetchMissingHistory",
        R,
        &json!({ "ids": [format!("{R2}/comp1")] }),
    );
    assert!(
        first_tag_on_lane_scope(h).is_some(),
        "0.0.1 is back on the lane scope"
    );
}

/// bit lane multiple scopes › multiple scopes - fetching missing history into the lane-scope › using the
/// FetchVersionHistory action › the remote should have the VersionHistory object with populated versions; the remote
/// should NOT have the Version object (only VersionHistory was fetched)
#[test]
fn fetch_version_history_action() {
    let s = history_in_two_scopes();
    let h = &s.h;
    let id = format!("{R2}/comp1");
    restore_scope(h, R, &s.remote_after_export);
    delete_object(h, R, &s.first_tag);
    delete_object(h, R, &vh_hash(&id));
    assert!(
        first_tag_on_lane_scope(h).is_none(),
        "0.0.1 is gone from the lane scope"
    );
    assert_eq!(
        vh(h, &id, R)["versions"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0),
        0,
        "the VersionHistory is gone"
    );
    run_action(h, "FetchVersionHistory", R, &json!({ "ids": [id.clone()] }));
    assert!(
        vh(h, &id, R)["versions"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "the VersionHistory is back, with versions"
    );
    assert!(
        first_tag_on_lane_scope(h).is_none(),
        "the Version object isn't fetched"
    );
}

// ------------------------------------------------------------------------------------------------------------------
// multiple scopes - lane-scope does not have main tags

/// bit lane multiple scopes › multiple scopes - lane-scope does not have main tags › bit status should show only the
/// last snap of the imported component as staged
#[test]
fn staged_is_only_the_last_snap_of_the_imported_component() {
    let (_owner, b) = lane_scope_without_main_tags_owner();
    for (id, n) in staged_versions(&b) {
        assert_eq!(n, 1, "{id} has one staged version");
    }
}

/// bit lane multiple scopes › multiple scopes - lane-scope does not have main tags › bit export should not throw an
/// error
#[test]
fn export_when_the_lane_scope_lacks_main_tags() {
    let (_owner, b) = lane_scope_without_main_tags_owner();
    sw(&b, "export");
}

/// comp1 (scope R2) tagged 3 times on main and exported; another workspace creates a lane with bar/foo, exports it,
/// imports comp1 and snaps everything. The case's first workspace (it owns the case directory) and the second one.
fn lane_scope_without_main_tags_owner() -> (Helper, Helper) {
    let h = two_scopes(true);
    comp1_in(&h, R2);
    h.bit("tag");
    h.bit("tag --unmodified");
    h.bit("tag --unmodified");
    sw(&h, "export");
    let b = h.another_workspace("ws2", R);
    b.bit("lane create dev");
    b.bar_foo();
    b.bit("snap");
    sw(&b, "export");
    sw(&b, &format!("import {R2}/comp1"));
    b.bit("snap --unmodified");
    (h, b)
}
