//! `bit checkout` (e2e/harmony/checkout-harmony.e2e.ts): checking out a version, head, latest and reset; errors
//! (missing component, new component, missing version, already at the version, NewerVersionFound on tag); merge
//! strategies (manual, ours, theirs, --force-ours, --force-theirs) with modified and added files; head when the local
//! head is behind; syncing new components exported elsewhere; latest vs head; versions not in the local scope; the
//! workspace.jsonc policy merge on checkout head; short hashes; main components while on a lane;
//! `--include-new-from-scope`; a component exported to a lane only (no head on main) while syncing new ones; the
//! local config (the env) three-way merged with the checked-out version, its conflicts resolved by a strategy.
//!
//! Already covered elsewhere: lanes.rs (`checkout_versions_and_reset`, `checkout_merges_local_changes`) runs a basic
//! reset / version / latest / head~N flow; every `it` of this suite is ported here regardless, one test each.
//!
//! Translation notes:
//! - Each legacy `before` chain is a local setup function; every test runs its own setup (legacy's
//!   `cloneWorkspace` / `getClonedWorkspace` become re-running the setup, or `snapshot` / `restore` of the workspace
//!   directory where the setup itself restores a clone mid-way).
//! - `populateComponents(n)` (rewired): `comp<i>/index.js` requiring `@<scope>/comp<i+1>` by package name (what
//!   `link --rewire` produces), `app.js` requiring `./comp1`, then `link` and `compile`.
//! - "successfully switched" / FileStatus words (console): the exit code plus the files and `.bitmap` read back.
//!   Where legacy asserts the output names a file (`foo2.js` added/removed) the file's presence is asserted.
//! - "modified components" in `bit status`: `modifiedComponents` in `status --json`.
//! - `listLocalScopeParsed('--outdated')`: `list --outdated --json` (`currentVersion`, `localVersion`).
//! - `getHead(id)`: `head` of `cat-component <id>` (the local scope).
//! - "is new, no version to checkout" / "doesn't have version" / "is already at version": legacy reports these as
//!   failed components (`returnFailure` in checkout.main.runtime.ts), exit code 0; asserted as a successful run with
//!   the files and `.bitmap` version unchanged.
//! - legacy's e2e inits with `bit init --no-package-json`; bitx's init writes a root `package.json` (`"type":
//!   "module"`, which would also make `node app.js` treat the CommonJS fixtures as ESM), so it is removed after init.
//! - `ejectConf` (`bit eject-conf`) is not a bitx command: that case is ignored.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";
const BAR_FOO_V1: &str = "module.exports = function foo() { return 'got foo'; };";
const BAR_FOO_V2: &str = "module.exports = function foo() { return 'got foo v2'; };";
const BAR_FOO_V3: &str = "module.exports = function foo() { return 'got foo v3'; };";

// ---------------------------------------------------------------- helpers

/// `reInitWorkspace()`: legacy's e2e runs `bit init --no-package-json`; bitx's init writes a root package.json
/// (`"type": "module"`) and has no such flag, so it is removed.
fn new_ws() -> Helper {
    let h = Helper::new();
    let _ = fs::remove_file(h.path("package.json"));
    h
}

/// `setWorkspaceWithRemoteScope()` (see `new_ws`).
fn remote_ws() -> Helper {
    let h = Helper::with_remote(R);
    let _ = fs::remove_file(h.path("package.json"));
    h
}

