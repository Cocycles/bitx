//! `bit add` on Harmony (e2e/harmony/add-harmony.e2e.ts): tracking errors, and the workspace-root component
//! (`bit add . --root`, rootDir "."), its env, snaps, import onto ".", `trackAllFiles` and `bit clone`.
//! Assertions are on state: `.bitmap`, `show`/`status`/`cat-component` JSON, files on disk, exit codes.
//!
//! (`showAspectConfig` reads `show --json`'s configuration section.)
//!
//! Skipped (not applicable):
//! - `snapping only the new component › should snap the modified root along, and say so`: the part that is not
//!   console wording (the root's head moved) is asserted; the "is the workspace-root component" message is not.
//! - `cloning … › should report the root version and the number of components`: only legacy's console wording.

use crate::common;

use common::*;
use std::fs;
use std::path::Path;
use std::process::Command;

const REMOTE: &str = "remote-scope";
const ROOT_ASPECT: &str = "teambit.workspace/workspace-root";

// ---------- helpers ----------

/// `show <id> --json`: the fragment titled `title`.
fn show_fragment(h: &Helper, id: &str, title: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == title)
        .map(|f| f["json"].clone())
        .unwrap_or(Value::Null)
}

/// `getComponentFiles`: the `files` fragment of `show --json`.
fn component_files(h: &Helper, id: &str) -> Vec<String> {
    show_fragment(h, id, "files")
        .as_array()
        .unwrap_or_else(|| panic!("no files for {id}"))
        .iter()
        .map(|f| f.as_str().unwrap().to_string())
        .collect()
}

