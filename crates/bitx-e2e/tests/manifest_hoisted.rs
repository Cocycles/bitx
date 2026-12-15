//! nodeLinker "hoisted" (Yarn and npm repos): a component's own version of a package (one other than the root's) is
//! a real copy in its node_modules, as npm and Yarn nest it - and goes when the component takes the root's version
//! again (left there, it shadows the root's).

use crate::common;

use common::{Helper, Package};
use serde_json::json;

fn version_at(h: &Helper, rel: &str) -> Option<String> {
    std::fs::read_to_string(h.path(rel).join("package.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v["version"].as_str().map(String::from))
}

/// a workspace with packages/a pinning depish 1 beside the root's 2 (`hoisted`: nodeLinker "hoisted")
fn workspace(hoisted: bool) -> Helper {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    for v in ["1.0.0", "2.0.0"] {
        reg.publish(
            &h,
            &Package::new("depish", v).file("index.js", "module.exports = 1;\n"),
        );
    }
    reg.route_all(&h);
    h.keep(reg);
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"], "dependencies": { "depish": "2.0.0" } }).to_string());
    write_a(&h, "1.0.0");
    h.write(
        "packages/a/index.js",
        "module.exports = require('depish');\n",
    );
    h.write(
        "packages/b/package.json",
        &json!({ "name": "@acme/b", "version": "1.0.0", "main": "index.js" }).to_string(),
    );
    h.write("packages/b/index.js", "module.exports = 2;\n");
    if hoisted {
        let src = h.read("workspace.jsonc").replacen(
            "\"teambit.dependencies/dependency-resolver\": {",
            "\"teambit.dependencies/dependency-resolver\": {\n    \"nodeLinker\": \"hoisted\",",
            1,
        );
        assert!(src.contains("\"nodeLinker\": \"hoisted\""), "{src}");
        h.write("workspace.jsonc", &src);
    }
    h
}

fn write_a(h: &Helper, range: &str) {
    h.write("packages/a/package.json", &json!({ "name": "@acme/a", "version": "1.0.0", "main": "index.js", "dependencies": { "depish": range } }).to_string());
}

/// a package placed by hand, not by an install
fn handmade(h: &Helper, dir: &str) {
    h.write(
        &format!("{dir}/handmade/package.json"),
        &json!({ "name": "handmade", "version": "0.0.1" }).to_string(),
    );
    h.write(&format!("{dir}/handmade/index.js"), "module.exports = 0;\n");
}

#[test]
fn a_components_own_copy_follows_its_version() {
    let h = workspace(true);
    let out = h.bit("install");
    let own = h.path("packages/a/node_modules/depish");
    assert!(
        !std::fs::symlink_metadata(&own)
            .unwrap()
            .file_type()
            .is_symlink(),
        "a real copy: {out}"
    );
    assert_eq!(
        version_at(&h, "packages/a/node_modules/depish").as_deref(),
        Some("1.0.0"),
        "{out}"
    );
    assert_eq!(
        version_at(&h, "node_modules/depish").as_deref(),
        Some("2.0.0"),
        "{out}"
    );
    // a package placed by hand, in the same node_modules and in another component's
    handmade(&h, "packages/a/node_modules");
    handmade(&h, "packages/b/node_modules");
    // the root's version now: its copy goes, and it resolves the root's
    write_a(&h, "2.0.0");
    let out = h.bit("install");
    assert!(
        !own.exists(),
        "a stale nested copy shadows the root's version: {out}"
    );
    let seen = std::process::Command::new("node")
        .current_dir(h.path("packages/a"))
        .args(["-p", "require('depish/package.json').version"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&seen.stdout).trim(), "2.0.0");
    // what bitx didn't place stays; the root's own copy stays
    assert!(
        h.path("packages/a/node_modules/handmade/package.json")
            .is_file(),
        "{out}"
    );
    assert!(
        h.path("packages/b/node_modules/handmade/package.json")
            .is_file(),
        "{out}"
    );
    assert_eq!(
        version_at(&h, "node_modules/depish").as_deref(),
        Some("2.0.0"),
        "{out}"
    );
}

/// The record of bitx's copies is never followed through a symlink: a component whose node_modules is a link (to a
/// folder outside it) keeps what's there, even with a record naming it
#[test]
#[cfg(unix)]
fn a_symlinked_node_modules_is_never_cleaned() {
    let h = workspace(true);
    h.bit("install");
    handmade(&h, "elsewhere");
    std::fs::create_dir_all(h.path("packages/b")).unwrap();
    std::os::unix::fs::symlink(h.path("elsewhere"), h.path("packages/b/node_modules")).unwrap();
    // a record (forged here) naming a copy behind the link
    h.write(
        "node_modules/.bitx-own-copies.json",
        &json!(["packages/b/node_modules/handmade", "node_modules/depish"]).to_string(),
    );
    write_a(&h, "2.0.0");
    let out = h.bit("install");
    assert!(h.path("elsewhere/handmade/package.json").is_file(), "{out}");
    assert_eq!(
        version_at(&h, "node_modules/depish").as_deref(),
        Some("2.0.0"),
        "the root's own copy: {out}"
    );
}

/// The isolated layout (pnpm's) places no copies: a package placed by hand in a component's node_modules stays
#[test]
fn the_isolated_layout_leaves_a_components_node_modules_alone() {
    let h = workspace(false);
    h.bit("install");
    handmade(&h, "packages/a/node_modules");
    write_a(&h, "2.0.0");
    let out = h.bit("install");
    assert!(
        h.path("packages/a/node_modules/handmade/package.json")
            .is_file(),
        "{out}"
    );
    assert!(!h.path("node_modules/.bitx-own-copies.json").exists());
}

fn resolved_by_a(h: &Helper) -> String {
    let out = std::process::Command::new("node")
        .current_dir(h.path("packages/a"))
        .args(["-p", "require('depish/package.json').version"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Leaving the hoisted layout: the copy goes before the isolated links are made, so the component's own version is
/// linked in its place (a plain install notices the switch)
#[test]
fn leaving_the_hoisted_layout_keeps_a_components_own_version() {
    let h = workspace(true);
    h.bit("install");
    assert_eq!(resolved_by_a(&h), "1.0.0");
    let src = h
        .read("workspace.jsonc")
        .replacen("\n    \"nodeLinker\": \"hoisted\",", "", 1);
    h.write("workspace.jsonc", &src);
    let out = h.bit("install");
    assert!(!out.contains("already up to date"), "{out}");
    assert_eq!(
        resolved_by_a(&h),
        "1.0.0",
        "its own version, not the root's: {out}"
    );
    assert!(
        std::fs::symlink_metadata(h.path("packages/a/node_modules/depish"))
            .unwrap()
            .file_type()
            .is_symlink(),
        "{out}"
    );
    assert!(!h.path("node_modules/.bitx-own-copies.json").exists());
    let again = h.bit("install");
    assert_eq!(resolved_by_a(&h), "1.0.0", "{again}");
}

/// A snapped component's graph links its own version, and its range, changed since, takes the root's: the copy the
/// graph rule placed in this same install goes (left there, it shadows the root's)
#[test]
fn a_copy_placed_and_unlinked_in_one_install_goes() {
    let h = workspace(true);
    h.bit("install");
    h.bit("tag --message first");
    assert_eq!(resolved_by_a(&h), "1.0.0");
    write_a(&h, "^2.0.0");
    let out = h.bit("install");
    assert_eq!(resolved_by_a(&h), "2.0.0", "{out}");
    assert!(!h.path("packages/a/node_modules/depish").exists(), "{out}");
}

/// A record naming a path through a symlink above node_modules, or a folder that isn't a current component's (a
/// removed component's, kept by hand now), or a copy at another version than recorded: nothing is removed
#[test]
#[cfg(unix)]
fn the_record_never_reaches_beyond_bitxs_own_copies() {
    let h = workspace(true);
    h.bit("install");
    // outside the workspace, through a linked project folder
    let outside = tempfile_dir(&h, "outside-ws");
    std::fs::create_dir_all(outside.join("node_modules/victim")).unwrap();
    std::fs::write(
        outside.join("node_modules/victim/package.json"),
        r#"{ "name": "victim", "version": "1.0.0" }"#,
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, h.path("linkedproj")).unwrap();
    // a removed component's folder, its node_modules kept by hand
    handmade(&h, "packages-old/x/node_modules");
    // packages/a's copy replaced by hand with another version
    h.write(
        "node_modules/.bitx-own-copies.json",
        &json!({
            "linkedproj/node_modules/victim": "1.0.0",
            "packages-old/x/node_modules/handmade": "0.0.1",
            "packages/a/node_modules/../../x": "1.0.0",
            "packages/a/node_modules/..\\..\\x": "1.0.0",
            "packages/a/node_modules/depish": "9.9.9"
        })
        .to_string(),
    );
    write_a(&h, "2.0.0");
    let out = h.bit("install");
    assert!(
        outside.join("node_modules/victim/package.json").is_file(),
        "{out}"
    );
    assert!(
        h.path("packages-old/x/node_modules/handmade/package.json")
            .is_file(),
        "{out}"
    );
    // (the copy at 1.0.0 isn't the 9.9.9 recorded: kept - and this install records nothing for it)
    assert_eq!(
        version_at(&h, "packages/a/node_modules/depish").as_deref(),
        Some("1.0.0"),
        "{out}"
    );
}

fn tempfile_dir(h: &Helper, name: &str) -> std::path::PathBuf {
    let d = h.root.join(name);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// a depish package placed by hand at `dir` (its own version)
fn handmade_depish(h: &Helper, dir: &str, version: &str) {
    h.write(
        &format!("{dir}/depish/package.json"),
        &json!({ "name": "depish", "version": version }).to_string(),
    );
    h.write(
        &format!("{dir}/depish/index.js"),
        "module.exports = 'by hand';\n",
    );
}

/// The hoisted placement replaces only what's bitx's: a package placed by hand where a component's own version goes
/// is kept (and said), as the isolated layout leaves what isn't a link alone
#[test]
fn a_hand_placed_package_where_a_copy_goes_is_kept() {
    let h = workspace(true);
    handmade_depish(&h, "packages/a/node_modules", "0.9.0");
    let out = h.bit("install");
    assert_eq!(
        version_at(&h, "packages/a/node_modules/depish").as_deref(),
        Some("0.9.0"),
        "{out}"
    );
    assert!(
        out.contains("kept packages/a/node_modules/depish") && out.contains("not placed by bitx"),
        "{out}"
    );
    let record =
        std::fs::read_to_string(h.path("node_modules/.bitx-own-copies.json")).unwrap_or_default();
    assert!(
        !record.contains("packages/a"),
        "not recorded as bitx's: {record}"
    );
}

/// A package placed by hand at the very version the component gets is left as it is - and not recorded as bitx's: a
/// later install doesn't remove it when the component takes the root's version
#[test]
fn a_hand_placed_package_at_the_wanted_version_isnt_taken_as_bitxs() {
    let h = workspace(true);
    handmade_depish(&h, "packages/a/node_modules", "1.0.0");
    let out = h.bit("install");
    assert_eq!(
        h.read("packages/a/node_modules/depish/index.js"),
        "module.exports = 'by hand';\n",
        "{out}"
    );
    write_a(&h, "2.0.0");
    let out = h.bit("install");
    assert!(
        h.path("packages/a/node_modules/depish/package.json")
            .is_file(),
        "{out}"
    );
}

/// A component whose node_modules is a symlink to a folder outside the workspace: nothing is placed through it
#[test]
#[cfg(unix)]
fn nothing_is_placed_through_a_symlinked_node_modules() {
    let h = workspace(true);
    let outside = tempfile_dir(&h, "outside-nm");
    handmade_depish(&h, "../outside-nm", "0.9.0");
    std::fs::write(outside.join("depish/precious.txt"), "keep me\n").unwrap();
    std::os::unix::fs::symlink(&outside, h.path("packages/a/node_modules")).unwrap();
    let out = h.bit("install");
    assert_eq!(
        std::fs::read_to_string(outside.join("depish/precious.txt")).unwrap(),
        "keep me\n",
        "{out}"
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("depish/index.js")).unwrap(),
        "module.exports = 'by hand';\n",
        "{out}"
    );
    assert!(
        out.contains("kept packages/a/node_modules/depish") && out.contains("symlink"),
        "{out}"
    );
}