/// `populateComponents(n, rewire, suffix)` with `scope` as the package scope: returns the expected `node app.js`.
fn populate(h: &Helper, scope: &str, n: usize, suffix: &str) -> String {
    for i in 1..=n {
        let body = if i == n {
            format!("module.exports = () => 'comp{i}{suffix}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('@{scope}/comp{next}');\n\nmodule.exports = () => `comp{i}{suffix} and ${{comp{next}()}}`;")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
    for i in 1..=n {
        if !h.bitmap().as_object().unwrap().contains_key(&format!("comp{i}")) {
            h.bit(&format!("add comp{i}"));
        }
    }
    h.write("app.js", "const comp1 = require('./comp1');\nconsole.log(comp1())");
    h.bit("link");
    h.bit("compile");
    (1..=n).map(|i| format!("comp{i}{suffix}")).collect::<Vec<_>>().join(" and ")
}

/// `populateComponents(n, false, suffix)`: relative requires, no rewire.
fn populate_no_rewire(h: &Helper, n: usize, suffix: &str) {
    for i in 1..=n {
        let body = if i == n {
            format!("module.exports = () => 'comp{i}{suffix}';")
        } else {
            let next = i + 1;
            format!("const comp{next} = require('../comp{next}');\n\nmodule.exports = () => `comp{i}{suffix} and ${{comp{next}()}}`;")
        };
        h.write(&format!("comp{i}/index.js"), &body);
    }
    for i in 1..=n {
        if !h.bitmap().as_object().unwrap().contains_key(&format!("comp{i}")) {
            h.bit(&format!("add comp{i}"));
        }
    }
    h.write("app.js", "const comp1 = require('./comp1');\nconsole.log(comp1())");
    h.bit("compile");
}

fn node_app(h: &Helper) -> String {
    let out = Command::new("node").arg("app.js").current_dir(&h.ws).output().unwrap();
    assert!(out.status.success(), "node app.js: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn version(h: &Helper, name: &str) -> String {
    h.bitmap()[name]["version"].as_str().unwrap_or_default().to_string()
}

fn status_len(h: &Helper, key: &str) -> usize {
    h.status()[key].as_array().map(|a| a.len()).unwrap_or(0)
}

fn head(h: &Helper, id: &str) -> String {
    let out = h.bit(&format!("cat-component {id}"));
    let v: Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
    v["head"].as_str().unwrap_or_else(|| panic!("no head for {id}: {v}")).to_string()
}

/// `cloneWorkspace()`: a copy of the workspace directory (symlinks kept).
fn snapshot(h: &Helper, name: &str) -> PathBuf {
    let dst = h.root.join(format!("snapshot-{name}"));
    let _ = fs::remove_dir_all(&dst);
    let ok = Command::new(posix_tool("cp")).arg("-a").arg(&h.ws).arg(&dst).status().unwrap().success();
    assert!(ok, "cp -a workspace");
    dst
}

/// `getClonedWorkspace(clone)`: the workspace directory replaced by the copy.
fn restore(h: &Helper, snap: &PathBuf) {
    fs::remove_dir_all(&h.ws).unwrap();
    let ok = Command::new(posix_tool("cp")).arg("-a").arg(snap).arg(&h.ws).status().unwrap().success();
    assert!(ok, "cp -a snapshot");
}

fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars, mut in_str) = (String::new(), s.chars().peekable(), false);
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
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && chars.peek() == Some(&'/') {
            for n in chars.by_ref() {
                if n == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut prev = ' ';
            for n in chars.by_ref() {
                if prev == '*' && n == '/' {
                    break;
                }
                prev = n;
            }
        } else {
            out.push(c);
        }
    }
    let re: Vec<char> = out.chars().collect();
    let mut cleaned = String::new();
    for (i, c) in re.iter().enumerate() {
        if *c == ',' && matches!(re[i + 1..].iter().find(|c| !c.is_whitespace()), Some('}') | Some(']')) {
            continue;
        }
        cleaned.push(*c);
    }
    cleaned
}

fn read_ws_jsonc(h: &Helper) -> Value {
    let text = h.read("workspace.jsonc");
    serde_json::from_str(&text).unwrap_or_else(|_| serde_json::from_str(&strip_jsonc(&text)).expect("workspace.jsonc"))
}

/// `workspaceJsonc.addPolicyToDependencyResolver({ dependencies: { name: ver } })`.
fn add_policy_dep(h: &Helper, name: &str, ver: &str) {
    let mut v = read_ws_jsonc(h);
    let dr = &mut v["teambit.dependencies/dependency-resolver"];
    if !dr.is_object() {
        *dr = json!({});
    }
    if !dr["policy"].is_object() {
        dr["policy"] = json!({});
    }
    if !dr["policy"]["dependencies"].is_object() {
        dr["policy"]["dependencies"] = json!({});
    }
    dr["policy"]["dependencies"][name] = Value::String(ver.to_string());
    h.write("workspace.jsonc", &serde_json::to_string_pretty(&v).unwrap());
}

fn policy_dep(h: &Helper, name: &str) -> Value {
    read_ws_jsonc(h)["teambit.dependencies/dependency-resolver"]["policy"]["dependencies"][name].clone()
}

/// `npm.addFakeNpmPackage(name, version)`.
fn fake_npm_package(h: &Helper, name: &str, version: &str) {
    h.write(&format!("node_modules/{name}/package.json"), &format!(r#"{{"name": "{name}", "version": "{version}"}}"#));
    h.write(&format!("node_modules/{name}/index.js"), "module.exports = {};");
}

// ---------------------------------------------------------------- for non existing component

/// for non existing component › show an error saying the component was not found
#[test]
fn non_existing_component_errors() {
    let h = new_ws();
    let out = h.fails("checkout 1.0.0 utils/non-exist");
    assert!(out.contains("utils/non-exist"), "{out}");
}

// ---------------------------------------------------------------- after the component was created

fn created() -> Helper {
    let h = new_ws();
    h.write("bar/foo.js", BAR_FOO_V1);
    h.bit("add bar -i bar/foo");
    h
}

/// after the component was created › before tagging it should show an error saying the component was not tagged yet
#[test]
fn new_component_has_no_version_to_checkout() {
    let h = created();
    h.bit("checkout 1.0.0 bar/foo");
    assert_eq!(version(&h, "bar/foo"), "");
    assert_eq!(h.read("bar/foo.js"), BAR_FOO_V1);
}

fn tagged_005() -> Helper {
    let h = created();
    h.bit("tag --ver 0.0.5");
    h
}

/// after the component was tagged › using a non-exist version › should show an error saying the version does not exist
#[test]
fn non_existing_version_errors() {
    let h = tagged_005();
    h.bit("checkout 1.0.0 bar/foo");
    assert_eq!(h.read("bar/foo.js"), BAR_FOO_V1);
    assert_eq!(version(&h, "bar/foo"), "0.0.5");
}

/// after the component was tagged › and component was modified › should show an error saying the component already
/// uses that version
#[test]
fn modified_checkout_to_the_current_version_errors() {
    let h = tagged_005();
    h.write("bar/foo.js", BAR_FOO_V2);
    h.bit("checkout 0.0.5 bar/foo");
    assert_eq!(h.read("bar/foo.js"), BAR_FOO_V2);
    assert_eq!(version(&h, "bar/foo"), "0.0.5");
}

/// `tag --ver 0.0.5`, modify, `tag --ver 0.0.10`, then `checkout 0.0.5 bar/foo`.
fn checked_out_005() -> (Helper, Run) {
    let h = tagged_005();
    h.write("bar/foo.js", BAR_FOO_V2);
    h.bit("tag --ver 0.0.10");
    let r = h.run("checkout 0.0.5 bar/foo");
    (h, r)
}

/// … and tagged again › should display a successful message
#[test]
fn checkout_older_version_succeeds() {
    let (h, r) = checked_out_005();
    assert!(r.ok, "{}", r.out);
    assert_eq!(version(&h, "bar/foo"), "0.0.5");
}

/// … and tagged again › should revert to v1
#[test]
fn checkout_older_version_reverts_the_files() {
    let (h, _) = checked_out_005();
    assert_eq!(h.read("bar/foo.js"), BAR_FOO_V1);
}

/// … and tagged again › should update bitmap with the used version
#[test]
fn checkout_older_version_updates_bitmap() {
    let (h, _) = checked_out_005();
    assert!(h.bitmap().get("bar/foo").is_some());
    assert_eq!(version(&h, "bar/foo"), "0.0.5");
}

/// … and tagged again › should not show the component as modified
#[test]
fn checkout_older_version_not_modified() {
    let (h, _) = checked_out_005();
    assert_eq!(status_len(&h, "modifiedComponents"), 0, "{}", h.status());
}

/// … and tagged again › bit list should show the currently used version and latest local version
#[test]
fn checkout_older_version_list_outdated() {
    let (h, _) = checked_out_005();
    let list = h.json("list --outdated");
    let c = &list[0];
    assert_eq!(c["currentVersion"], "0.0.5", "{list}");
    assert_eq!(c["localVersion"], "0.0.10", "{list}");
}

/// … trying to tag when using an old version › should throw an error NewerVersionFound
#[test]
fn tag_on_an_old_version_errors() {
    let (h, _) = checked_out_005();
    h.write("bar/foo.js", "console.log(\"modified components\");");
    h.fails("tag bar/foo");
    assert_eq!(version(&h, "bar/foo"), "0.0.5");
    let cat = h.json("cat-component bar/foo");
    assert!(cat["versions"].get("0.0.11").is_none(), "{cat}");
}

/// … trying to tag when using an old version › should allow tagging when --ignore-newest-version flag is used
#[test]
fn tag_on_an_old_version_with_ignore_newest_version() {
    let (h, _) = checked_out_005();
    h.write("bar/foo.js", "console.log(\"modified components\");");
    h.bit("tag bar/foo --ignore-newest-version");
    assert_ne!(version(&h, "bar/foo"), "0.0.5");
    assert_eq!(status_len(&h, "modifiedComponents"), 0);
}

// ---------------------------------------------------------------- components with dependencies with multiple versions

fn multi_versions() -> (Helper, String) {
    let h = remote_ws();
    populate(&h, R, 3, "");
    h.bit("tag");
    let out_v2 = populate(&h, R, 3, "v2");
    h.bit("tag");
    (h, out_v2)
}

/// components with dependencies with multiple versions › as an intermediate step, make sure all components have v2
#[test]
fn multi_versions_all_v2() {
    let (h, out_v2) = multi_versions();
    assert_eq!(node_app(&h), out_v2);
}

fn multi_versions_checked_out() -> (Helper, Run) {
    let (h, _) = multi_versions();
    let r = h.run("checkout 0.0.1 comp1");
    (h, r)
}

/// … switching to a previous version of the main component › should display a successful message
#[test]
fn multi_versions_checkout_succeeds() {
    let (h, r) = multi_versions_checked_out();
    assert!(r.ok, "{}", r.out);
    assert_eq!(version(&h, "comp1"), "0.0.1");
}

/// … should write the files of that version for the main component only and not its dependencies
#[test]
fn multi_versions_checkout_writes_main_only() {
    let (h, _) = multi_versions_checked_out();
    assert_eq!(node_app(&h), "comp1 and comp2v2 and comp3v2");
}

/// … should update bitmap of the main component with the used version
#[test]
fn multi_versions_checkout_bitmap_main() {
    let (h, _) = multi_versions_checked_out();
    assert_eq!(version(&h, "comp1"), "0.0.1");
}

/// … should not change the dependencies in bitmap file
#[test]
fn multi_versions_checkout_bitmap_deps_unchanged() {
    let (h, _) = multi_versions_checked_out();
    assert_eq!(version(&h, "comp2"), "0.0.2");
    assert_eq!(version(&h, "comp3"), "0.0.2");
}

/// … should show the main component as modified because its dependencies are now having different version
#[test]
fn multi_versions_checkout_main_modified() {
    let (h, _) = multi_versions_checked_out();
    let s = h.status();
    let modified: Vec<String> = s["modifiedComponents"].as_array().into_iter().flatten().map(|c| c.as_str().map(str::to_string).unwrap_or_else(|| c["id"].as_str().unwrap_or_default().to_string())).collect();
    assert!(modified.iter().any(|m| m.contains("comp1")), "{s}");
}

/// … should not write package.json and package-lock.json files
#[test]
fn multi_versions_checkout_no_package_json() {
    let (h, _) = multi_versions_checked_out();
    assert!(!h.path("package.json").exists());
    assert!(!h.path("package-lock.json").exists());
}

/// … missing the latest Version object from the filesystem › should not throw an error
#[test]
fn checkout_head_with_missing_latest_version_object() {
    let (h, _) = multi_versions();
    h.bit("export");
    h.bit("checkout 0.0.1 --all");
    let head = head(&h, "comp1");
    let obj = h.path(&format!(".bit/objects/{}/{}", &head[..2], &head[2..]));
    assert!(obj.is_file(), "the head object {}", obj.display());
    fs::remove_file(&obj).unwrap();
    h.bit("checkout head --all");
    assert_eq!(version(&h, "comp1"), "0.0.2");
}

// ---------------------------------------------------------------- files added / changed / deleted

/// when the current version has new files › should delete the new files
#[test]
fn checkout_older_version_deletes_new_files() {
    let h = new_ws();
    h.bar_foo();
    h.bit("tag");
    h.write("bar/foo2.js", "");
    h.bit("tag");
    h.bit("checkout 0.0.1 bar/foo");
    assert!(!h.path("bar/foo2.js").exists());
}

/// when the component is modified and a file was changed in the checked out version › should update the file
/// according to the checked out version
#[test]
fn modified_component_gets_the_changed_file_of_the_version() {
    let h = new_ws();
    h.write("bar/index.js", "console.log('v1');");
    h.write("bar/foo.txt", "v1");
    h.bit("add bar");
    h.bit("tag");
    h.write("bar/foo.txt", "v2");
    h.bit("tag");
    h.write("bar/index.js", "console.log('v2');");
    h.bit("checkout 0.0.1 bar");
    assert_eq!(h.read("bar/foo.txt"), "v1");
}

/// comp1 with foo.ts tagged 0.0.1 and exported; 0.0.2 exported from a clone; the first clone imports and deletes
/// foo.ts locally.
fn file_deleted_locally() -> Helper {
    let h = remote_ws();
    populate(&h, R, 1, "");
    h.write("comp1/foo.ts", "");
    h.bit("tag");
    h.bit("export");
    let after_first = snapshot(&h, "after-first");
    h.bit("tag --unmodified");
    h.bit("export");
    restore(&h, &after_first);
    h.bit("import");
    h.remove("comp1/foo.ts");
    h
}

/// when a file was deleted locally but not in the base and the new version › bit checkout head › should leave the file
/// deleted
#[test]
fn checkout_head_leaves_a_locally_deleted_file_deleted() {
    let h = file_deleted_locally();
    h.bit("checkout head comp1 --skip-dependency-installation");
    assert_eq!(version(&h, "comp1"), "0.0.2");
    assert!(!h.path("comp1/foo.ts").exists());
}

/// … bit checkout reset › should re-create the file
#[test]
fn checkout_reset_recreates_a_locally_deleted_file() {
    let h = file_deleted_locally();
    h.bit("checkout reset comp1 --skip-dependency-installation");
    assert!(h.path("comp1/foo.ts").is_file());
}

/// when a file was added in the new version (and not exists locally) › should write the new files
#[test]
fn checkout_head_writes_files_added_in_the_new_version() {
    let h = remote_ws();
    populate(&h, R, 1, "");
    h.bit("tag");
    h.bit("export");
    let after_first = snapshot(&h, "after-first");
    h.write("comp1/foo.ts", "");
    h.bit("compile");
    h.bit("tag");
    h.bit("export");
    restore(&h, &after_first);
    h.bit("import");
    h.bit("checkout head --all");
    assert!(h.path("comp1/foo.ts").is_file());
}

// ---------------------------------------------------------------- modified component with conflicts

/// bar/foo tagged with V1, V2, then modified to V3 (each with a trailing newline).
fn conflicted() -> Helper {
    let h = new_ws();
    h.write("bar/foo.js", &format!("{BAR_FOO_V1}\n"));
    h.bit("add bar -i bar/foo");
    h.bit("tag bar/foo");
    h.write("bar/foo.js", &format!("{BAR_FOO_V2}\n"));
    h.bit("tag bar/foo");
    h.write("bar/foo.js", &format!("{BAR_FOO_V3}\n"));
    h
}

fn conflicted_manual() -> (Helper, Run) {
    let h = conflicted();
    let r = h.run("checkout 0.0.1 bar/foo --manual");
    (h, r)
}

/// modified component with conflicts › using manual strategy › should indicate that the file has conflicts
#[test]
fn manual_strategy_succeeds_with_conflicts() {
    let (h, r) = conflicted_manual();
    assert!(r.ok, "{}", r.out);
    assert!(h.read("bar/foo.js").contains("<<<<<<<"));
}

/// … using manual strategy › should rewrite the file with the conflicts segments labeled according to the versions
#[test]
fn manual_strategy_conflict_labels() {
    let (h, _) = conflicted_manual();
    let s = h.read("bar/foo.js");
    assert!(s.contains("<<<<<<< 0.0.2 modified"), "{s}");
    assert!(s.contains("======="), "{s}");
    assert!(s.contains(">>>>>>> 0.0.1"), "{s}");
}

/// … using manual strategy › should not strip the last line
#[test]
fn manual_strategy_keeps_the_last_newline() {
    let (h, _) = conflicted_manual();
    assert!(h.read("bar/foo.js").ends_with('\n'));
}

/// … using manual strategy › should update bitmap with the specified version
#[test]
fn manual_strategy_updates_bitmap() {
    let (h, _) = conflicted_manual();
    assert_eq!(version(&h, "bar/foo"), "0.0.1");
}

/// … using manual strategy › should show the component as modified
#[test]
fn manual_strategy_component_modified() {
    let (h, _) = conflicted_manual();
    assert_eq!(status_len(&h, "modifiedComponents"), 1, "{}", h.status());
}

/// … using manual strategy › should not try to compile the files
#[test]
fn manual_strategy_does_not_compile() {
    let (_, r) = conflicted_manual();
    assert!(!r.out.contains("compilation failed"), "{}", r.out);
    assert!(!r.out.contains("Merge conflict marker encountered"), "{}", r.out);
}

/// … using manual strategy › should not run the package installation
#[test]
fn manual_strategy_does_not_install() {
    let (_, r) = conflicted_manual();
    assert!(!r.out.contains("installing dependencies"), "{}", r.out);
    assert!(!r.out.contains("pnpm"), "{}", r.out);
    assert!(!r.out.contains("yarn"), "{}", r.out);
}

fn conflicted_theirs() -> (Helper, Run) {
    let h = conflicted();
    let r = h.run("checkout 0.0.1 bar/foo --auto-merge-resolve theirs");
    (h, r)
}

/// … using theirs strategy › should indicate that the file has updated
#[test]
fn theirs_strategy_succeeds() {
    let (h, r) = conflicted_theirs();
    assert!(r.ok, "{}", r.out);
    assert_eq!(h.read("bar/foo.js"), format!("{BAR_FOO_V1}\n"));
}

/// … using theirs strategy › should rewrite the file according to the used version
#[test]
fn theirs_strategy_rewrites_the_file() {
    let (h, _) = conflicted_theirs();
    assert_eq!(h.read("bar/foo.js"), format!("{BAR_FOO_V1}\n"));
}

/// … using theirs strategy › should update bitmap with the used version
#[test]
fn theirs_strategy_updates_bitmap() {
    let (h, _) = conflicted_theirs();
    assert_eq!(version(&h, "bar/foo"), "0.0.1");
}

/// … using theirs strategy › should not show the component as modified
#[test]
fn theirs_strategy_not_modified() {
    let (h, _) = conflicted_theirs();
    assert_eq!(status_len(&h, "modifiedComponents"), 0, "{}", h.status());
}

fn conflicted_ours() -> (Helper, Run) {
    let h = conflicted();
    let r = h.run("checkout 0.0.1 bar/foo --auto-merge-resolve ours");
    (h, r)
}

/// … using ours strategy › should indicate that the version was switched
#[test]
fn ours_strategy_succeeds() {
    let (h, r) = conflicted_ours();
    assert!(r.ok, "{}", r.out);
    assert_eq!(version(&h, "bar/foo"), "0.0.1");
}

/// … using ours strategy › should indicate that the file was not changed
#[test]
fn ours_strategy_file_not_changed() {
    let (h, _) = conflicted_ours();
    assert_eq!(h.read("bar/foo.js"), format!("{BAR_FOO_V3}\n"));
}

/// … using ours strategy › should leave the file intact
#[test]
fn ours_strategy_leaves_the_file_intact() {
    let (h, _) = conflicted_ours();
    assert_eq!(h.read("bar/foo.js"), format!("{BAR_FOO_V3}\n"));
}

/// … using ours strategy › should update bitmap with the used version
#[test]
fn ours_strategy_updates_bitmap() {
    let (h, _) = conflicted_ours();
    assert!(h.bitmap().get("bar/foo").is_some());
    assert_eq!(version(&h, "bar/foo"), "0.0.1");
}

/// … using ours strategy › should show the component as modified
#[test]
fn ours_strategy_component_modified() {
    let (h, _) = conflicted_ours();
    assert_eq!(status_len(&h, "modifiedComponents"), 1, "{}", h.status());
}

fn conflicted_with_added_file(strategy: &str) -> (Helper, Run) {
    let h = conflicted();
    h.write("bar/foo2.js", "");
    let r = h.run(&format!("checkout 0.0.1 bar/foo {strategy}"));
    assert!(r.ok, "{}", r.out);
    (h, r)
}

/// … when new files are added › using manual strategy › should indicate that a new file was added
#[test]
fn added_file_manual_strategy_reports_added() {
    let (h, _) = conflicted_with_added_file("--manual");
    assert!(h.path("bar/foo2.js").is_file());
    let files = h.bitmap()["bar/foo"].clone();
    assert_eq!(version(&h, "bar/foo"), "0.0.1", "{files}");
}

/// … when new files are added › using manual strategy › should not delete the file
#[test]
fn added_file_manual_strategy_keeps_the_file() {
    let (h, _) = conflicted_with_added_file("--manual");
    assert!(h.path("bar/foo2.js").is_file());
}

/// … when new files are added › using theirs strategy › should indicate that the new file was removed
#[test]
fn added_file_theirs_strategy_reports_removed() {
    let (h, _) = conflicted_with_added_file("--auto-merge-resolve theirs");
    assert!(!h.path("bar/foo2.js").exists());
}

/// … when new files are added › using theirs strategy › should delete the file
#[test]
fn added_file_theirs_strategy_deletes_the_file() {
    let (h, _) = conflicted_with_added_file("--auto-merge-resolve theirs");
    assert!(!h.path("bar/foo2.js").exists());
}

/// … when new files are added › using ours strategy › should indicate that the new file was not changed
#[test]
fn added_file_ours_strategy_not_changed() {
    let (h, _) = conflicted_with_added_file("--auto-merge-resolve ours");
    assert_eq!(h.read("bar/foo2.js"), "");
    assert_eq!(h.read("bar/foo.js"), format!("{BAR_FOO_V3}\n"));
}

/// … when new files are added › using ours strategy › should not delete the file
#[test]
fn added_file_ours_strategy_keeps_the_file() {
    let (h, _) = conflicted_with_added_file("--auto-merge-resolve ours");
    assert!(h.path("bar/foo2.js").is_file());
}

// ---------------------------------------------------------------- head, latest

/// checkout-head when the local head is not up to date › should checkout to the remote head and not to the local head
#[test]
fn checkout_head_goes_to_the_remote_head() {
    let h = remote_ws();
    populate_no_rewire(&h, 1, "");
    h.bit("tag");
    populate_no_rewire(&h, 1, "v2");
    h.bit("tag");
    h.bit("export");
    let local_head = snapshot(&h, "local-head");
    populate_no_rewire(&h, 1, "v3");
    h.bit("tag");
    h.bit("export");
    restore(&h, &local_head);
    h.bit("checkout 0.0.1 --all");
    h.bit("checkout head");
    assert_eq!(version(&h, "comp1"), "0.0.3");
}

/// sync new components › bit checkout head should sync the exported components
#[test]
fn checkout_head_syncs_components_exported_elsewhere() {
    let h = remote_ws();
    populate(&h, R, 2, "");
    let before_tag = snapshot(&h, "before-tag");
    h.bit("tag comp2");
    h.bit("export");
    restore(&h, &before_tag);
    assert_eq!(status_len(&h, "newComponents"), 2, "intermediate: both new");
    h.bit("checkout head");
    assert_eq!(status_len(&h, "newComponents"), 1, "{}", h.status());
    assert_eq!(h.bitmap()["comp2"]["scope"], R, "{}", h.bitmap());
}

/// sync new components when another new component was exported to a lane (no head on main) › bit checkout head
/// should still sync the component exported to main
#[test]
fn checkout_head_syncs_past_a_component_exported_to_a_lane_only() {
    let h = remote_ws();
    populate(&h, R, 2, "");
    h.write("comp1/index.js", "module.exports = () => \"comp1\";");
    let before_tag = snapshot(&h, "before-tag");
    h.bit("lane create dev");
    h.bit("snap comp1");
    h.bit("export");
    h.bit("switch main");
    h.bit("tag comp2");
    h.bit("export");
    restore(&h, &before_tag);
    assert_eq!(status_len(&h, "newComponents"), 2, "intermediate: both new");
    h.bit("checkout head");
    assert_eq!(status_len(&h, "newComponents"), 1, "{}", h.status());
    let bitmap = h.bitmap();
    assert_eq!(bitmap["comp2"]["scope"], R, "{bitmap}");
    assert_eq!(bitmap["comp2"]["version"], "0.0.1", "{bitmap}");
}

/// tag 0.0.1, tag --unmodified 0.0.2, snap --unmodified, then `checkout 0.0.1 comp1`.
fn latest_vs_head() -> Helper {
    let h = new_ws();
    populate_no_rewire(&h, 1, "");
    h.bit("tag");
    h.bit("tag --unmodified");
    h.bit("snap --unmodified");
    h.bit("checkout 0.0.1 comp1");
    h
}

/// checkout latest vs head › bit status should show both, head and latest
#[test]
fn status_outdated_shows_head_and_latest() {
    let h = latest_vs_head();
    let s = h.status();
    let comp = &s["outdatedComponents"][0];
    assert_eq!(comp["latestVersion"], "0.0.2", "{s}");
    assert_eq!(comp["headVersion"], head(&h, "comp1"), "{s}");
}

/// checkout latest vs head › bit checkout latest should checkout to the semver latest and not to the head snap
#[test]
fn checkout_latest_goes_to_the_semver_latest() {
    let h = latest_vs_head();
    h.bit("checkout latest");
    assert_eq!(version(&h, "comp1"), "0.0.2");
}

/// checkout latest vs head › bit checkout head should checkout to the head snap and not to the semver latest
#[test]
fn checkout_head_goes_to_the_head_snap() {
    let h = latest_vs_head();
    h.bit("checkout latest");
    h.bit("checkout head");
    assert_eq!(version(&h, "comp1"), head(&h, "comp1"));
}

/// checkout latest when there is no tag › should checkout to the head
#[test]
fn checkout_latest_without_tags_goes_to_the_head() {
    let h = remote_ws();
    populate_no_rewire(&h, 1, "");
    h.bit("snap");
    let first = head(&h, "comp1");
    h.bit("export");
    let after_first = snapshot(&h, "after-first");
    h.bit("snap --unmodified");
    let second = head(&h, "comp1");
    h.bit("export");
    restore(&h, &after_first);
    h.bit("checkout latest -x");
    let now = head(&h, "comp1");
    assert_eq!(now, second);
    assert_ne!(now, first);
}

/// comp1 0.0.1 and 0.0.2 exported; a fresh workspace imports comp1 (only its head).
fn version_not_local() -> (Helper, Helper) {
    let h = remote_ws();
    populate_no_rewire(&h, 1, "");
    h.bit("tag");
    populate_no_rewire(&h, 1, "v2");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", "my-scope");
    b.bit(&format!("import {R}/comp1 -x"));
    (h, b)
}

/// checkout to a version that does not exist locally › intermediate step - make sure the import does not bring older
/// versions
#[test]
fn import_does_not_bring_older_versions() {
    let (_h, b) = version_not_local();
    b.fails(&format!("cat-component {R}/comp1@0.0.1"));
}

/// checkout to a version that does not exist locally › should be able to checkout to a non-exist older version
#[test]
fn checkout_to_a_version_not_in_the_local_scope() {
    let (_h, b) = version_not_local();
    b.bit(&format!("checkout 0.0.1 {R}/comp1"));
    assert_eq!(version(&b, "comp1"), "0.0.1");
}

/// A workspace at comp1@0.0.2 whose local scope has 0.0.1's Version object but not its files (the state `log`
/// leaves against bit.cloud: it fetches the history's Versions only).
fn older_version_without_files() -> (Helper, Helper) {
    let (h, b) = version_not_local();
    b.bit(&format!("checkout 0.0.1 {R}/comp1"));
    b.bit(&format!("checkout head {R}/comp1"));
    let json = |line: &str| -> Value {
        let out = b.bit(line);
        serde_json::from_str(&out[out.find('{').unwrap_or(0)..]).unwrap_or_else(|e| panic!("bit {line}: {e}\n{out}"))
    };
    let comp = json(&format!("cat-component {R}/comp1"));
    let old = json(&format!("cat-object {}", comp["versions"]["0.0.1"].as_str().unwrap()));
    let new = json(&format!("cat-object {}", comp["versions"]["0.0.2"].as_str().unwrap()));
    let hashes = |v: &Value| -> Vec<String> { v["files"].as_array().unwrap().iter().map(|f| f["file"].as_str().unwrap().to_string()).collect() };
    let objects = [".bit/objects", ".git/bit/objects"].iter().map(|d| b.path(d)).find(|d| d.is_dir()).expect("the local scope's objects");
    let mut removed = 0;
    for f in hashes(&old).into_iter().filter(|f| !hashes(&new).contains(f)) {
        fs::remove_file(objects.join(&f[..2]).join(&f[2..])).unwrap();
        removed += 1;
    }
    assert!(removed > 0, "0.0.1 has files of its own");
    (h, b)
}

fn comp1_file(b: &Helper) -> String {
    b.read(&format!("{}/index.js", b.bitmap()["comp1"]["rootDir"].as_str().unwrap()))
}

/// (bitx) checkout to a version whose Version object is local but whose files aren't fetches them, as it does a
/// missing Version
#[test]
fn checkout_to_a_version_whose_files_are_not_local() {
    let (_h, b) = older_version_without_files();
    b.bit(&format!("checkout 0.0.1 {R}/comp1"));
    assert_eq!(version(&b, "comp1"), "0.0.1");
    assert!(!comp1_file(&b).contains("v2"), "{}", comp1_file(&b));
}

/// (bitx) the same for revert
#[test]
fn revert_to_a_version_whose_files_are_not_local() {
    let (_h, b) = older_version_without_files();
    b.bit(&format!("revert {R}/comp1 0.0.1"));
    assert_eq!(version(&b, "comp1"), "0.0.2");
    assert!(!comp1_file(&b).contains("v2"), "{}", comp1_file(&b));
}

/// (bitx) and for diff between two versions
#[test]
fn diff_against_a_version_whose_files_are_not_local() {
    let (_h, b) = older_version_without_files();
    let out = b.bit(&format!("diff {R}/comp1 0.0.1 0.0.2"));
    assert!(out.contains("v2"), "{out}");
}

// ---------------------------------------------------------------- modified component without conflicts

fn modified_without_conflicts() -> Helper {
    let h = remote_ws();
    populate(&h, R, 1, "");
    h.write("comp1/index.js", "// first line\n\n");
    h.bit("tag");
    h.write("comp1/index.js", "// first line modified\n\n");
    h.bit("tag");
    h.bit("export");
    h.bit("checkout 0.0.1 comp1 -x");
    let s = h.read("comp1/index.js");
    h.write("comp1/index.js", &format!("{s}// second line\n"));
    h
}

/// modified component without conflicts › without any flag should merge successfully
#[test]
fn checkout_head_merges_without_conflicts() {
    let h = modified_without_conflicts();
    h.bit("checkout head comp1 -x");
    let f = h.read("comp1/index.js");
    assert!(f.contains("// first line modified\n\n// second line"), "{f}");
}

/// modified component without conflicts › with --force-ours flag, should keep the file as is
#[test]
fn checkout_head_force_ours_keeps_the_file() {
    let h = modified_without_conflicts();
    h.bit("checkout head comp1 -x --force-ours");
    let f = h.read("comp1/index.js");
    assert!(f.contains("// first line\n\n// second line"), "{f}");
}

/// modified component without conflicts › with --force-theirs flag, should write the files according to the head
#[test]
fn checkout_head_force_theirs_writes_the_head() {
    let h = modified_without_conflicts();
    h.bit("checkout head comp1 -x --force-theirs");
    let f = h.read("comp1/index.js");
    assert!(f.contains("// first line modified\n"), "{f}");
}

// ---------------------------------------------------------------- checkout head with deps different than workspace.jsonc

/// comp1 0.0.1 exported (the snapshot); then foo.js requiring lodash.get with the policy `^4.4.2`, tagged and exported.
/// `init_ws_with_ver`: back to the snapshot, the policy at `ver`, then `checkout head -x <flags>`.
fn policy_case(ver: &str, flags: &str) -> (Helper, Run) {
    let h = remote_ws();
    populate(&h, R, 1, "");
    h.bit("tag");
    h.bit("export");
    let before = snapshot(&h, "before-checkout");
    h.write("comp1/foo.js", "const get = require('lodash.get'); console.log(get);");
    add_policy_dep(&h, "lodash.get", "^4.4.2");
    fake_npm_package(&h, "lodash.get", "4.4.2");
    h.bit("tag");
    h.bit("export");
    restore(&h, &before);
    add_policy_dep(&h, "lodash.get", ver);
    fake_npm_package(&h, "lodash.get", &ver.replace(['^', '~'], ""));
    let r = h.run(&format!("checkout head -x {flags}"));
    (h, r)
}

/// … if the ws has a lower range, it should update workspace.jsonc with the new range
#[test]
fn policy_lower_range_is_updated() {
    let (h, r) = policy_case("^4.4.1", "");
    assert!(r.ok, "{}", r.out);
    assert_eq!(policy_dep(&h, "lodash.get"), "^4.4.2");
}

/// … if the ws has a higher range, it should not update
#[test]
fn policy_higher_range_is_kept() {
    let (h, r) = policy_case("^4.4.3", "");
    assert!(r.ok, "{}", r.out);
    assert_eq!(policy_dep(&h, "lodash.get"), "^4.4.3");
}

/// … if the ws has a lower exact version, it should write a conflict
#[test]
fn policy_lower_exact_version_writes_a_conflict() {
    let (h, r) = policy_case("4.4.1", "");
    assert!(r.ok, "{}", r.out);
    let raw = h.read("workspace.jsonc");
    assert!(raw.contains("<<<<<<< ours"), "{raw}");
    assert!(raw.contains("\"lodash.get\": \"4.4.1\""), "{raw}");
    assert!(raw.contains("\"lodash.get\": \"^4.4.2\""), "{raw}");
    assert!(raw.contains(">>>>>>> theirs"), "{raw}");
}

/// … if the ws has a lower exact version, and merge strategy is "theirs" it should update according to the head
#[test]
fn policy_lower_exact_version_theirs() {
    let (h, r) = policy_case("4.4.1", "--auto-merge-resolve theirs");
    assert!(r.ok, "{}", r.out);
    assert_eq!(policy_dep(&h, "lodash.get"), "^4.4.2");
}

/// … if the ws has a lower exact version, and merge strategy is "ours" it should keep the workspace.jsonc intact
#[test]
fn policy_lower_exact_version_ours() {
    let (h, r) = policy_case("4.4.1", "--auto-merge-resolve ours");
    assert!(r.ok, "{}", r.out);
    assert_eq!(policy_dep(&h, "lodash.get"), "4.4.1");
}

/// … if the ws has an exact version higher than the comp range, it should not throw
#[test]
fn policy_exact_version_higher_than_the_range() {
    let (h, r) = policy_case("5.0.0", "");
    assert!(r.ok, "{}", r.out);
    assert_eq!(policy_dep(&h, "lodash.get"), "5.0.0");
}

// ---------------------------------------------------------------- reset, short hash, lanes

/// checkout reset with changes in component.json › status should not show the component as modified
#[test]
fn checkout_reset_reverts_component_json_changes() {
    let h = remote_ws();
    populate(&h, R, 1, "");
    h.bit("tag");
    h.bit("export");
    h.bit("eject-conf comp1");
    let mut cj: Value = serde_json::from_str(&h.read("comp1/component.json")).unwrap();
    cj["extensions"]["teambit.pkg/pkg"] = json!({"name": "new-name"});
    h.write("comp1/component.json", &serde_json::to_string_pretty(&cj).unwrap());
    assert_eq!(status_len(&h, "modifiedComponents"), 1, "intermediate: modified");
    h.bit("checkout reset -a -x");
    assert_eq!(status_len(&h, "modifiedComponents"), 0);
}

fn short_hash() -> (Helper, String) {
    let h = remote_ws();
    populate(&h, R, 3, "");
    h.bit("snap");
    let snap1 = head(&h, "comp1");
    h.bit("snap --unmodified");
    h.bit("export");
    h.bit(&format!("checkout {} comp1 -x", &snap1[..8]));
    (h, snap1)
}

/// checkout with a short hash › bitmap should contain the full hash, not the short one
#[test]
fn short_hash_bitmap_has_the_full_hash() {
    let (h, snap1) = short_hash();
    assert_eq!(version(&h, "comp1"), snap1);
}

/// checkout with a short hash › bit status should not throw an error
#[test]
fn short_hash_status_works() {
    let (h, _) = short_hash();
    h.bit("status");
}

/// checkout main component when on a lane › should checkout the component successfully
#[test]
fn checkout_main_component_on_a_lane() {
    let h = remote_ws();
    populate(&h, R, 1, "");
    h.bit("tag");
    h.bit("tag --unmodified");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("checkout 0.0.1 comp1 -x");
    assert_eq!(version(&h, "comp1"), "0.0.1");
}

fn reset_on_lane_with_deleted_dir() -> Helper {
    let h = remote_ws();
    populate(&h, R, 1, "");
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.remove("comp1");
    h.bit("checkout reset --all");
    h
}

/// checkout reset of main component when on a lane and the component-dir is deleted › should re-write the component
#[test]
fn reset_on_a_lane_rewrites_a_deleted_component_dir() {
    let h = reset_on_lane_with_deleted_dir();
    assert!(h.path("comp1").is_dir());
}

/// checkout reset of main component when on a lane and the component-dir is deleted › status should not have invalid
/// components
#[test]
fn reset_on_a_lane_no_invalid_components() {
    let h = reset_on_lane_with_deleted_dir();
    assert_eq!(status_len(&h, "invalidComponents"), 0, "{}", h.status());
}

// ---------------------------------------------------------------- checkout head --include-new-from-scope

/// comp1..3 exported; a fresh workspace with the remote as its default scope imports only comp1.
fn include_new_from_scope() -> (Helper, Helper) {
    let h = remote_ws();
    populate(&h, R, 3, "");
    h.bit("tag");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    (h, b)
}

fn listed_count(h: &Helper) -> usize {
    h.json("list").as_array().map(|a| a.len()).unwrap_or(0)
}

/// … without the flag › should NOT import new components from the scope
#[test]
fn checkout_head_without_include_new_from_scope() {
    let (_h, b) = include_new_from_scope();
    b.bit("checkout head --skip-dependency-installation");
    assert_eq!(listed_count(&b), 1);
}

/// … with the flag › should import the new components from the defaultScope
#[test]
fn include_new_from_scope_imports_them() {
    let (_h, b) = include_new_from_scope();
    b.bit("checkout head --skip-dependency-installation --include-new-from-scope");
    assert_eq!(listed_count(&b), 3);
}

/// … with the flag › should show the new components in the output
#[test]
fn include_new_from_scope_lists_them() {
    let (_h, b) = include_new_from_scope();
    b.bit("checkout head --skip-dependency-installation --include-new-from-scope");
    let names: Vec<String> = b.json("list").as_array().into_iter().flatten().filter_map(|c| c["id"].as_str().map(str::to_string)).collect();
    assert!(names.iter().any(|n| n.ends_with("/comp2")), "{names:?}");
    assert!(names.iter().any(|n| n.ends_with("/comp3")), "{names:?}");
}

/// … with the flag › should include the new-from-scope count in the summary
#[test]
fn include_new_from_scope_summary() {
    let (_h, b) = include_new_from_scope();
    b.bit("checkout head --skip-dependency-installation --include-new-from-scope");
    assert!(b.bitmap().get("comp2").is_some() && b.bitmap().get("comp3").is_some(), "{}", b.bitmap());
}

/// … using the flag with a non-head target › should throw an error
#[test]
fn include_new_from_scope_with_a_non_head_target_errors() {
    let (_h, b) = include_new_from_scope();
    let out = b.fails("checkout reset --include-new-from-scope");
    assert!(out.contains("--include-new-from-scope is only relevant when running \"bit checkout head\""), "{out}");
}

// ---------------------------------------------------------------- config merge on checkout

/// `env.getComponentEnv(id)`: the `env` fragment of `show --json`.
fn env_of(h: &Helper, id: &str) -> String {
    let show = h.json(&format!("show {id}"));
    show.as_array()
        .into_iter()
        .flatten()
        .find(|f| f["title"] == "env")
        .and_then(|f| f["json"].as_str().map(String::from))
        .unwrap_or_else(|| panic!("no env fragment in show {id}: {show}"))
}

/// comp1 tagged 0.0.1 with the node env and 0.0.2 with the aspect env, checked out back to 0.0.1, then its env set
/// locally to `teambit.envs/env` (a change conflicting with the one in 0.0.2).
fn env_changed_locally_and_in_head() -> Helper {
    let h = new_ws();
    populate_no_rewire(&h, 1, "");
    h.bit("envs set comp1 teambit.harmony/node");
    h.bit("tag"); // 0.0.1 - node
    h.bit("envs set comp1 teambit.harmony/aspect");
    h.bit("tag"); // 0.0.2 - aspect
    h.bit("checkout 0.0.1 comp1 -x");
    h.bit("envs set comp1 teambit.envs/env");
    h
}

/// checkout head when the env was changed both locally and in head › should block the checkout when no merge
/// strategy is given
#[test]
fn env_conflict_blocks_checkout_head_without_a_strategy() {
    let h = env_changed_locally_and_in_head();
    let out = h.fails("checkout head comp1 -x");
    assert!(out.contains("automatic merge"), "{out}");
}

/// … using ours strategy › should keep the local env
#[test]
fn env_conflict_ours_keeps_the_local_env() {
    let h = env_changed_locally_and_in_head();
    h.bit("checkout head comp1 -x --auto-merge-resolve ours");
    assert_eq!(env_of(&h, "comp1"), "teambit.envs/env");
}

/// … using theirs strategy › should use the env of head
#[test]
fn env_conflict_theirs_uses_the_env_of_head() {
    let h = env_changed_locally_and_in_head();
    h.bit("checkout head comp1 -x --auto-merge-resolve theirs");
    assert_eq!(env_of(&h, "comp1"), "teambit.harmony/aspect");
}

/// … using manual strategy › should list the component with config conflicts
#[test]
fn env_conflict_manual_lists_the_config_conflict() {
    let h = env_changed_locally_and_in_head();
    let out = h.bit("checkout head comp1 -x --auto-merge-resolve manual");
    assert!(out.contains("components with config-merge conflicts"), "{out}");
}

/// … using manual strategy › should write the env conflict into the config-merge file
#[test]
fn env_conflict_manual_writes_the_merge_conflict_file() {
    let h = env_changed_locally_and_in_head();
    h.bit("checkout head comp1 -x --auto-merge-resolve manual");
    let conflict = h.read("merge-conflict");
    assert!(conflict.contains("teambit.envs/env"), "{conflict}");
    assert!(conflict.contains("teambit.harmony/aspect"), "{conflict}");
}

/// comp1 tagged twice - 0.0.1 `v1`, 0.0.2 `v2` (each a map of file → content) - and checked out back to 0.0.1.
fn at_first_of_two(v1: &[(&str, &str)], v2: &[(&str, &str)]) -> Helper {
    let h = Helper::with_remote(R);
    for (f, c) in v1 {
        h.write(&format!("comp1/{f}"), c);
    }
    h.bit("add comp1");
    h.bit("tag");
    for (f, c) in v2 {
        h.write(&format!("comp1/{f}"), c);
    }
    h.bit("tag");
    h.bit("checkout 0.0.1 comp1 -x");
    h
}

/// A CRLF working copy merges as legacy merges it: the workspace's file with LF line endings (eol.lf before git
/// merge-file), so a change on another line merges cleanly instead of conflicting on every line.
#[test]
fn a_crlf_working_copy_merges_cleanly_on_checkout_head() {
    let h = at_first_of_two(&[("index.js", "const a = 1;\nconst b = 2;\nconst c = 3;\n")], &[("index.js", "const a = 1;\nconst b = 2;\nconst c = 30;\n")]);
    fs::write(h.path("comp1/index.js"), "const a = 10;\r\nconst b = 2;\r\nconst c = 3;\r\n").unwrap();
    h.bit("checkout head comp1 -x");
    assert_eq!(fs::read_to_string(h.path("comp1/index.js")).unwrap(), "const a = 10;\nconst b = 2;\nconst c = 30;\n");
}

/// `ours` with a conflict keeps every file of the component as it is - the target's change to another file too -
/// and only the version moves (legacy applyVersion: "keep ours" writes nothing).
#[test]
fn ours_with_a_conflict_keeps_every_file_of_the_component() {
    let h = at_first_of_two(&[("index.js", "const a = 1;\n"), ("other.js", "const x = 1;\n")], &[("index.js", "const a = 2;\n"), ("other.js", "const x = 2;\n")]);
    h.write("comp1/index.js", "const a = 3;\n");
    h.bit("checkout head comp1 -x --auto-merge-resolve ours");
    assert_eq!(fs::read_to_string(h.path("comp1/index.js")).unwrap(), "const a = 3;\n");
    assert_eq!(fs::read_to_string(h.path("comp1/other.js")).unwrap(), "const x = 1;\n", "the target's change to a file without a conflict isn't written either");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
}

/// comp1 at 0.0.1 (index.js, a.js, b.js) with a.js edited locally; 0.0.2 deletes a.js and changes b.js. Not a
/// conflict (legacy's deletedConflictFiles): b.js is written and the edited a.js is kept, in every mode.
/// Keeping a.js is bitx's own choice, not parity with legacy's checkout: legacy's checkout deletes it
/// (removeFilesIfNeeded runs first), legacy's lane merge keeps it; bitx keeps it in both, never losing local work.
fn at_first_of_two_deleting_a() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "const i = 1;\n");
    h.write("comp1/a.js", "const a = 1;\n");
    h.write("comp1/b.js", "const b = 1;\n");
    h.bit("add comp1");
    h.bit("tag");
    h.remove("comp1/a.js");
    h.write("comp1/b.js", "const b = 2;\n");
    h.bit("tag");
    h.bit("checkout 0.0.1 comp1 -x");
    assert_eq!(fs::read_to_string(h.path("comp1/a.js")).unwrap(), "const a = 1;\n");
    h.write("comp1/a.js", "const a = 10;\n");
    h
}

fn assert_edited_kept_and_other_written(h: &Helper) {
    assert_eq!(fs::read_to_string(h.path("comp1/a.js")).unwrap(), "const a = 10;\n", "the locally edited file head deletes is kept (unlike legacy's checkout)");
    assert_eq!(fs::read_to_string(h.path("comp1/b.js")).unwrap(), "const b = 2;\n", "head's change to another file is written");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
}

#[test]
fn edited_here_deleted_in_head_proceeds_without_a_strategy() {
    let h = at_first_of_two_deleting_a();
    h.bit("checkout head comp1 -x");
    assert_edited_kept_and_other_written(&h);
}

#[test]
fn edited_here_deleted_in_head_with_ours() {
    let h = at_first_of_two_deleting_a();
    h.bit("checkout head comp1 -x --auto-merge-resolve ours");
    assert_edited_kept_and_other_written(&h);
}

#[test]
fn edited_here_deleted_in_head_with_theirs() {
    let h = at_first_of_two_deleting_a();
    h.bit("checkout head comp1 -x --auto-merge-resolve theirs");
    assert_edited_kept_and_other_written(&h);
}

/// The other way round: a file deleted locally that head changes is restored from head (as legacy does).
#[test]
fn deleted_here_changed_in_head_is_restored() {
    let h = at_first_of_two(&[("index.js", "const i = 1;\n"), ("a.js", "const a = 1;\n")], &[("a.js", "const a = 2;\n")]);
    h.remove("comp1/a.js");
    h.bit("checkout head comp1 -x");
    assert_eq!(fs::read_to_string(h.path("comp1/a.js")).unwrap(), "const a = 2;\n");
    assert_eq!(h.bitmap()["comp1"]["version"], "0.0.2", "{}", h.bitmap());
}