/// `env.getComponentEnv`: the `env` fragment of `show --json`.
fn env_of(h: &Helper, id: &str) -> String {
    show_fragment(h, id, "env")
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn cat(h: &Helper, id: &str) -> Value {
    h.json(&format!("cat-component {id}"))
}

fn head(h: &Helper, id: &str) -> String {
    cat(h, id)["head"]
        .as_str()
        .unwrap_or_else(|| panic!("no head for {id}"))
        .to_string()
}

/// The data of the workspace-root aspect on a version object (Null when absent).
fn root_data(h: &Helper, id: &str) -> Value {
    cat(h, id)["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| e["name"] == ROOT_ASPECT)
        .map(|e| e["data"].clone())
        .unwrap_or(Value::Null)
}

/// `getHeadOfLane`: the head of `comp` in the lane object.
fn head_of_lane(h: &Helper, lane: &str, comp: &str) -> String {
    let l = h.json(&format!("cat-lane {lane}"));
    l["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"]["name"] == comp)
        .and_then(|c| c["head"].as_str())
        .unwrap_or_else(|| panic!("{comp} not on lane {lane}: {l}"))
        .to_string()
}

fn len(v: &Value) -> usize {
    v.as_array().map(|a| a.len()).unwrap_or(0)
}

fn modified(h: &Helper) -> usize {
    len(&h.status()["modifiedComponents"])
}

/// The issue types `status --json` reports on the component whose id contains `name`.
fn issues_of(status: &Value, name: &str) -> Vec<String> {
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["id"].as_str().unwrap_or_default().contains(name))
        .map(|c| {
            c["issues"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| i["type"].as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// `getPackageNameByCompName(name, false)`: the remote scope with no owner prefix.
fn package_name(name: &str) -> String {
    format!("@{REMOTE}/{}", name.replace('/', "."))
}

/// workspace.jsonc without its comments, parsed.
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

fn workspace_jsonc(h: &Helper) -> Value {
    serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap()
}

/// `workspaceJsonc.addKeyValToWorkspace`.
fn set_workspace_key(h: &Helper, key: &str, val: Value) {
    let mut v = workspace_jsonc(h);
    v["teambit.workspace/workspace"][key] = val;
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `workspaceJsonc.addPolicyToDependencyResolver`.
fn add_policy(h: &Helper, policy: Value) {
    let mut v = workspace_jsonc(h);
    let dr = &mut v["teambit.dependencies/dependency-resolver"];
    if !dr.is_object() {
        *dr = json!({});
    }
    let p = &mut dr["policy"];
    if !p.is_object() {
        *p = json!({});
    }
    for (k, val) in policy.as_object().unwrap() {
        if !p[k].is_object() {
            p[k] = json!({});
        }
        for (dep, ver) in val.as_object().unwrap() {
            p[k][dep] = ver.clone();
        }
    }
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

fn bitmap_at(dir: &Path) -> Value {
    let s = fs::read_to_string(dir.join(".bitmap")).unwrap();
    serde_json::from_str(&s[s.find('{').unwrap()..]).unwrap()
}

/// Run bitx in `cwd` (anywhere in the case, not necessarily a workspace), with the case's HOME.
fn run_in(h: &Helper, cwd: &Path, args: &[&str]) -> (bool, String) {
    let o = Command::new(bin())
        .current_dir(cwd)
        .args(args)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap();
    (
        o.status.success(),
        strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )),
    )
}

/// `cleanWorkspace` + `addRemoteScope(…, global)`: the workspace dir emptied, the remote registered globally (there's
/// no workspace to register it in).
fn clean_with_global_remote(h: &Helper) {
    for e in fs::read_dir(&h.ws).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() && !p.is_symlink() {
            fs::remove_dir_all(p).unwrap();
        } else {
            fs::remove_file(p).unwrap();
        }
    }
    let remote = format!("file://{}", h.root.join(REMOTE).display());
    let (ok, out) = run_in(h, &h.root, &["remote", "add", &remote, "-g"]);
    assert!(ok, "remote add -g failed:\n{out}");
}

/// `comp1/index.js` tracked as comp1 (not `populateComponents`, which writes an app.js at the root requiring './comp1').
fn comp1(h: &Helper) {
    h.write("comp1/index.js", "module.exports = () => \"comp1\";\n");
    h.bit("add comp1 -i comp1");
}

fn add_root(h: &Helper) {
    h.write("README.md", "# workspace root\n");
    h.bit("add . -i ws-root --root");
}

// ---------- adding files / a nested directory ----------

/// adding files when workspace is new › should throw an error AddingIndividualFiles
#[test]
fn adding_an_individual_file_fails() {
    let h = Helper::with_remote(REMOTE);
    h.write("bar/foo.js", FOO_FIXTURE);
    let before = h.bitmap();
    h.fails("add bar/foo.js");
    assert_eq!(h.bitmap(), before, "nothing is tracked");
}

/// add a directory inside an existing component › should throw a descriptive error about parent-dir is tracked
#[test]
fn adding_a_directory_inside_a_component_fails() {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    h.write("comp1/foo/foo.ts", "");
    let before = h.bitmap();
    h.fails("add comp1/foo");
    assert_eq!(h.bitmap(), before, "the nested dir is not tracked");
}

// ---------- adding the workspace root as a component ----------

/// `populateComponents(1)` + README.md, `.` added as ws-root, LICENSE written after: (h, ws-root's files).
fn root_with_populated() -> (Helper, Vec<String>) {
    let h = Helper::with_remote(REMOTE);
    h.populate_in(REMOTE, 1);
    add_root(&h);
    h.write("LICENSE", "MIT\n");
    let files = component_files(&h, "ws-root");
    (h, files)
}

/// adding the workspace root as a component › should save "." as the rootDir
#[test]
fn root_component_rootdir_is_dot() {
    let (h, _) = root_with_populated();
    assert_eq!(h.bitmap()["ws-root"]["rootDir"], ".");
}

/// adding the workspace root as a component › should own the root files, including files added after it was tracked
#[test]
fn root_component_owns_root_files_added_later() {
    let (_h, files) = root_with_populated();
    assert!(files.contains(&"README.md".into()), "{files:?}");
    assert!(files.contains(&"LICENSE".into()), "{files:?}");
}

/// adding the workspace root as a component › should not claim the files of the component nested inside it
#[test]
fn root_component_does_not_claim_nested_component_files() {
    let (_h, files) = root_with_populated();
    assert!(!files.iter().any(|f| f.starts_with("comp1/")), "{files:?}");
}

/// adding the workspace root as a component › should track .bitmap, so a git-free workspace can be restored from the scope
#[test]
fn root_component_tracks_bitmap() {
    let (_h, files) = root_with_populated();
    assert!(files.contains(&".bitmap".into()), "{files:?}");
}

/// A regular component skips only the map at its own rootDir: a test fixture's workspace map deeper in it is one of its
/// files (legacy's getScanIgnorePatterns: `<rootDir>/.bitmap`; Bit's e2e-helper versions such fixtures). Only the
/// workspace-root component leaves out every nested map (`*/**/.bitmap`, above).
#[test]
fn a_component_tracks_a_fixture_bitmap_below_its_root() {
    let h = Helper::new();
    comp1(&h);
    h.write("comp1/fixtures/ws/.bitmap", "{}\n");
    h.write("comp1/.bitmap", "{}\n");
    let files = component_files(&h, "comp1");
    assert!(files.contains(&"fixtures/ws/.bitmap".into()), "{files:?}");
    assert!(!files.contains(&".bitmap".into()), "{files:?}");
}

/// adding the workspace root as a component › should not claim the local scope directory
#[test]
fn root_component_does_not_claim_local_scope() {
    let (_h, files) = root_with_populated();
    assert!(!files.iter().any(|f| f.starts_with(".bit/")), "{files:?}");
}

/// adding the workspace root as a component › should not be linked into node_modules, unlike a regular component
#[test]
fn root_component_is_not_linked() {
    let (h, _) = root_with_populated();
    h.bit("link");
    assert!(h
        .path(&format!("node_modules/{}", package_name("comp1")))
        .exists());
    assert!(h
        .path(&format!("node_modules/{}", package_name("ws-root")))
        .symlink_metadata()
        .is_err());
}

// ---------- workspace-root component and .bitmap ----------

/// comp1 + ws-root, snapped.
fn root_snapped() -> Helper {
    let h = Helper::with_remote(REMOTE);
    comp1(&h);
    add_root(&h);
    h.bit("snap --ignore-issues *");
    h
}

/// workspace-root component and .bitmap › should not be modified right after snapping, despite tracking .bitmap
#[test]
fn root_not_modified_after_snap() {
    let h = root_snapped();
    assert_eq!(modified(&h), 0);
}

/// workspace-root component and .bitmap › should not be modified on the quick-status path either, which hashes the files on disk
#[test]
fn root_not_modified_on_quick_status() {
    let h = root_snapped();
    let quick = h.json("status --quick");
    assert_eq!(len(&quick["modified"]), 0, "{quick}");
}

/// workspace-root component and .bitmap › should record on the nested component the root it was snapped in, at the version the root got in that snap
#[test]
fn nested_component_records_its_root() {
    let h = root_snapped();
    let root_head = head(&h, "ws-root");
    assert_eq!(
        root_data(&h, "comp1@latest"),
        json!({ "root": format!("{REMOTE}/ws-root@{root_head}") })
    );
}

/// workspace-root component and .bitmap › should mark the root component itself as such in its aspect data
#[test]
fn root_component_marked_is_root() {
    let h = root_snapped();
    assert_eq!(root_data(&h, "ws-root@latest"), json!({ "isRoot": true }));
}

/// `root_snapped` + comp2 added: (h, the root's head before).
fn root_snapped_then_comp2() -> (Helper, String) {
    let h = root_snapped();
    let before = head(&h, "ws-root");
    h.write("comp2/index.js", "module.exports = () => \"comp2\";\n");
    h.bit("add comp2 -i comp2");
    (h, before)
}

/// … › adding a new component inside the workspace root › should let the new component take the files from the root component
#[test]
fn new_component_takes_files_from_root() {
    let (h, _) = root_snapped_then_comp2();
    let files = component_files(&h, "ws-root");
    assert!(!files.iter().any(|f| f.starts_with("comp2/")), "{files:?}");
}

/// … › adding a new component inside the workspace root › should mark the root component as modified, because the map changed
#[test]
fn root_modified_when_map_changes() {
    let (h, _) = root_snapped_then_comp2();
    assert_eq!(modified(&h), 1);
}

/// … › snapping only the new component › should snap the modified root along (the message is legacy wording);
/// should record the root on the new component at the version it got in that snap; should converge again
#[test]
fn snapping_a_new_member_snaps_the_root_along() {
    let (h, before) = root_snapped_then_comp2();
    h.bit("snap comp2 --ignore-issues *");
    let root_head = head(&h, "ws-root");
    assert_ne!(root_head, before, "the root is snapped along");
    assert_eq!(
        root_data(&h, "comp2@latest"),
        json!({ "root": format!("{REMOTE}/ws-root@{root_head}") })
    );
    assert_eq!(modified(&h), 0, "converges again");
}

/// … › tagging a member with an explicit version while the root is modified › should give the root a patch bump of
/// its own rather than the version meant for the member
#[test]
fn tag_ver_on_member_gives_root_a_patch() {
    let h = root_snapped();
    h.write("README.md", "# workspace root, edited\n");
    h.write("comp1/index.js", "module.exports = () => \"comp1 v2\";\n");
    h.bit("tag comp1 --ver 1.0.0 --ignore-issues *");
    let bm = h.bitmap();
    assert_eq!(bm["comp1"]["version"], "1.0.0");
    assert_eq!(bm["ws-root"]["version"], "0.0.1");
}

// ---------- removing the workspace-root component ----------

fn root_removed() -> Helper {
    let h = Helper::with_remote(REMOTE);
    comp1(&h);
    h.write("untracked-by-bit.txt", "not a component file\n");
    add_root(&h);
    let pkg = package_name("ws-root");
    h.write(&format!("node_modules/{pkg}/index.js"), "");
    h.write(
        "package.json",
        &json!({ "dependencies": { pkg.clone(): "1.0.0" } }).to_string(),
    );
    h.bit("remove ws-root --silent");
    h
}

/// removing the workspace-root component › should not drop a package.json dependency that shares its derived package
/// name; should not delete the workspace; should keep the other component tracked; should not delete a dependency
/// that shares its derived package name
#[test]
fn removing_the_root_keeps_the_workspace() {
    let h = root_removed();
    let pkg = package_name("ws-root");
    let pj: Value = serde_json::from_str(&h.read("package.json")).unwrap();
    assert!(pj["dependencies"].get(&pkg).is_some(), "{pj}");
    for f in [
        ".bitmap",
        "comp1/index.js",
        "untracked-by-bit.txt",
        "README.md",
    ] {
        assert!(h.path(f).exists(), "{f} deleted");
    }
    assert!(h.bitmap().get("comp1").is_some());
    assert!(h.path(&format!("node_modules/{pkg}/index.js")).exists());
}

// ---------- writing the workspace-root component to the filesystem ----------

/// comp1 + ws-root (README.md, docs/guide.md) snapped twice: (h, the root's first snap).
fn root_snapped_twice() -> (Helper, String) {
    let h = Helper::with_remote(REMOTE);
    comp1(&h);
    h.write("docs/guide.md", "# guide\n");
    add_root(&h);
    h.bit("snap --ignore-issues *");
    let first = head(&h, "ws-root");
    h.write("README.md", "# workspace root v2\n");
    h.bit("snap --ignore-issues *");
    (h, first)
}

/// writing the workspace-root component to the filesystem › should check out an earlier version of it without throwing
#[test]
fn checkout_earlier_root_version() {
    let (h, first) = root_snapped_twice();
    h.bit(&format!("checkout {first} ws-root -x"));
    assert_eq!(h.read("README.md"), "# workspace root\n");
}

/// … › importing it into another workspace › should not write a .bitmap outside the workspace root; should not be
/// modified by the map it left behind
#[test]
fn importing_root_elsewhere_writes_no_nested_bitmap() {
    let (h, _) = root_snapped_twice();
    h.bit("export");
    let w = h.another_workspace("ws2", REMOTE);
    w.bit("import remote-scope/ws-root -x");
    let mut bitmaps = Vec::new();
    find_named(&w.ws, &w.ws, ".bitmap", &mut bitmaps);
    assert_eq!(bitmaps, vec![".bitmap".to_string()]);
    assert_eq!(len(&w.status()["modifiedComponents"]), 0);
}

/// Every file named `name` under `dir` (no node_modules, no .bit), relative to `base`.
fn find_named(base: &Path, dir: &Path, name: &str, out: &mut Vec<String>) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        let n = e.file_name().to_string_lossy().to_string();
        if p.is_dir() && !p.is_symlink() {
            if n != "node_modules" && n != ".bit" {
                find_named(base, &p, name, out);
            }
        } else if n == name {
            out.push(p.strip_prefix(base).unwrap().to_string_lossy().to_string());
        }
    }
}

/// `root_snapped_twice` exported, imported onto "." of a fresh workspace.
fn root_imported_onto_dot() -> (Helper, Helper) {
    let (h, _) = root_snapped_twice();
    h.bit("export");
    let w = h.another_workspace("ws2", REMOTE);
    w.bit("import remote-scope/ws-root --path . -x");
    (h, w)
}

/// … › importing it onto the root of an empty workspace › should write its files at the workspace root; should
/// record "." as its rootDir; should keep the empty env; should leave the live .bitmap alone
#[test]
fn importing_root_onto_dot_restores_it() {
    let (_h, w) = root_imported_onto_dot();
    assert_eq!(w.read("README.md"), "# workspace root v2\n");
    let bm = w.bitmap();
    assert_eq!(bm["ws-root"]["rootDir"], ".");
    assert_eq!(env_of(&w, "ws-root"), "teambit.harmony/empty-env");
    assert!(
        bm.get("comp1").is_none(),
        "the exported .bitmap's comp1 is not inherited"
    );
}

/// … › importing it onto the root of an empty workspace › should refuse to move it out of the workspace root
#[test]
fn importing_root_into_another_dir_is_refused() {
    let (_h, w) = root_imported_onto_dot();
    w.fails("import remote-scope/ws-root --path some-dir --override -x");
    assert!(w.path("workspace.jsonc").is_file());
    assert!(w.path(".bitmap").is_file());
}

/// … › importing it onto the root of an empty workspace › should refuse a second import without --override once the
/// user changed a root file, not overwrite it
#[test]
fn reimporting_modified_root_is_refused() {
    let (_h, w) = root_imported_onto_dot();
    set_workspace_key(&w, "name", json!("renamed"));
    w.fails("import remote-scope/ws-root --path . -x");
    assert_eq!(
        workspace_jsonc(&w)["teambit.workspace/workspace"]["name"],
        "renamed"
    );
}

/// … › importing it onto the root of an empty workspace › should refuse to write through a symlink in the way of a
/// root file even with --override
#[test]
fn reimporting_root_through_a_symlink_is_refused() {
    let (h, w) = root_imported_onto_dot();
    let outside = h.root.join("outside-ws2");
    fs::create_dir_all(&outside).unwrap();
    fs::remove_dir_all(w.path("docs")).unwrap();
    symlink(&outside, w.path("docs")).unwrap();
    w.fails("import remote-scope/ws-root --override -x");
    assert!(!outside.join("guide.md").exists());
}

/// … › importing it onto the root of a fresh workspace that has its own files › should refuse to overwrite them
/// without --override, even though nothing is tracked yet
#[test]
fn importing_root_over_own_files_is_refused() {
    let (h, _) = root_snapped_twice();
    h.bit("export");
    let w = h.another_workspace("ws2", REMOTE);
    w.write("README.md", "# my own readme\n");
    w.fails("import remote-scope/ws-root --path . -x");
    assert_eq!(w.read("README.md"), "# my own readme\n");
}

/// … › importing it onto the root with a directory in the way › should report a directory at a file path as a
/// conflict rather than fail reading it
#[test]
fn importing_root_with_a_dir_in_the_way_is_refused() {
    let (h, _) = root_snapped_twice();
    h.bit("export");
    let w = h.another_workspace("ws2", REMOTE);
    fs::create_dir_all(w.path("README.md")).unwrap();
    let out = w.fails("import remote-scope/ws-root --path . -x");
    assert!(
        out.contains("--override"),
        "a conflict pointing at --override, not a read failure:\n{out}"
    );
}

/// … › importing it onto the root of a workspace that already tracks components › should refuse to overwrite the
/// root files without --override; should overwrite them with --override
#[test]
fn importing_root_into_a_tracking_workspace_needs_override() {
    let (h, _) = root_snapped_twice();
    h.bit("export");
    let w = h.another_workspace("ws2", REMOTE);
    w.write("comp2/index.js", "module.exports = () => \"comp2\";\n");
    w.bit("add comp2 -i comp2");
    w.write("README.md", "# my own readme\n");
    w.fails("import remote-scope/ws-root --path . -x");
    assert_eq!(w.read("README.md"), "# my own readme\n");
    w.bit("import remote-scope/ws-root --path . --override -x");
    assert_eq!(w.read("README.md"), "# workspace root v2\n");
}

// ---------- a member imported on its own into a workspace that has no root ----------

/// comp1 + ws-root tagged and exported; comp1 alone imported into a fresh workspace: (h, w, the root id@0.0.1).
fn member_imported_alone() -> (Helper, Helper, String) {
    let h = Helper::with_remote(REMOTE);
    comp1(&h);
    add_root(&h);
    h.bit("tag --ignore-issues *");
    h.bit("export");
    let w = h.another_workspace("ws2", REMOTE);
    w.bit("import remote-scope/comp1 -x");
    (h, w, format!("{REMOTE}/ws-root@0.0.1"))
}

/// a member imported on its own … › should carry the root it was tagged in as aspect data on the version it imported;
/// should not bring the root component along
#[test]
fn member_imported_alone_carries_root_pointer_only() {
    let (_h, w, root) = member_imported_alone();
    assert_eq!(root_data(&w, "comp1@0.0.1"), json!({ "root": root }));
    assert!(w.bitmap().get("ws-root").is_none());
    let ids: Vec<Value> = w
        .json("list")
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].clone())
        .collect();
    assert_eq!(ids, vec![json!(format!("{REMOTE}/comp1"))]);
}

