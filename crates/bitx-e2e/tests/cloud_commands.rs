//! The `bit` commands Bit Cloud runs in cloud workspaces, serverless workspaces and Hope's agent instructions, and
//! parses: `apply --file <f> --json -x --restart-vscode-servers`, `mini-status --json`, `get-deps <pattern> --json -c`,
//! `import <ids> --json`, `show <id> --json -c`, `check-types -c`, `test -c`, `validate -c`, `log-file`, `insights`,
//! `import --silent`. Each JSON assertion follows the caller's parsing code (quoted at the case); where the caller
//! treats any stderr as a failure (`if (output?.stdErr || !output?.stdOut)`), stderr is asserted empty.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::{exported_main, fresh};
use std::process::Output;

/// `bit <line>`'s stdout and stderr apart (callers parse stdout alone), and whether it succeeded.
fn split(h: &Helper, line: &str) -> (String, String, bool) {
    let Output {
        status,
        stdout,
        stderr,
    } = h.command(line).output().unwrap();
    (
        String::from_utf8_lossy(&stdout).to_string(),
        strip_ansi(&String::from_utf8_lossy(&stderr)),
        status.success(),
    )
}

/// `JSON.parse(output.stdOut)`: stdout must be JSON and nothing else.
fn stdout_json(h: &Helper, line: &str) -> (Value, String) {
    let (out, err, ok) = split(h, line);
    assert!(ok, "bit {line} failed:\n{out}{err}");
    let v = serde_json::from_str(&out).unwrap_or_else(|e| {
        panic!("bit {line}: stdout isn't JSON only ({e}):\n{out}\n--- stderr:\n{err}")
    });
    (v, err)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(String::from))
        .collect()
}

fn base64(data: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let b = data.as_bytes();
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// The entries file Bit Cloud writes for apply (component-service createComponentEntriesJson): componentId, files with
/// base64 contents and a delete flag, aspects, isNew, message.
fn write_entries(h: &Helper, name: &str, entries: Value) -> String {
    let p = h.path("..").join(name);
    std::fs::write(&p, entries.to_string()).unwrap();
    p.to_string_lossy().to_string()
}

/// comp1 requires comp2, both tagged; comp3 new
fn tagged_pair() -> Helper {
    let h = Helper::new();
    h.populate(2);
    h.bit("tag -m first");
    h
}

// ---- apply ----

/// cloud-workspaces.main.runtime.ts `updateWorkspace`: `bit apply --file ${fileLocation} --json -x
/// --restart-vscode-servers`, then `const stdOut = res?.stdOut ? extractJson(res.stdOut) : undefined;`. Legacy prints
/// the aspect's `data` (`{ snappedIds, newIds, updatedIds }`, exportedIds with --push). The files land: an existing
/// component's written over, added and deleted; a new one created at defaultDirectory with its aspects config.
#[test]
fn apply_writes_the_entries_into_the_workspace_as_cloud_workspaces_run_it() {
    let h = tagged_pair();
    h.write("comp2/old.js", "module.exports = 'old';\n");
    let file = write_entries(
        &h,
        ".apply-entries",
        json!([
            { "componentId": "my-scope/comp2", "files": [
                { "path": "index.js", "content": base64("module.exports = () => 'comp2 from the agent';\n") },
                { "path": "lib/extra.js", "content": base64("module.exports = 1;\n") },
                { "path": "old.js", "delete": true }
            ] },
            { "componentId": "my-scope/ui/card", "isNew": true, "message": "new card",
              "files": [{ "path": "index.js", "content": base64("module.exports = () => 'card';\n") }],
              "aspects": { "acme.aspects/flags": { "beta": true } } }
        ]),
    );
    let (v, _) = stdout_json(
        &h,
        &format!("apply --file {file} --json -x --restart-vscode-servers"),
    );
    assert_eq!(strings(&v["snappedIds"]), Vec::<String>::new(), "{v}");
    assert_eq!(strings(&v["newIds"]), vec!["my-scope/ui/card"], "{v}");
    assert_eq!(
        strings(&v["updatedIds"]),
        vec!["my-scope/comp2@0.0.1"],
        "{v}"
    );
    assert!(
        v.get("code").is_none() && v.get("exportedIds").is_none(),
        "legacy prints the data alone: {v}"
    );
    assert_eq!(
        h.read("comp2/index.js"),
        "module.exports = () => 'comp2 from the agent';\n"
    );
    assert_eq!(h.read("comp2/lib/extra.js"), "module.exports = 1;\n");
    assert!(!h.path("comp2/old.js").exists());
    let bitmap = h.bitmap();
    let card = bitmap
        .as_object()
        .unwrap()
        .iter()
        .find(|(k, _)| k.ends_with("ui/card"))
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| panic!("{bitmap}"));
    assert_eq!(
        card["config"]["acme.aspects/flags"],
        json!({ "beta": true }),
        "{card}"
    );
    let dir = card["rootDir"].as_str().unwrap().to_string();
    assert_eq!(
        h.read(&format!("{dir}/index.js")),
        "module.exports = () => 'card';\n"
    );
    let status = h.status();
    assert!(
        strings(&status["newComponents"]).contains(&"my-scope/ui/card".to_string()),
        "{status}"
    );
    assert!(
        strings(&status["modifiedComponents"]).contains(&"my-scope/comp2".to_string()),
        "{status}"
    );
}

