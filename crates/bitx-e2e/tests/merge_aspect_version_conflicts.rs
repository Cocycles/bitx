//! A component aspect at another version on the other side of a merge (legacy ComponentConfigMerger.merge): legacy
//! looks a current aspect up on the other side and in the base by its stringId (`scope/name@version`) with
//! `findExtension(id, ignoreVersion = true)`, which compares the ids without version to that versioned id - so a
//! component aspect is never found there. The other side's aspect at a new version is merged in as an addition, and
//! nothing conflicts. bitx found it by its id without version, so the base had the aspect, the current side "removed"
//! it, and each such aspect became a `"-"` / `{}` conflict in the merge-conflict file - whose blocks legacy's writer
//! joins without commas, leaving invalid JSON once resolved.
//! The current side of the merge is the component as the workspace loads it (legacy merge-status-provider:
//! `workspace.get`), not the Version: a component dependency whose package isn't installed comes from the model after
//! all the others (DependencyListFactory getMissingDependenciesByComponentFromModel).
//! Legacy 2.2.164 merging the workspaces these cases build (`--skip-dependency-installation --ignore-config-changes
//! --auto-merge-resolve manual --no-auto-snap`) writes the same merge-conflict file and merged config.
//! Also the error for such an invalid resolved entry (legacy fails the same way: JSON.parse in
//! MergeConflictFile.getConflictParsed, on every component load - status, snap and install alike): the file's line
//! and the fix.

use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";

fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle_all();
    let dst = h.root.join(format!("snapshot-{name}"));
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(&h.ws)
        .arg(&dst)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    dst
}

fn restore(h: &Helper, snap: &PathBuf) {
    settle_all();
    fs::remove_dir_all(&h.ws).unwrap();
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(snap)
        .arg(&h.ws)
        .status()
        .unwrap()
        .success();
    assert!(ok);
}

/// comp1 with the aspect my-aspect (a component of the remote), tagged on main at my-aspect 0.0.1. Lane dev snaps a
/// change of comp1. Main moves my-aspect to 0.0.2 and comp1 with it. A workspace on the lane (without my-aspect)
/// merges main.
fn aspect_bumped_on_main() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.write("my-aspect/index.js", "module.exports = 'my-aspect';");
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add my-aspect");
    h.bit("add comp1");
    h.bit(&format!("aspect set comp1 {R}/my-aspect"));
    h.bit("tag");
    h.bit("export");
    let main_before = snapshot(&h, "main");
    h.bit("lane create dev");
    h.write(
        "comp1/index.js",
        "module.exports = () => 'comp1 on the lane';",
    );
    h.bit("snap comp1");
    h.bit("export");
    restore(&h, &main_before);
    h.write("my-aspect/index.js", "module.exports = 'my-aspect v2';");
    h.bit("tag my-aspect");
    h.bit(&format!("aspect set comp1 {R}/my-aspect@0.0.2"));
    h.bit("tag comp1 --unmodified");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.bit(&format!("lane import {R}/dev -x"));
    settle_all();
    (h, w)
}

/// No configuration conflict: the merged config takes my-aspect@0.0.2 from main.
#[test]
fn a_component_aspect_at_a_new_version_on_the_other_side_is_merged_not_conflicted() {
    let (_h, w) = aspect_bumped_on_main();
    let out = w.bit("lane merge main --no-auto-snap -x");
    assert!(
        !w.path("merge-conflict").exists(),
        "{}\n{out}",
        fs::read_to_string(w.path("merge-conflict")).unwrap_or_default()
    );
    let unmerged: Value =
        serde_json::from_str(&fs::read_to_string(w.path(".bit/unmerged.json")).unwrap()).unwrap();
    let entry = unmerged
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"]["name"] == "comp1")
        .unwrap_or_else(|| panic!("{unmerged}"));
    assert!(
        entry["mergedConfig"]
            .get(format!("{R}/my-aspect@0.0.2"))
            .is_some(),
        "{entry}"
    );
    // the merge snap completes it
    w.bit("snap -m merged");
    assert!(!w.bit("status").contains("merge-conflict"));
}

/// Whole-aspect conflicts resolved by keeping one side, as legacy writes them (no comma between blocks whose sides
/// are one line each): status, snap and install fail - as legacy's do - naming the file's line missing the comma.
#[test]
fn an_invalid_resolved_merge_conflict_entry_names_the_line_to_fix() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.bit("add comp1");
    h.bit("tag");
    let div = "-".repeat(80);
    h.write(
        "merge-conflict",
        &format!("# Resolve configuration conflicts per component and make sure the Component ID remain in place\n\n{div}\n[*] {R}/comp1\n{div}\n{{\n  \"{R}/a@0.0.2\": {{}}\n  \"{R}/b@0.0.3\": {{}}\n}}"),
    );
    for cmd in ["status", "snap -m x", "install"] {
        let err = h.fails(cmd);
        assert!(
            err.contains(&format!(
                "unable to parse the merge-conflict entry for {R}/comp1"
            )),
            "{cmd}: {err}"
        );
        assert!(err.contains("merge-conflict:8:3"), "{cmd}: {err}");
        assert!(
            err.contains(&format!(
                "add a comma at the end of line 7 (`\"{R}/a@0.0.2\": {{}}`)"
            )),
            "{cmd}: {err}"
        );
    }
    // with the comma, the entry is valid
    let fixed = h.read("merge-conflict").replace(
        &format!("\"{R}/a@0.0.2\": {{}}\n"),
        &format!("\"{R}/a@0.0.2\": {{}},\n"),
    );
    h.write("merge-conflict", &fixed);
    h.bit("status");
}