/// … › tagging it here, where there is no root to record › should drop the root of the workspace it came from; should
/// leave the version it was imported at untouched
#[test]
fn member_tagged_without_root_drops_pointer() {
    let (_h, w, root) = member_imported_alone();
    w.bit("tag --unmodified");
    assert!(root_data(&w, "comp1@0.0.2").get("root").is_none());
    assert_eq!(root_data(&w, "comp1@0.0.1"), json!({ "root": root }));
}

// ---------- env of the workspace-root component ----------

fn root_env_ws() -> Helper {
    let h = Helper::with_remote(REMOTE);
    comp1(&h);
    add_root(&h);
    h
}

/// env of the workspace-root component › should be tracked with the empty env, not the regular default env; should
/// record that env in .bitmap as explicit config; should leave the env of a regular component alone
#[test]
fn root_gets_the_empty_env() {
    let h = root_env_ws();
    assert_eq!(env_of(&h, "ws-root"), "teambit.harmony/empty-env");
    assert_eq!(
        h.bitmap()["ws-root"]["config"]["teambit.envs/envs"]["env"],
        "teambit.harmony/empty-env"
    );
    assert_eq!(env_of(&h, "comp1"), "teambit.harmony/node");
}

/// env of the workspace-root component › should get no dependency policy from an env, unlike a regular component
#[test]
fn root_gets_no_env_policy() {
    let h = root_env_ws();
    // `showAspectConfig`: the aspect's entry in `show --json`'s configuration section
    let env_policy = |name: &str| -> Vec<String> {
        let show = h.json(&format!("show {name}"));
        let v = show
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["title"] == "configuration")
            .and_then(|s| s["json"].as_array().cloned())
            .into_iter()
            .flatten()
            .find(|c| c["id"] == "teambit.dependencies/dependency-resolver")
            .unwrap_or(Value::Null);
        v["data"]["policy"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["source"] == "env")
            .map(|e| e["dependencyId"].as_str().unwrap_or_default().to_string())
            .collect()
    };
    assert!(env_policy("comp1").contains(&"@types/node".to_string()));
    assert!(env_policy("ws-root").is_empty());
}

