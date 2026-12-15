//! A component's last version records the version of each component it depends on - often a snap (`0.0.0-<hash>` as
//! a package). In a workspace that imported it, before anything is installed:
//! - `install` installs that recorded version (legacy's install puts the components' model dependencies in the root
//!   manifest), and status then reports nothing missing;
//! - `install --add-missing-deps` adds only packages nothing records (legacy's `_addMissingPackagesToRootPolicy`
//!   skips every package already in the root manifest): a recorded dependency that's only not installed yet stays out
//!   of workspace.jsonc. A policy entry at its latest tag would override the recorded snap, and the next snap would
//!   record the tag - code built against the snap's API no longer compiles.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";
const PKG: &str = "@acme/blocks.scroll";
/// the snap comp1 was built against: it has `NewScroll`, the tag published after it doesn't
const SNAP: &str = "6e507bfbacbf0bcf375f42a49b37ab487ca4d4d9";

fn scroll(version: &str, component_version: &str, exports: &str) -> Package {
    Package::new(PKG, version)
        .manifest(json!({ "componentId": { "scope": "acme.blocks", "name": "scroll", "version": component_version } }))
        .file("index.js", exports)
}

/// comp1 (importing `NewScroll` from the scroll component's package) tagged with the snap installed and exported; the
/// registry's `latest` is a later tag, 0.0.4, that lacks `NewScroll`. A second workspace imports comp1 and drops
/// node_modules: the recorded snap isn't installed.
fn imported_without_node_modules() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&[]);
    reg.publish(
        &h,
        &scroll(&format!("0.0.0-{SNAP}"), SNAP, "exports.NewScroll = 1;\n"),
    );
    reg.publish(&h, &scroll("0.0.4", "0.0.4", "exports.Scroll = 1;\n"));
    reg.route_all(&h);
    h.keep(reg);
    h.write(
        "comp1/index.js",
        &format!("module.exports = require('{PKG}').NewScroll;\n"),
    );
    h.bit("add comp1");
    h.bit(&format!("install {PKG}@0.0.0-{SNAP}"));
    h.bit("tag -m first");
    assert_eq!(recorded_scroll(&h), SNAP, "the tag records the snap");
    h.bit("export");

    let h2 = h.another_workspace("ws2", R);
    h2.bit(&format!("import {R}/comp1 --skip-dependency-installation"));
    let _ = std::fs::remove_dir_all(h2.path("node_modules"));
    (h, h2)
}

/// The scroll component's version comp1's current version records.
fn recorded_scroll(h: &Helper) -> String {
    let show = h.json("show comp1");
    let deps = show
        .as_array()
        .and_then(|a| a.iter().find(|e| e["title"] == "dependencies"))
        .map(|e| e["json"].clone())
        .unwrap_or_default();
    deps.as_array()
        .into_iter()
        .flatten()
        .find(|d| {
            d["id"]
                .as_str()
                .is_some_and(|i| i.starts_with("acme.blocks/scroll"))
        })
        .and_then(|d| d["version"].as_str().map(String::from))
        .unwrap_or_else(|| panic!("comp1 records no acme.blocks/scroll: {show}"))
}