/// cloud-workspaces' WorkspaceStatus after `apply --file <f> --json -x --restart-vscode-servers` created a new component
/// whose package isn't installed: `status --json`'s issues are legacy's objects (IssuesList.toObjectIncludeDataAsString)
/// - `canTag()` and `listBlockingIssues()` keep the components with an issue whose `isTagBlocker` is truthy, so
/// without the flag under legacy's name the release went ahead where legacy stops it.
#[test]
fn apply_x_then_status_json_has_legacys_blocking_issues() {
    let h = tagged_pair();
    let file = write_entries(
        &h,
        ".apply-new",
        json!([{ "componentId": "my-scope/ui/card", "isNew": true, "mainFile": "index.js", "message": "new card",
                 "files": [{ "path": "index.js", "content": base64("const chunk = require('lodash.chunk');\nmodule.exports = () => chunk([1, 2, 3], 2);\n") }] }]),
    );
    let (v, _) = stdout_json(
        &h,
        &format!("apply --file {file} --json -x --restart-vscode-servers"),
    );
    assert_eq!(strings(&v["newIds"]), vec!["my-scope/ui/card"], "{v}");
    let (status, _, _) = split(&h, "status --json");
    let status: Value = serde_json::from_str(&status).unwrap_or_else(|e| panic!("{e}: {status}"));
    let card = status["componentsWithIssues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "my-scope/ui/card")
        .unwrap_or_else(|| panic!("{status}"));
    let missing = card["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "MissingPackagesDependenciesOnFs")
        .unwrap_or_else(|| panic!("{card}"));
    assert_eq!(
        missing,
        &json!({
            "type": "MissingPackagesDependenciesOnFs",
            "description": "missing packages or links from node_modules to the source",
            "solution": "run \"bit install --add-missing-deps\" to fix both issues",
            "isTagBlocker": true,
            "data": [{ "filePath": "index.js", "isDevFile": false, "missingPackages": ["lodash.chunk"] }],
            "dataAsString": "          index.js -> lodash.chunk"
        })
    );
    // every issue carries legacy's fields; the WorkspaceStatus check: some component has a tag-blocking issue
    for c in status["componentsWithIssues"].as_array().unwrap() {
        for i in c["issues"].as_array().unwrap() {
            assert!(
                i["isTagBlocker"].is_boolean()
                    && i["description"].is_string()
                    && i["solution"].is_string()
                    && i["dataAsString"].is_string(),
                "{i}"
            );
        }
    }
}

/// `--snap` (createApplyCommand's `snap` option): the components get snaps (an entry's message), and snappedIds are
/// `id@hash`; `--stream`: one line, with `"end": true`.
#[test]
fn apply_snap_versions_the_applied_components() {
    let h = tagged_pair();
    let file = write_entries(
        &h,
        ".apply-snap",
        json!([{ "componentId": "comp2", "message": "agent change", "files": [{ "path": "index.js", "content": base64("module.exports = () => 'v2';\n") }] }]),
    );
    let (out, err, ok) = split(
        &h,
        &format!("apply --file {file} --json -x --snap --stream"),
    );
    assert!(ok, "{out}{err}");
    assert_eq!(out.trim().lines().count(), 1, "{out}");
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["end"], true, "{v}");
    let snapped = strings(&v["snappedIds"]);
    assert_eq!(snapped.len(), 1, "{v}");
    assert!(
        snapped[0].starts_with("my-scope/comp2@")
            && snapped[0].len() == "my-scope/comp2@".len() + 40,
        "{v}"
    );
    let log = h.json("log comp2");
    let last = log.as_array().unwrap().last().unwrap();
    assert_eq!(last["message"], "agent change", "{log}");
}

/// A failure under --json is legacy's `{ code: 1, error, stack }` on stdout, exit code 1: an isNew component that
/// exists, a file path out of its component.
#[test]
fn apply_json_failures_are_code_1_objects() {
    let h = tagged_pair();
    let file = write_entries(
        &h,
        ".apply-bad",
        json!([{ "componentId": "my-scope/comp1", "isNew": true, "files": [{ "path": "index.js", "content": base64("x") }] }]),
    );
    let (out, _, ok) = split(&h, &format!("apply --file {file} --json -x"));
    assert!(!ok);
    let v: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(v["code"], 1, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("already exists in the workspace"),
        "{v}"
    );
    assert!(v["stack"].is_string(), "{v}");
    let escape = write_entries(
        &h,
        ".apply-escape",
        json!([{ "componentId": "my-scope/comp1", "files": [{ "path": "../comp2/index.js", "content": base64("x") }] }]),
    );
    let (out, _, ok) = split(&h, &format!("apply --file {escape} --json -x"));
    assert!(!ok && out.contains("inside it"), "{out}");
    assert_eq!(
        h.read("comp2/index.js"),
        "module.exports = () => 'comp2';",
        "nothing written outside the component"
    );
}

/// `apply` stays git's when its arguments are git's (a patch file), and `bitx git apply` is always git's: Bit's
/// apply never swallows a git apply, and a git apply never gets Bit's arguments.
#[test]
fn apply_with_gits_arguments_runs_git() {
    let h = Helper::new();
    let r = h.run("apply no-such.patch");
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains("no-such.patch") && !r.out.contains("componentId"),
        "git's error: {}",
        r.out
    );
    let r = h.run("git apply --file x");
    assert!(
        !r.ok && r.out.contains("unknown option"),
        "git's: {}",
        r.out
    );
    let help = h.bit("apply --file x --help");
    assert!(
        help.contains("componentId") && help.contains("--restart-vscode-servers"),
        "{help}"
    );
}