/// env of the workspace-root component › should not report compiler-derived issues, while a regular component still
/// does; should not report missing links from node_modules, it is never linked there
#[test]
fn root_has_no_compiler_or_link_issues() {
    let h = root_env_ws();
    let status = h.status();
    assert!(!issues_of(&status, "ws-root").contains(&"MissingDists".to_string()));
    // a regular component, never compiled, does (its env has a compiler)
    assert!(
        issues_of(&status, "comp1").contains(&"MissingDists".to_string()),
        "{status}"
    );
    assert!(
        !issues_of(&status, "ws-root").contains(&"MissingLinksFromNodeModulesToSrc".to_string())
    );
}

/// env of the workspace-root component › should not report a duplicate component-and-package issue for the root, it
/// is not a package
#[test]
fn root_is_not_a_duplicate_package() {
    let h = root_env_ws();
    add_policy(
        &h,
        json!({ "dependencies": { package_name("ws-root"): "1.0.0" } }),
    );
    let status = h.status();
    assert!(!issues_of(&status, "ws-root").contains(&"DuplicateComponentAndPackage".to_string()));
}

/// … › when a root file has a relative import into a component and requires a missing package › should report no
/// issue, the root files are not parsed for dependencies; should snap with no dependencies
#[test]
fn root_files_are_not_parsed_for_dependencies() {
    let h = root_env_ws();
    h.write(
        "app.js",
        "require('./comp1');\nrequire('some-package-that-is-not-installed');\n",
    );
    assert!(issues_of(&h.status(), "ws-root").is_empty());
    h.bit("snap ws-root");
    let v = cat(&h, "ws-root@latest");
    assert_eq!(v["dependencies"], json!([]));
    assert_eq!(v["packageDependencies"], json!({}));
}