fn strip_jsonc(s: &str) -> String {
    let mut out = String::new();
    let (mut in_str, mut esc) = (false, false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn policy(h: &Helper) -> Value {
    let text = h.read("workspace.jsonc");
    let v: Value = serde_json::from_str(&strip_jsonc(&text))
        .unwrap_or_else(|e| panic!("workspace.jsonc: {e}\n{text}"));
    v[DR]["policy"].clone()
}

fn installed_version(h: &Helper) -> String {
    let pj: Value =
        serde_json::from_str(&h.read(&format!("node_modules/{PKG}/package.json"))).unwrap();
    pj["version"].as_str().unwrap().to_string()
}

fn issue_types(h: &Helper) -> Vec<String> {
    let status = h.status();
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

/// `install` installs the snap comp1's version records, and status reports nothing missing.
#[test]
fn install_installs_the_recorded_snap() {
    let (_owner, h) = imported_without_node_modules();
    h.bit("install");
    assert_eq!(installed_version(&h), format!("0.0.0-{SNAP}"));
    let types = issue_types(&h);
    assert!(
        !types.iter().any(|t| t == "MissingPackagesDependenciesOnFs"),
        "{types:?}"
    );
}

/// `install --add-missing-deps` leaves the recorded dependency out of the policy and installs its recorded snap; the
/// next snap keeps recording the snap, not the registry's latest tag.
#[test]
fn add_missing_deps_keeps_a_recorded_snap_out_of_the_policy() {
    let (_owner, h) = imported_without_node_modules();
    let out = h.bit("install --add-missing-deps");
    let p = policy(&h);
    assert!(
        p["dependencies"].get(PKG).is_none() && p["peerDependencies"].get(PKG).is_none(),
        "{PKG} added to the policy: {p}\n{out}"
    );
    assert_eq!(installed_version(&h), format!("0.0.0-{SNAP}"));
    h.write(
        "comp1/index.js",
        &format!("module.exports = require('{PKG}').NewScroll; // changed\n"),
    );
    h.bit("snap -m changed");
    assert_eq!(recorded_scroll(&h), SNAP);
}

// ---------------------------------------------------------------- a lane's onLanesOnly component

const LANE_SCOPE: &str = "lane-scope";
const COMP_SCOPE: &str = "comp-scope";
/// the snap the lane's second snap of comp1 records
const SNAP2: &str = "9f1c2b3a4d5e6f708192a3b4c5d6e7f809102132";

/// A lane `lane-scope/dev` whose comp1 (of another scope, `comp-scope`: onLanesOnly, its snaps only in the lane's
/// scope) is snapped twice - the first recording the scroll snap SNAP, the second SNAP2 - and exported after each.
/// Returns the owner workspace and its .bitmap after the first export (an older .bitmap a git checkout brings).
fn lane_with_two_snaps() -> (Helper, String) {
    let h = Helper::with_remote(LANE_SCOPE);
    h.remote(COMP_SCOPE);
    let reg = h.npm_registry(&[]);
    reg.publish(
        &h,
        &scroll(&format!("0.0.0-{SNAP}"), SNAP, "exports.NewScroll = 1;\n"),
    );
    reg.publish(
        &h,
        &scroll(&format!("0.0.0-{SNAP2}"), SNAP2, "exports.NewScroll = 2;\n"),
    );
    reg.publish(&h, &scroll("0.0.4", "0.0.4", "exports.Scroll = 1;\n"));
    reg.route_all(&h);
    h.keep(reg);
    h.bit("lane create dev");
    h.write(
        "comp1/index.js",
        &format!("module.exports = require('{PKG}').NewScroll;\n"),
    );
    h.bit(&format!("add comp1 --scope {COMP_SCOPE}"));
    h.bit(&format!("install {PKG}@0.0.0-{SNAP}"));
    h.bit("snap -m first");
    assert_eq!(recorded_scroll(&h), SNAP);
    h.bit("export");
    let first_bitmap = h.read(".bitmap");
    h.bit(&format!("install {PKG}@0.0.0-{SNAP2}"));
    h.write(
        "comp1/index.js",
        &format!("module.exports = require('{PKG}').NewScroll; // second\n"),
    );
    h.bit("snap -m second");
    assert_eq!(recorded_scroll(&h), SNAP2);
    h.bit("export");
    (h, first_bitmap)
}

/// A workspace that has only the lane's older .bitmap and comp1's files (a git checkout, nothing in its local scope):
/// `install` fetches the version .bitmap names from the lane's scope and installs the scroll snap it records.
#[test]
fn install_on_a_lane_from_git_installs_what_the_bitmap_version_records() {
    let (owner, first_bitmap) = lane_with_two_snaps();
    let h = owner.another_workspace("ws2", LANE_SCOPE);
    h.write(".bitmap", &first_bitmap);
    h.write(
        "comp1/index.js",
        &format!("module.exports = require('{PKG}').NewScroll;\n"),
    );
    let out = h.bit("install");
    assert!(!out.contains("the dependencies it records"), "{out}");
    assert_eq!(installed_version(&h), format!("0.0.0-{SNAP}"), "{out}");
    let types = issue_types(&h);
    assert!(
        !types.iter().any(|t| t == "MissingPackagesDependenciesOnFs"),
        "{types:?}"
    );
}

/// `lane import` (lean: histories and graphs complete in the background) installs the scroll snap the lane's comp1
/// records, and status reports nothing missing.
#[test]
fn lane_import_installs_what_the_lane_heads_record() {
    let (owner, _) = lane_with_two_snaps();
    let h = owner.another_workspace("ws3", LANE_SCOPE);
    let out = h.bit(&format!("lane import {LANE_SCOPE}/dev"));
    assert_eq!(installed_version(&h), format!("0.0.0-{SNAP2}"), "{out}");
    h.settle();
    let types = issue_types(&h);
    assert!(
        !types.iter().any(|t| t == "MissingPackagesDependenciesOnFs"),
        "{types:?}"
    );
}

/// The lane's scope holds the exporter's copy of comp1's Component, whose main head (0.0.1) is older than its own
/// scope's (0.0.2, tagged later from another workspace). A workspace on an older .bitmap of the lane fetches the lane
/// snap .bitmap names from the lane's scope: that copy moves neither comp1's local head nor main's remote ref, which
/// stays the one comp1's own scope gave.
#[test]
fn a_lane_scope_copy_never_moves_main_head() {
    let h = Helper::with_remote(LANE_SCOPE);
    h.remote(COMP_SCOPE);
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit(&format!("add comp1 --scope {COMP_SCOPE}"));
    h.bit("tag -m main-first");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = 2;\n");
    h.bit("snap -m lane-first");
    h.bit("export");
    let first_bitmap = h.read(".bitmap");
    h.write("comp1/index.js", "module.exports = 3;\n");
    h.bit("snap -m lane-second");
    h.bit("export");

    // main moves on in comp1's own scope
    let m = h.another_workspace("ws-main", COMP_SCOPE);
    m.bit(&format!("import {COMP_SCOPE}/comp1 -x"));
    m.write(
        &format!("{COMP_SCOPE}/comp1/index.js"),
        "module.exports = 'main';\n",
    );
    m.bit("tag -m main-second");
    m.bit("export");
    let main_head = m.json(&format!("cat-component {COMP_SCOPE}/comp1"))["head"]
        .as_str()
        .unwrap()
        .to_string();

    // the lane in the local scope and main's ref from comp1's own scope; then the lane's older .bitmap, whose snap
    // isn't local
    let w = h.another_workspace("ws2", LANE_SCOPE);
    w.bit(&format!("lane import {LANE_SCOPE}/dev -x"));
    w.settle();
    w.bit(&format!("import {COMP_SCOPE}/comp1 --objects"));
    let main_ref = |w: &Helper| -> Option<String> {
        let refs: Value =
            serde_json::from_str(&w.read(&format!(".bit/refs/remotes/{COMP_SCOPE}/main"))).ok()?;
        refs.as_array()?
            .iter()
            .find(|r| r["id"]["name"] == "comp1")
            .and_then(|r| r["head"].as_str())
            .map(String::from)
    };
    assert_eq!(
        main_ref(&w).as_deref(),
        Some(main_head.as_str()),
        "main's ref from comp1's own scope"
    );
    let local_head = |w: &Helper| {
        w.json(&format!("cat-component {COMP_SCOPE}/comp1"))["head"]
            .as_str()
            .map(String::from)
    };
    let head_before = local_head(&w);
    let lane_first = first_bitmap
        .split("\"version\": \"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .unwrap()
        .to_string();
    let object = |hash: &str| w.path(&format!(".bit/objects/{}/{}", &hash[..2], &hash[2..]));
    let _ = std::fs::remove_file(object(&lane_first));
    w.write(".bitmap", &first_bitmap);
    let out = w.bit("install");
    assert!(
        out.contains("fetching 1 component version"),
        "the lane snap .bitmap names is fetched: {out}"
    );
    assert!(object(&lane_first).exists(), "{out}");
    assert_eq!(local_head(&w), head_before, "the local head");
    assert_eq!(
        main_ref(&w).as_deref(),
        Some(main_head.as_str()),
        "main's remote ref"
    );
}