// ---- mini-status ----

/// serverless-workspace.ts `parseBitStatus`: `bit mini-status --json`, then `modifiedComponents: status.modifiedComponents
/// || status.modified, newComponents: status.newComponents || status.newComps` - legacy's `{ modified, newComps }`,
/// ids without versions, `compWithIssues` always (empty without --show-issues, as legacy's); `ms` and a pattern too.
#[test]
fn mini_status_json_is_legacys_shape() {
    let h = tagged_pair();
    h.write("comp2/index.js", "module.exports = () => 'changed';");
    h.write("comp3/index.js", "module.exports = () => 'comp3';");
    h.bit("add comp3");
    let (v, err) = stdout_json(&h, "mini-status --json");
    assert_eq!(strings(&v["modified"]), vec!["my-scope/comp2"], "{v}");
    assert_eq!(strings(&v["newComps"]), vec!["my-scope/comp3"], "{v}");
    assert_eq!(v["compWithIssues"], json!([]), "{v}");
    assert!(err.trim().is_empty(), "{err}");
    let (only, _) = stdout_json(&h, "ms comp3 --json");
    assert_eq!(
        only,
        json!({ "modified": [], "newComps": ["my-scope/comp3"], "compWithIssues": [] })
    );
    let (issues, _) = stdout_json(&h, "mini-status --json --show-issues -c");
    assert!(issues["compWithIssues"].is_array(), "{issues}");
    // every component with issues, not only the new and modified ones (legacy loads them all): comp1 is neither
    let with: Vec<&str> = issues["compWithIssues"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert!(with.contains(&"my-scope/comp1"), "{issues}");
    let text = h.bit("mini-status");
    assert!(
        text.contains("modified components (files only):\nmy-scope/comp2")
            && text.contains("new components:\nmy-scope/comp3"),
        "{text}"
    );
}

// ---- get-deps ----

/// cloud-workspaces `listWorkspaceComponentDependencies`: `bit get-deps ${pattern} --json -c` (pattern: ids joined by
/// ','), `if (output?.stdErr || !output?.stdOut)` fails, then `Object.keys(componentDependencies.dependencies)` and
/// each value `.map((dep) => ComponentID.fromString(dep))` - keys are the components' ids, values their component
/// dependencies' ids (`-c`: no packages).
#[test]
fn get_deps_json_components_only() {
    let h = tagged_pair();
    let (v, err) = stdout_json(&h, "get-deps my-scope/comp1,my-scope/comp2 --json -c");
    assert!(err.is_empty(), "the caller fails on any stderr: {err}");
    assert_eq!(v["pattern"], "my-scope/comp1,my-scope/comp2");
    let deps = v["dependencies"]
        .as_object()
        .unwrap_or_else(|| panic!("{v}"));
    assert_eq!(
        deps.keys().cloned().collect::<Vec<_>>(),
        vec!["my-scope/comp1@0.0.1", "my-scope/comp2@0.0.1"],
        "{v}"
    );
    assert_eq!(
        strings(&deps["my-scope/comp1@0.0.1"]),
        vec!["my-scope/comp2@0.0.1"],
        "{v}"
    );
    assert!(strings(&deps["my-scope/comp2@0.0.1"]).is_empty(), "{v}");
    // without -c the packages come too; --flat is one list
    let (all, _) = stdout_json(&h, "get-deps comp1 --json");
    assert!(
        strings(&all["dependencies"]["my-scope/comp1@0.0.1"]).len() >= 1,
        "{all}"
    );
    let (flat, _) = stdout_json(&h, "get-deps comp1 --json --flat -c");
    assert_eq!(strings(&flat), vec!["my-scope/comp2@0.0.1"], "{flat}");
}

// ---- show -c ----

/// cloud-workspaces `getComponentDetails`: `bit show ${pattern} --json -c`, `if (output?.stdErr || !output?.stdOut)`
/// fails, then `componentDetailsJson?.find((detail) => detail.title === name)?.json` for 'id', 'files',
/// 'dependencies', 'package name', 'env'. Legacy's `-c` (`--compare`) is legacy-only there: accepted, ignored.
#[test]
fn show_json_c_has_the_fragments_the_cloud_reads() {
    let h = tagged_pair();
    let (v, err) = stdout_json(&h, "show my-scope/comp1@0.0.1 --json -c");
    assert!(err.is_empty(), "the caller fails on any stderr: {err}");
    let by_title = |t: &str| {
        v.as_array()
            .unwrap()
            .iter()
            .find(|d| d["title"] == t)
            .map(|d| d["json"].clone())
    };
    assert_eq!(by_title("id"), Some(json!("my-scope/comp1@0.0.1")), "{v}");
    assert!(by_title("files").is_some_and(|f| f.is_array()), "{v}");
    assert!(
        by_title("dependencies").is_some_and(|d| d.is_array()),
        "{v}"
    );
    assert!(
        by_title("package name").is_some_and(|p| p.as_str().is_some_and(|s| s.contains("comp1"))),
        "{v}"
    );
    assert!(by_title("env").is_some(), "{v}");
}

// ---- import --json ----

/// cloud-workspaces `importComponents`: `bit import ${componentsToImport} --json`, then `JSON.parse(output.stdOut)` and
/// `json?.importDetails?.map((componentImport) => componentImport.id)` - stdout is the JSON alone (the import's own
/// output goes to stderr), ids without versions; asked-for ids the remote lacks are missingIds.
#[test]
fn import_json_lists_the_imported_ids() {
    let h = exported_main(2);
    let b = fresh(&h, "ws2");
    let (v, _) = stdout_json(&b, "import remote-scope/comp1 remote-scope/comp2 --json -x");
    let ids: Vec<String> = v["importDetails"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["id"].as_str().map(String::from))
        .collect();
    assert_eq!(ids, vec!["remote-scope/comp1", "remote-scope/comp2"], "{v}");
    assert!(
        v["importDetails"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["status"] == "added"),
        "{v}"
    );
    assert_eq!(v["missingIds"], json!([]), "{v}");
    // again: up to date
    let (again, _) = stdout_json(&b, "import remote-scope/comp1 --json -x");
    assert_eq!(again["importDetails"][0]["status"], "up to date", "{again}");
    // --silent (Hope's instructions): accepted
    b.bit("import remote-scope/comp1 --silent -x");
}

// ---- Hope's validation commands ----

/// hope.main.runtime.ts: `bit check-types -c "${componentIdsList}"`, `bit test -c "${componentIdsList}"`, `bit validate
/// -c "${componentIdsList}"` - the `-c` is accepted and the quoted ids are the pattern (comma-separated).
#[test]
fn hope_validation_commands_take_dash_c_before_the_ids() {
    let h = tagged_pair();
    for cmd in ["check-types", "test", "validate"] {
        let r = h.run(&format!("{cmd} -c \"my-scope/comp1, my-scope/comp2\""));
        assert!(!r.out.contains("unexpected argument"), "{cmd}: {}", r.out);
        // the ids are the pattern: an unknown one says so
        let r = h.run(&format!("{cmd} -c \"my-scope/no-such\""));
        assert!(!r.out.contains("unexpected argument"), "{cmd}: {}", r.out);
    }
}

// ---- log-file ----

/// hope-dev.ts: "`bit log-file <filepath>` shows how a file changed across versions" (legacy LogFileCmd): oldest first,
/// the versions that changed it, with the diff from the previous one; `--one-line`; `--json` gives legacy's
/// getFileLog entries.
#[test]
fn log_file_shows_the_versions_that_changed_the_file() {
    let h = tagged_pair();
    h.write("comp2/index.js", "module.exports = () => 'comp2 v2';");
    h.bit("tag comp2 -m second");
    h.write("comp1/index.js", "const comp2 = require('@my-scope/comp2');\nmodule.exports = () => 'comp1 v3 and ' + comp2();");
    h.bit("tag comp1 -m third");
    let (v, _) = stdout_json(&h, "log-file comp2/index.js --json");
    let entries = v.as_array().unwrap();
    assert_eq!(
        entries.len(),
        2,
        "comp1's tags didn't change comp2's file: {v}"
    );
    assert_eq!(entries[0]["tag"], "0.0.1");
    assert!(entries[0].get("fileDiff").is_none(), "{v}");
    assert_eq!(entries[1]["tag"], "0.0.2");
    assert_eq!(entries[1]["message"], "second");
    let diff = entries[1]["fileDiff"].as_str().unwrap();
    assert!(
        diff.contains("-module.exports = () => 'comp2';")
            && diff.contains("+module.exports = () => 'comp2 v2';"),
        "{diff}"
    );
    for e in entries {
        for k in ["hash", "username", "email", "date", "message", "fileHash"] {
            assert!(e.get(k).is_some(), "{k}: {e}");
        }
    }
    let text = h.bit("log-file comp2/index.js");
    assert!(
        text.contains("tag 0.0.1 (")
            && text.contains("<FILE-ADDED>")
            && text.contains("tag 0.0.2 ("),
        "{text}"
    );
    let one = h.bit("log-file comp2/index.js -o");
    assert_eq!(one.trim().lines().count(), 2, "{one}");
}

// ---- insights ----

/// Hope's `bit insights` (legacy InsightsCmd): `--list` names them, `--json` is per insight `{ metaData: { name,
/// description }, data, message }`; `circular` finds a cycle between workspace components.
#[test]
fn insights_find_circular_dependencies() {
    let h = tagged_pair();
    let (list, _) = stdout_json(&h, "insights --list");
    assert_eq!(list, json!(["circular", "duplicate dependencies"]));
    let (clean, _) = stdout_json(&h, "insights --json");
    assert_eq!(clean[0]["metaData"]["name"], "circular");
    assert_eq!(clean[0]["data"], json!([]), "{clean}");
    assert_eq!(clean[0]["message"], "Found 0 cycles.");
    assert_eq!(clean[1]["metaData"]["name"], "duplicate dependencies");
    assert_eq!(clean[1]["message"], "Found 0 duplicate dependencies.");
    // comp2 requires comp1: a cycle
    h.write(
        "comp2/index.js",
        "const comp1 = require('@my-scope/comp1');\nmodule.exports = () => 'comp2';",
    );
    let (v, _) = stdout_json(&h, "insights circular --json");
    assert_eq!(v.as_array().unwrap().len(), 1, "{v}");
    let cycles = v[0]["data"].as_array().unwrap();
    assert_eq!(cycles.len(), 1, "{v}");
    let cycle = strings(&cycles[0]);
    assert_eq!(cycle.len(), 3, "the first repeated at the end: {v}");
    assert_eq!(cycle.first(), cycle.last());
    assert_eq!(v[0]["message"], "Found 1 cycle.");
    let text = h.bit("insights");
    assert!(
        text.contains("Found 1 cycle.") && text.contains(" → "),
        "{text}"
    );
    // `deps circular` (legacy DependenciesCircularCmd), which status points to: the same cycles
    let (deps, _) = stdout_json(&h, "deps circular --json");
    assert_eq!(deps, json!(cycles), "{deps}");
    // (legacy's renderCycles: the shared scope and version in the header, the loop drawn)
    let text = h.bit("deps circular");
    assert!(
        text.contains("Cycle - 2 components   (scope: my-scope)")
            && (text.contains("comp1  ───>  comp2  ───┘")
                || text.contains("comp2  ───>  comp1  ───┘")),
        "{text}"
    );
    // status names the issue and the command, which exists
    let st = h.bit("status");
    assert!(
        st.contains("circular dependencies") && st.contains("deps circular"),
        "{st}"
    );
    assert!(!st.contains("\n       issue "), "{st}");
}

/// `deps circular` with no cycles says so
#[test]
fn deps_circular_without_cycles() {
    let h = tagged_pair();
    assert!(h
        .bit("deps circular")
        .contains("No circular dependencies found"));
    let (v, _) = stdout_json(&h, "deps circular --json");
    assert_eq!(v, json!([]));
}

// ---- lane merge --build ----

/// `bit lane merge … --build` (legacy: "in case of snap during the merge, run the build-pipeline (similar to bit snap
/// --build)"): accepted; a merge that makes no snaps (main behind the lane: it takes the lane's versions) builds
/// nothing - no build, no wait.
#[test]
fn lane_merge_build_without_merge_snaps_builds_nothing() {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.bit("snap --unmodified -m on-dev");
    h.bit("export");
    h.bit("switch main -x");
    let out = h.bit("lane merge remote-scope/dev --build -x");
    assert!(!out.contains("isn't in bitx yet"), "{out}");
    let help = h.bit("lane merge --help");
    assert!(help.contains("--build"), "{help}");
}

/// The diverged case: the merge snap gets the build pipeline (`snap --build`'s, Bit's runtime; a build that fails
/// resets the merge snaps rather than keeping unbuilt ones).
#[test]
fn lane_merge_build_builds_the_merge_snaps() {
    let h = exported_main(1);
    h.bit("lane create dev");
    h.bit("snap --unmodified -m on-dev");
    h.bit("export");
    h.bit("switch main -x");
    h.bit("tag --unmodified -m on-main");
    h.bit("export");
    let out = h.bit("lane merge remote-scope/dev --build -x");
    assert!(
        out.contains("1 merge snap") && out.contains("built 1 component locally"),
        "{out}"
    );
}