// ---------- trackAllFiles + bit clone ----------

/// trackAllFiles on; comp1 with its own package.json/tsconfig.json; a root package.json; ws-root snapped, exported,
/// the workspace emptied and cloned back from the root.
fn cloned_with_track_all_files() -> Helper {
    let h = Helper::with_remote(REMOTE);
    set_workspace_key(&h, "trackAllFiles", json!(true));
    h.write("comp1/index.js", "module.exports = () => \"comp1\";\n");
    h.write(
        "comp1/package.json",
        "{ \"name\": \"comp1\", \"version\": \"0.0.1\" }\n",
    );
    h.write("comp1/tsconfig.json", "{}\n");
    h.bit("add comp1 -i comp1");
    h.write(
        "package.json",
        "{ \"name\": \"monorepo\", \"private\": true }\n",
    );
    add_root(&h);
    h.bit("snap --ignore-issues *");
    h.bit("export");
    clean_with_global_remote(&h);
    let (ok, out) = run_in(
        &h,
        &h.ws,
        &["clone", &format!("{REMOTE}/ws-root"), ".", "-x"],
    );
    assert!(ok, "clone failed:\n{out}");
    h
}

/// trackAllFiles › cloning the workspace from its root component › should write the root files, the manifests
/// included; should take the workspace.jsonc of the root over the one the init generates; should write every
/// component the root lists into the directory it records; should come out clean
#[test]
fn clone_restores_the_workspace() {
    let h = cloned_with_track_all_files();
    assert_eq!(
        h.read("package.json"),
        "{ \"name\": \"monorepo\", \"private\": true }\n"
    );
    assert_eq!(h.read("README.md"), "# workspace root\n");
    assert_eq!(
        workspace_jsonc(&h)["teambit.workspace/workspace"]["trackAllFiles"],
        true
    );
    assert_eq!(h.bitmap()["comp1"]["rootDir"], "comp1");
    assert!(h.path("comp1/package.json").is_file());
    assert!(h.path("comp1/tsconfig.json").is_file());
    let status = h.status();
    assert_eq!(len(&status["modifiedComponents"]), 0, "{status}");
    assert_eq!(len(&status["newComponents"]), 0, "{status}");
}