/// my-aspect's package in node_modules at `version` (`npm.addFakeNpmPackage` with the component's id), and in
/// workspace.jsonc's policy at that version (so a snap records the installed version).
fn my_aspect_installed(h: &Helper, version: &str) {
    let pkg = format!("@{R}/my-aspect");
    h.write(
        &format!("node_modules/{pkg}/index.js"),
        "module.exports = 'my-aspect';",
    );
    let pj = json!({"name": pkg, "version": version, "main": "index.js", "componentId": {"scope": R, "name": "my-aspect", "version": version}});
    h.write(
        &format!("node_modules/{pkg}/package.json"),
        &serde_json::to_string_pretty(&pj).unwrap(),
    );
    let ws = h.read("workspace.jsonc");
    let ws = match ws.find(&format!("\"{pkg}\": \"")) {
        Some(at) => {
            let start = at + pkg.len() + 6;
            let end = start + ws[start..].find('"').unwrap();
            format!("{}{version}{}", &ws[..start], &ws[end..])
        }
        None => ws.replacen(
            "\"dependencies\": {}",
            &format!("\"dependencies\": {{ \"{pkg}\": \"{version}\" }}"),
            1,
        ),
    };
    h.write("workspace.jsonc", &ws);
}

/// my-aspect, a component of the remote, at 0.0.1, 0.0.2 and 0.0.3. comp1, in another workspace, imports its package
/// (installed at 0.0.2, as the workspace policy has it) and has it as an aspect at 0.0.1: tagged on main. Lane dev snaps a change of comp1. Main moves
/// the package and the aspect to 0.0.3. A workspace on the lane, without node_modules, merges main.
fn aspect_imported_and_not_installed() -> (Helper, Helper) {
    let p = Helper::with_remote(R);
    p.write("my-aspect/index.js", "module.exports = 'my-aspect';");
    p.bit("add my-aspect");
    for v in ["v2", "v3", "v4"] {
        p.bit("tag");
        p.bit("export");
        p.write(
            "my-aspect/index.js",
            &format!("module.exports = 'my-aspect {v}';"),
        );
    }
    let h = p.another_workspace("ws1", R);
    my_aspect_installed(&h, "0.0.2");
    h.write(
        "comp1/index.js",
        &format!("const a = require('@{R}/my-aspect');\nmodule.exports = () => 'comp1 ' + a;"),
    );
    h.bit("add comp1");
    h.bit(&format!("aspect set comp1 {R}/my-aspect@0.0.1"));
    h.bit("tag");
    h.bit("export");
    let main_before = snapshot(&h, "main-imported");
    h.bit("lane create dev");
    h.write("comp1/index.js", &format!("const a = require('@{R}/my-aspect');\nmodule.exports = () => 'comp1 on the lane ' + a;"));
    h.bit("snap comp1");
    h.bit("export");
    restore(&h, &main_before);
    my_aspect_installed(&h, "0.0.3");
    h.bit(&format!("aspect set comp1 {R}/my-aspect@0.0.3"));
    h.bit("tag comp1 --unmodified");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.bit(&format!("lane import {R}/dev -x"));
    settle_all();
    // (p owns the case directory)
    w.keep(p);
    (h, w)
}

/// Legacy loads comp1 with my-aspect's package missing, so its dependency-resolver data lists the aspect's dev entry
/// (0.0.1) first and the runtime entry (0.0.2, from the model) after it: the config merge compares 0.0.1 - neither the
/// base's 0.0.2 nor main's 0.0.3 - and conflicts. From the Version, whose runtime entry comes first, it was the base's
/// 0.0.2, and main's 0.0.3 merged in silently.
#[test]
fn the_current_side_lists_dependencies_that_are_not_installed_after_the_others() {
    let (_h, w) = aspect_imported_and_not_installed();
    assert!(!w.path(&format!("node_modules/@{R}/my-aspect")).exists());
    let out = w.bit("lane merge main --no-auto-snap -x");
    let mc = fs::read_to_string(w.path("merge-conflict"))
        .unwrap_or_else(|_| panic!("no merge-conflict file\n{out}"));
    // (the aspect's dev entry: a devDependencies conflict)
    assert!(
        mc.contains(&format!(
            "\"devDependencies\": [\n        {{\n          \"name\": \"@{R}/my-aspect\""
        )),
        "{mc}"
    );
    assert!(
        mc.contains("\"version\": \"0.0.1\",\n=======\n          \"version\": \"0.0.3\","),
        "{mc}"
    );
}
