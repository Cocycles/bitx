//! `bitx ide <endpoint>`: legacy's bit-server API for IDEs (the VS Code extension's), one request per call. Each
//! result has the shape legacy's `/api/ide/<method>` and `/api/cli/<command>` respond with (api-for-ide.ts), and
//! stdout is that JSON only, whatever the call prints along the way.

use crate::common;

use common::*;
use serde_json::{json, Value};
use std::fs;

const R: &str = "remote-scope";

/// comp1 (depends on comp2) and comp2, tagged and exported.
fn exported() -> Helper {
    let h = Helper::with_remote(R);
    h.write(
        "comp1/index.js",
        "const c2 = require('@remote-scope/comp2');\nmodule.exports = () => 'comp1' + c2();\n",
    );
    h.write("comp2/index.js", "module.exports = () => 'comp2';\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("tag -m first");
    h.bit("export");
    h
}

/// A path bitx reports names the workspace file `relative`: the same file however it's spelled (the temp dir is a
/// symlink on macOS; on Windows a short `RUNNER~1` name, where canonicalize gives the long `\\?\` form), and a plain
/// path an IDE opens (not the verbatim `\\?\` one).
#[track_caller]
fn assert_names(h: &Helper, reported: &serde_json::Value, relative: &str) {
    let s = reported
        .as_str()
        .unwrap_or_else(|| panic!("not a path: {reported}"));
    assert!(!s.starts_with(r"\\?\"), "a verbatim path: {s}");
    let canon = |p: &std::path::Path| {
        p.canonicalize()
            .unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    };
    assert_eq!(
        canon(std::path::Path::new(s)),
        canon(&h.path(relative)),
        "{s}"
    );
}

#[test]
fn cli_version_reports_the_bit_runtime_bitx_implements() {
    let h = Helper::new();
    let v = h.ide_ok("cli/version", json!([]));
    // the extension gates features on legacy versions (e.g. > 2.0.9)
    let bit = v["bit"].as_str().unwrap();
    assert!(bit.starts_with("2."), "{v}");
    assert!(v["bitx"].is_string(), "{v}");
}

#[test]
fn an_unknown_method_fails_like_the_server() {
    let h = Helper::new();
    let err = h.ide("ide/noSuchMethod", json!([])).unwrap_err();
    assert!(err.contains("API \"noSuchMethod\" was not found"), "{err}");
}

#[test]
fn files_status_and_the_last_snap_objects() {
    let h = exported();
    h.write("comp2/index.js", "module.exports = () => 'comp2 v2';\n");
    h.write("comp2/extra.js", "// new\n");
    h.write("comp3/index.js", "module.exports = 3;\n");
    h.bit("add comp3");
    let data = h.ide_ok("ide/getDataToInitSCM", json!([{ "useHashes": true }]));
    assert_eq!(
        data[format!("{R}/comp1")]["filesStatus"],
        json!({ "index.js": "unchanged" })
    );
    assert_eq!(
        data[format!("{R}/comp2")]["filesStatus"],
        json!({ "extra.js": "new", "index.js": "modified" })
    );
    assert_eq!(
        data[format!("{R}/comp3")]["filesStatus"],
        json!({ "index.js": "new" })
    );
    assert_eq!(data[format!("{R}/comp2")]["compDir"], "comp2");
    // the last snap's file objects: their paths in the local scope (the extension reads them for the diff)
    let obj = data[format!("{R}/comp2")]["objectPathsFromLastSnap"]["comp2/index.js"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(fs::metadata(&obj).is_ok_and(|m| m.len() > 0), "{obj}");
    assert_eq!(
        data[format!("{R}/comp3")]["objectPathsFromLastSnap"],
        json!({})
    );
    assert_eq!(
        h.ide_ok("ide/getFilesStatus", json!([format!("{R}/comp2")])),
        json!({ "extra.js": "new", "index.js": "modified" })
    );
    // a deleted file
    h.remove("comp1/index.js");
    h.write("comp1/main.js", "module.exports = 1;\n");
    let st = h.ide_ok("ide/getFilesStatus", json!([format!("{R}/comp1")]));
    assert_eq!(st["index.js"], "deleted", "{st}");
}

#[test]
fn mini_status_of_one_component() {
    let h = exported();
    h.write("comp2/index.js", "module.exports = () => 'comp2 v2';\n");
    let m = h.ide_ok("cli/mini-status", json!([format!("{R}/comp2")]));
    assert_eq!(m["modified"], json!([format!("{R}/comp2")]));
    assert_eq!(m["newComps"], json!([]));
    let m = h.ide_ok("cli/mini-status", json!([format!("{R}/comp1")]));
    assert_eq!(m["modified"], json!([]));
}

/// the IDE marks a component whose change breaks its API as it's saved: mini-status carries status's API verdict
#[test]
fn mini_status_carries_the_api_change() {
    let h = Helper::new();
    h.write(
        "pay/index.ts",
        "export function retry(id: string): boolean { return id.length > 0; }\n",
    );
    h.write(
        "money/index.ts",
        "export function format(n: number): string { return String(n); }\n",
    );
    h.bit("add pay");
    h.bit("add money");
    h.bit("tag -m first");
    h.write("pay/index.ts", "export function retry(id: string, attempts: number): boolean { return id.length > attempts; }\n");
    let pay = h.ide_ok("cli/mini-status", json!(["pay"]));
    let api = &pay["apiChanges"][0]["api"];
    assert_eq!(api["bump"], "major", "{pay}");
    assert_eq!(api["changes"][0]["name"], "retry", "{pay}");
    assert_eq!(api["changes"][0]["verdict"], "breaking", "{pay}");
    // an unchanged component has none
    let money = h.ide_ok("cli/mini-status", json!(["money"]));
    assert_eq!(money["apiChanges"], json!([]), "{money}");
}

/// for the IDE to mark in the code: each API change where it's declared, and where the dependents use what broke
#[test]
fn api_impact_locates_the_changes_and_the_uses_they_break() {
    let h = Helper::new();
    h.write("pay/index.ts", "export function retry(id: string): boolean { return id.length > 0; }\nexport class Box {\n  size: number = 1;\n}\n");
    h.write(
        "checkout/index.ts",
        "import { retry } from '@my-scope/pay';\nexport const go = () => retry('a');\n",
    );
    h.bit("add pay");
    h.bit("add checkout");
    h.bit("tag -m first");
    // (measured from each component's last version: no git base)
    assert_eq!(
        h.ide_ok("ide/getApiImpact", json!([])),
        json!({ "components": [], "base": null })
    );

    h.write("pay/index.ts", "// v2\nexport function retry(id: string, attempts: number): boolean { return id.length > attempts; }\nexport class Box {\n  size: string = '1';\n}\n");
    let r = h.ide_ok("ide/getApiImpact", json!([]));
    let pay = &r["components"][0];
    assert_eq!(pay["id"], "my-scope/pay", "{r}");
    assert_eq!(pay["bump"], "major", "{r}");
    let change = |name: &str| {
        pay["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("{name}: {r}"))
    };
    let retry = change("retry");
    assert_names(&h, &retry["file"], "pay/index.ts");
    assert_eq!(
        (retry["line"].clone(), retry["column"].clone()),
        (json!(2), json!(17)),
        "{r}"
    );
    // a member: its own line in the class
    let size = change("Box.size");
    assert_eq!(
        (size["line"].clone(), size["column"].clone()),
        (json!(4), json!(3)),
        "{r}"
    );
    assert_eq!(pay["dependents"], json!(["my-scope/checkout"]), "{r}");
    // the call passing one argument, in the dependent
    let uses = pay["uses"].as_array().unwrap();
    let call = uses
        .iter()
        .find(|u| u["export"] == "retry" && u["verdict"] == "breaks")
        .unwrap_or_else(|| panic!("{r}"));
    assert_eq!(call["dependent"], "my-scope/checkout", "{r}");
    assert_names(&h, &call["file"], "checkout/index.ts");
    assert_eq!(call["line"], 2, "{r}");
}

/// An npm workspace on git's `main`: `lib`, and `app` calling it. Then on a branch, `lib`'s `retry` gets a required
/// parameter (uncommitted).
fn packages_on_a_branch(h: &Helper) {
    h.remove(".bitmap");
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string(),
    );
    h.write(
        "packages/lib/package.json",
        &json!({ "name": "lib", "version": "1.0.0", "main": "index.ts" }).to_string(),
    );
    h.write(
        "packages/lib/index.ts",
        "export function retry(id: string): boolean { return id.length > 0; }\n",
    );
    h.write("packages/app/package.json", &json!({ "name": "app", "version": "1.0.0", "main": "index.ts", "dependencies": { "lib": "*" } }).to_string());
    h.write(
        "packages/app/index.ts",
        "import { retry } from 'lib';\nexport const go = () => retry('a');\n",
    );
    h.git(&["init", "-q"]);
    h.git(&["checkout", "-qb", "main"]);
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "init"]);
    h.git(&["checkout", "-qb", "feature"]);
    h.write("packages/lib/index.ts", "export function retry(id: string, attempts: number): boolean { return id.length > attempts; }\n");
}

#[track_caller]
fn assert_breaks_app(h: &Helper, r: &Value) {
    let lib = r["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["changes"][0]["name"] == "retry")
        .unwrap_or_else(|| panic!("{r}"));
    assert_eq!(lib["bump"], "major", "{r}");
    assert_names(h, &lib["changes"][0]["file"], "packages/lib/index.ts");
    assert_eq!(lib["changes"][0]["line"], 1, "{r}");
    let call = &lib["uses"][0];
    assert_eq!(call["verdict"], "breaks", "{r}");
    assert_names(h, &call["file"], "packages/app/index.ts");
    assert_eq!(call["line"], 2, "{r}");
    // the package names, how a repository without Bit names its packages
    assert_eq!(r["packages"][lib["id"].as_str().unwrap()], "lib", "{r}");
    assert_eq!(
        r["packages"][call["dependent"].as_str().unwrap()],
        "app",
        "{r}"
    );
}

/// packages never versioned have no last version to compare with: measured from where the branch left the default
/// branch, as `bitx impact`
#[test]
fn api_impact_of_unversioned_packages_is_measured_from_the_default_branch() {
    let h = Helper::new();
    packages_on_a_branch(&h);
    let r = h.ide_ok("ide/getApiImpact", json!([]));
    assert_eq!(r["base"], "main", "{r}");
    assert_breaks_app(&h, &r);
}

/// a repository where bitx was never initialized: read as `bitx init` would see it, against a git revision, with
/// nothing written to it
#[test]
fn api_impact_without_bitx_init_compares_with_a_git_revision() {
    let h = Helper::new();
    packages_on_a_branch(&h);
    h.remove("workspace.jsonc");
    for scope in [".bit", ".git/bit"] {
        let _ = fs::remove_dir_all(h.path(scope));
    }
    let r = h.ide_ok("ide/getApiImpact", json!([{ "base": "main" }]));
    assert_eq!(r["base"], "main", "{r}");
    assert_breaks_app(&h, &r);
    assert!(
        !h.path("workspace.jsonc").exists() && !h.path(".bitmap").exists(),
        "nothing is written"
    );
}

/// `bitx blame <file>` (legacy BlameCmd, not git's): the IDE's blame as legacy's table - each line with the version
/// that last changed it; `-m` adds the version's message.
#[test]
fn blame_command_prints_the_version_that_last_changed_each_line() {
    let h = exported();
    h.write(
        "comp2/index.js",
        "module.exports = () => 'comp2';\n// more\n",
    );
    h.bit("tag -m second");
    let run = h.run("blame comp2/index.js");
    assert!(run.ok, "{}", run.out);
    let lines: Vec<&str> = run.out.lines().collect();
    assert_eq!(lines.len(), 3, "{}", run.out);
    // the first line is the first tag's, the added one the second's
    assert!(
        lines[0].contains(" 0.0.1 ") && lines[0].ends_with("1) module.exports = () => 'comp2';"),
        "{}",
        run.out
    );
    assert!(
        lines[1].contains(" 0.0.2 ") && lines[1].ends_with("2) // more"),
        "{}",
        run.out
    );
    assert!(
        !run.out.contains("second"),
        "the message only with -m: {}",
        run.out
    );

    let run = h.run("blame comp2/index.js -m");
    assert!(
        run.ok
            && run
                .out
                .lines()
                .nth(1)
                .is_some_and(|l| l.contains(" second ")),
        "{}",
        run.out
    );

    // a file no component has
    h.write("not-tracked.js", "x\n");
    let run = h.run("blame not-tracked.js");
    assert!(
        run.ok && run.out.contains("no results found"),
        "{}",
        run.out
    );
}

#[test]
fn file_history_blame_and_changed_files() {
    let h = exported();
    h.write(
        "comp2/index.js",
        "module.exports = () => 'comp2 v2';\n// more\n",
    );
    h.bit("tag -m second");
    let abs = h.path("comp2/index.js").to_string_lossy().to_string();
    let log = h.ide_ok("ide/logFile", json!([abs]));
    let log = log.as_array().unwrap();
    assert_eq!(log.len(), 2, "{log:?}");
    assert_eq!(log[0]["tag"], "0.0.1");
    assert_eq!(log[1]["tag"], "0.0.2");
    assert_eq!(log[1]["parentFileHash"], log[0]["fileHash"]);
    assert!(log[0].get("parentFileHash").is_none(), "{log:?}");

    let blame = h.ide_ok("ide/blame", json!([abs]));
    let lines = blame.as_array().unwrap();
    assert_eq!(
        lines[0]["lineContent"],
        "module.exports = () => 'comp2 v2';"
    );
    assert_eq!(lines[0]["tag"], "0.0.2");
    assert_eq!(
        lines[0]["previousLineContent"],
        "module.exports = () => 'comp2';"
    );
    assert_eq!(lines[1]["lineContent"], "// more");
    assert_eq!(lines[1]["message"], "second");

    let changed = h.ide_ok("ide/changedFilesFromParent", json!([format!("{R}/comp2")]));
    assert_eq!(changed.as_array().unwrap().len(), 1, "{changed}");
    assert_names(&h, &changed[0]["filePath"], "comp2/index.js");
    assert_eq!(changed[0]["hash"], log[1]["fileHash"]);
    assert_eq!(changed[0]["parentHash"], log[0]["fileHash"]);

    // catObject: the object's content as a JSON string (legacy's JSON.stringify of it)
    let content = h.ide_ok("ide/catObject", json!([log[0]["fileHash"]]));
    let content: String = serde_json::from_str(content.as_str().unwrap()).unwrap();
    assert_eq!(content, "module.exports = () => 'comp2';\n");
}

/// An imported component's older versions may lack their files locally (a lean import brings them later): the file
/// history fetches what it lists, so each entry opens (catObject), as legacy imports a missing version with its files.
#[test]
fn file_history_fetches_older_versions_files() {
    let h = exported();
    h.write("comp2/index.js", "module.exports = () => 'comp2 v2';\n");
    h.bit("tag -m second");
    h.bit("export");
    let w = h.another_workspace("importer", R);
    w.bit(&format!("import {R}/comp2"));
    w.settle();
    let abs = w
        .path(&format!("{R}/comp2/index.js"))
        .to_string_lossy()
        .to_string();
    let log = w.ide_ok("ide/logFile", json!([abs]));
    let log = log.as_array().unwrap();
    assert_eq!(log.len(), 2, "{log:?}");
    // the first version's file gone from the local scope, as a lean import leaves it
    let first = log[0]["fileHash"].as_str().unwrap().to_string();
    let object = w.path(&format!(".bit/objects/{}/{}", &first[..2], &first[2..]));
    fs::remove_file(&object).unwrap();

    w.ide_ok("ide/logFile", json!([abs]));
    assert!(object.is_file(), "the history's file object wasn't fetched");
    let content = w.ide_ok("ide/catObject", json!([first]));
    let content: String = serde_json::from_str(content.as_str().unwrap()).unwrap();
    assert_eq!(content, "module.exports = () => 'comp2';\n");
}

#[test]
fn log_is_legacys() {
    let h = exported();
    let log = h.ide_ok("cli/log", json!([format!("{R}/comp1")]));
    let e = &log[0];
    assert_eq!(e["tag"], "0.0.1");
    assert_eq!(e["message"], "first");
    assert_eq!(e["onLane"], false);
    // legacy's moment format, the username as recorded
    let date = e["date"].as_str().unwrap();
    assert!(
        date.len() == 19 && date.chars().nth(10) == Some(' '),
        "{date}"
    );
    assert!(!e["username"].as_str().unwrap().contains('<'), "{e}");
}

#[test]
fn config_changes_of_modified_components() {
    let h = exported();
    // comp2 modified: comp1's dependency on it is "<modified>" in the workspace
    h.write("comp2/index.js", "module.exports = () => 'comp2 v2';\n");
    let m = h.ide_ok("ide/getModifiedByConfig", json!([]));
    let comp1 = m
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == format!("{R}/comp1"))
        .unwrap_or_else(|| panic!("{m}"));
    let ws_deps: Vec<&str> = comp1["dependencies"]["workspace"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        ws_deps
            .iter()
            .any(|d| d.starts_with(&format!("{R}/comp2@<modified> (runtime)"))),
        "{ws_deps:?}"
    );
    let scope_deps: Vec<&str> = comp1["dependencies"]["scope"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        scope_deps
            .iter()
            .any(|d| d.starts_with(&format!("{R}/comp2@0.0.1 (runtime)"))),
        "{scope_deps:?}"
    );

    let c = h.ide_ok("ide/getConfigForDiff", json!([format!("{R}/comp1")]));
    assert_eq!(c["version"], "0.0.1");
    assert!(
        c["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d.as_str().unwrap().starts_with(&format!("{R}/comp2@0.0.1"))),
        "{c}"
    );
}

#[test]
fn components_paths_and_metadata() {
    let h = exported();
    let list = h.ide_ok("ide/listIdsWithPaths", json!([]));
    assert_names(&h, &list[format!("{R}/comp1")], "comp1");
    assert_names(
        &h,
        &h.ide_ok("ide/getMainFilePath", json!([format!("{R}/comp1")])),
        "comp1/index.js",
    );
    let files = h.ide_ok("ide/getCompFiles", json!([format!("{R}/comp1")]));
    assert_eq!(files["filesRelative"], json!(["index.js"]));
    h.bit(&format!("deprecate {R}/comp2"));
    let meta = h.ide_ok("ide/getCompsMetadata", json!([]));
    let of = |id: &str| {
        meta.as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{meta}"))
    };
    assert_eq!(of(&format!("{R}/comp2"))["isDeprecated"], true);
    assert_eq!(of(&format!("{R}/comp1"))["isDeprecated"], false);
    assert!(of(&format!("{R}/comp1"))["env"]["id"].is_string(), "{meta}");
}

/// A component deleted locally (not yet snapped) isn't listed, as legacy's listIds leaves it out: its directory is
/// gone, and the IDE's tree, SCM and metadata would show a component with no files.
#[test]
fn a_deleted_component_is_not_listed() {
    let h = exported();
    let deleted = format!("{R}/comp2");
    h.bit(&format!("delete {deleted} --silent"));
    let list = h.ide_ok("ide/listIdsWithPaths", json!([]));
    assert!(list.get(&deleted).is_none(), "{list}");
    assert!(list.get(format!("{R}/comp1")).is_some(), "{list}");
    let scm = h.ide_ok("ide/getDataToInitSCM", json!([{ "useHashes": true }]));
    assert!(scm.get(&deleted).is_none(), "{scm}");
    let meta = h.ide_ok("ide/getCompsMetadata", json!([]));
    assert!(
        meta.as_array()
            .unwrap()
            .iter()
            .all(|c| c["id"] != deleted.as_str()),
        "{meta}"
    );
}

#[test]
fn tag_export_and_a_lane_round_trip() {
    let h = exported();
    h.write("comp2/index.js", "module.exports = () => 'comp2 v2';\n");
    // the tag prints its report: stdout is the result only (the helper fails otherwise)
    let tagged = h.ide_ok("ide/tag", json!(["second"]));
    assert_eq!(
        tagged,
        json!([format!("{R}/comp1@0.0.2"), format!("{R}/comp2@0.0.2")])
    );
    let exported = h.ide_ok("ide/export", json!([]));
    assert_eq!(
        exported["componentsIds"],
        json!([format!("{R}/comp1@0.0.2"), format!("{R}/comp2@0.0.2")])
    );

    assert_eq!(h.ide_ok("ide/getCurrentLaneObject", json!([])), Value::Null);
    let lane = h.ide_ok("ide/createLane", json!(["dev"]));
    assert_eq!(lane["laneId"], json!({ "name": "dev", "scope": R }));
    assert_eq!(h.ide_ok("ide/getCurrentLaneName", json!([])), "dev");
    h.write("comp2/index.js", "module.exports = () => 'comp2 on dev';\n");
    let snapped = h.ide_ok("ide/snap", json!(["on dev"]));
    assert_eq!(snapped.as_array().unwrap().len(), 2, "{snapped}");
    let obj = h.ide_ok("ide/getCurrentLaneObject", json!([]));
    assert_eq!(obj["id"], format!("{R}/dev"));
    assert_eq!(obj["isNew"], true);

    let history = h.ide_ok("ide/getLaneHistoryForIDE", json!([]));
    assert_eq!(history["isMain"], false);
    assert!(
        history["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["message"] == "snap (on dev)"),
        "{history}"
    );

    let diff = h.ide_ok("ide/getLaneDiffForIDE", json!([]));
    let comp2 = diff["compsWithDiff"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == format!("{R}/comp2"))
        .cloned()
        .unwrap_or_else(|| panic!("{diff}"));
    assert_eq!(comp2["filesDiff"][0]["status"], "MODIFIED");
    assert_eq!(
        comp2["filesDiff"][0]["fromContent"],
        "module.exports = () => 'comp2 v2';\n"
    );
    assert_eq!(
        comp2["filesDiff"][0]["toContent"],
        "module.exports = () => 'comp2 on dev';\n"
    );

    let switched = h.ide_ok("ide/switchLane", json!(["main"]));
    assert!(
        switched["succeed"]
            .as_array()
            .unwrap()
            .contains(&json!(format!("{R}/comp2@0.0.2"))),
        "{switched}"
    );
    assert_eq!(switched["failed"], json!([]));
    assert_eq!(h.ide_ok("ide/getCurrentLaneName", json!([])), "main");
    assert_eq!(
        h.ide_ok("ide/getLaneHistoryForIDE", json!([])),
        json!({ "entries": [], "isMain": true })
    );
}

#[test]
fn delete_components_on_an_exported_lane_deletes_from_the_lane() {
    // legacy's API calls deleteComps directly: no "--lane or --update-main" question as the CLI asks
    let h = exported();
    h.ide_ok("ide/createLane", json!(["dev"]));
    h.write("comp2/index.js", "module.exports = () => 'comp2 on dev';\n");
    h.ide_ok("ide/snap", json!(["on dev"]));
    h.bit("export");
    let deleted = h.ide_ok("ide/deleteComponents", json!([format!("{R}/comp2")]));
    assert_eq!(deleted.as_array().unwrap().len(), 1, "{deleted}");
    assert!(
        deleted[0]
            .as_str()
            .unwrap()
            .starts_with(&format!("{R}/comp2@")),
        "{deleted}"
    );
    let removed = h.status()["locallySoftRemoved"].clone();
    assert_eq!(removed.as_array().map(|a| a.len()), Some(1), "{removed}");
    // still on main once the lane is merged: only --update-main deletes it there
    let entry = fs::read_to_string(h.path(".bitmap")).unwrap();
    assert!(!entry.contains("removeOnMain"), "{entry}");
}

#[test]
fn default_scope_and_remove() {
    let h = exported();
    assert_eq!(h.ide_ok("ide/getDefaultScope", json!([])), R);
    assert_eq!(
        h.ide_ok("ide/setDefaultScope", json!(["other-scope"])),
        "other-scope"
    );
    assert_eq!(h.ide_ok("ide/getDefaultScope", json!([])), "other-scope");
    h.write("comp3/index.js", "module.exports = 3;\n");
    h.bit("add comp3");
    let removed = h.ide_ok("ide/removeComponent", json!(["other-scope/comp3"]));
    assert_eq!(removed["removedComponentIds"], json!(["other-scope/comp3"]));
}