/// trackAllFiles › cloning … › should refuse a component the remote does not have, leaving no directory behind.
/// (bitx: a component that is not a workspace-root component is cloned alone into a new workspace - legacy refused
/// it)
#[test]
fn clone_refuses_missing_ids_and_clones_non_roots_alone() {
    let h = cloned_with_track_all_files();
    let target = h.root.join("never-exported");
    let (ok, out) = run_in(
        &h,
        &h.root,
        &[
            "clone",
            &format!("{REMOTE}/never-exported"),
            target.to_str().unwrap(),
            "-x",
        ],
    );
    assert!(!ok, "clone never-exported succeeded:\n{out}");
    assert!(!target.exists(), "never-exported left behind");
    let target = h.root.join("not-a-root");
    let (ok, out) = run_in(
        &h,
        &h.root,
        &[
            "clone",
            &format!("{REMOTE}/comp1"),
            target.to_str().unwrap(),
            "-x",
        ],
    );
    assert!(ok, "clone comp1 failed:\n{out}");
    let bm = bitmap_at(&target);
    assert!(
        bm.get("comp1").is_some() && bm.get("ws-root").is_none(),
        "{bm}"
    );
    assert!(
        !target.join("README.md").exists(),
        "the root files came along"
    );
}

// ---------- cloning a workspace as it is on a lane ----------

struct LaneClone {
    h: Helper,
    comp1_main: String,
    comp2_main: String,
    comp1_lane: String,
    root_lane: String,
    root_main: String,
}

fn cloned_on_lane() -> LaneClone {
    let h = Helper::with_remote(REMOTE);
    h.write("comp1/index.js", "module.exports = () => \"comp1\";\n");
    h.write("comp2/index.js", "module.exports = () => \"comp2\";\n");
    h.write("README.md", "# on main\n");
    h.bit("add comp1 -i comp1");
    h.bit("add comp2 -i comp2");
    h.bit("add . -i ws-root --root");
    h.bit("snap --ignore-issues *");
    h.bit("export");
    let comp1_main = head(&h, "comp1");
    let comp2_main = head(&h, "comp2");
    h.bit("lane create dev");
    h.write("comp1/index.js", "module.exports = () => \"comp1 v2\";\n");
    h.write("README.md", "# on the lane\n");
    h.bit("snap --ignore-issues *");
    h.bit("export");
    let comp1_lane = head_of_lane(&h, "dev", "comp1");
    let root_lane = head_of_lane(&h, "dev", "ws-root");
    h.bit("lane switch main");
    h.write("README.md", "# on main again\n");
    h.bit("snap --ignore-issues *");
    h.bit("export");
    let root_main = head(&h, "ws-root");
    clean_with_global_remote(&h);
    let (ok, out) = run_in(
        &h,
        &h.ws,
        &[
            "clone",
            &format!("{REMOTE}/ws-root"),
            ".",
            "--lane",
            &format!("{REMOTE}/dev"),
            "-x",
        ],
    );
    assert!(ok, "clone failed:\n{out}");
    LaneClone {
        h,
        comp1_main,
        comp2_main,
        comp1_lane,
        root_lane,
        root_main,
    }
}

/// cloning a workspace as it is on a lane › should come out on the lane; should write the components the lane has at
/// their heads on the lane, the root included; should write a component the lane does not have at its head on main;
/// should come out clean
#[test]
fn clone_on_a_lane() {
    let c = cloned_on_lane();
    let bm = c.h.bitmap();
    assert_eq!(
        bm["_bit_lane"]["id"],
        json!({ "name": "dev", "scope": REMOTE })
    );
    assert_ne!(c.comp1_lane, c.comp1_main);
    assert_eq!(bm["comp1"]["version"], c.comp1_lane.as_str());
    assert_eq!(bm["ws-root"]["version"], c.root_lane.as_str());
    assert_eq!(bm["comp2"]["version"], c.comp2_main.as_str());
    let status = c.h.status();
    for key in [
        "newComponents",
        "modifiedComponents",
        "stagedComponents",
        "outdatedComponents",
    ] {
        assert_eq!(len(&status[key]), 0, "{key}: {status}");
    }
    // (uncompiled: MissingDists only)
    assert!(issues_but_dists(&status).is_empty(), "{status}");
}

/// cloning a workspace as it is on a lane › with a version on the root id, which pins the root files only › should
/// write the root files of the version asked for; should still take the members at their heads on the lane; should
/// still come out on the lane
#[test]
fn clone_on_a_lane_with_a_pinned_root_version() {
    let c = cloned_on_lane();
    let dir = c.h.root.join("pinned-clone");
    fs::create_dir_all(&dir).unwrap();
    let id = format!("{REMOTE}/ws-root@{}", c.root_main);
    let (ok, out) = run_in(
        &c.h,
        &c.h.root,
        &[
            "clone",
            &id,
            dir.to_str().unwrap(),
            "--lane",
            &format!("{REMOTE}/dev"),
            "-x",
        ],
    );
    assert!(ok, "clone failed:\n{out}");
    assert_ne!(c.root_main, c.root_lane);
    let bm = bitmap_at(&dir);
    assert_eq!(bm["ws-root"]["version"], c.root_main.as_str());
    assert_eq!(
        fs::read_to_string(dir.join("README.md")).unwrap(),
        "# on main again\n"
    );
    assert_eq!(bm["comp1"]["version"], c.comp1_lane.as_str());
    assert_eq!(bm["comp2"]["version"], c.comp2_main.as_str());
    assert_eq!(
        bm["_bit_lane"]["id"],
        json!({ "name": "dev", "scope": REMOTE })
    );
}

/// `componentsWithIssues` without MissingDists (not a blocker): a case's components are never compiled, which legacy's
/// e2e workspaces are
fn issues_but_dists(status: &Value) -> Vec<Value> {
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| {
            c["issues"]
                .as_array()
                .is_some_and(|i| i.iter().any(|i| i["type"] != "MissingDists"))
        })
        .cloned()
        .collect()
}
