//! `bitx update-dependencies <data>` (legacy's private `teambit.scope/update-dependencies`, Ripple's "update
//! dependents" step) and `bitx _tag <data>` (legacy's private TagFromScopeCmd, Ripple's release): versions made in a
//! new bare scope from the scope's Versions, with the dependencies at the versions given - recorded as legacy records
//! them (scopes/scope/update-dependencies/update-dependencies.main.runtime.ts and snapping's tagFromScope, removed
//! from the public Bit repo in #9654 / #9658, and SnappingMain/VersionMaker of 2.2.164 that they call). Legacy's
//! commands aren't in any released Bit since (they live in Bit Cloud's CLI), so these assert legacy's semantics read
//! from its source instead of running it. JavaScript builds run with `--partial` (the preview isn't native yet).

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

fn bitx(h: &Helper, dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(bin())
        .current_dir(dir)
        .args(args)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .envs(toolchain_env())
        .env_remove("BITX_DEBUG")
        .output()
        .unwrap();
    (
        out.status.success(),
        strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )),
    )
}

fn cat(h: &Helper, dir: &Path, line: &str) -> Value {
    let args: Vec<&str> = line.split_whitespace().collect();
    let (ok, out) = bitx(h, dir, &args);
    assert!(ok, "bitx {line}:\n{out}");
    serde_json::from_str(&out[out.find(['[', '{']).unwrap_or(0)..])
        .unwrap_or_else(|e| panic!("bitx {line}: {e}\n{out}"))
}

/// A fresh bare scope (Ripple's `/tmp/scope-fs`) connected to the remote.
fn bare(h: &Helper, name: &str) -> PathBuf {
    let dir = h.root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let out = bitx(h, &dir, &["init", "--bare", name]);
    assert!(out.0, "{}", out.1);
    let p = dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][R] = Value::String(format!("file://{}", h.root.join(R).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    dir
}

/// The remote's Version of `id` at `version` (a tag or a hash).
fn remote_version(h: &Helper, id: &str, version: &str) -> Value {
    let remote = h.root.join(R);
    let comp = cat(
        h,
        &remote,
        &format!("cat-component {id} --scope {}", remote.display()),
    );
    let hash = comp["versions"][version]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| version.to_string());
    cat(
        h,
        &remote,
        &format!("cat-object {hash} --scope {}", remote.display()),
    )
}

fn remote_component(h: &Helper, id: &str) -> Value {
    let remote = h.root.join(R);
    cat(
        h,
        &remote,
        &format!("cat-object {} --scope {}", sha1(id), remote.display()),
    )
}

fn sha1(s: &str) -> String {
    use std::io::Write;
    let mut child = Command::new(sha1_tool())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

/// comp1 tagged 0.0.1 then 0.0.2, comp2 tagged 0.0.1 depending on comp1@0.0.1 - all exported, none built.
fn dependent_behind() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\n");
    h.write(
        "comp2/index.ts",
        "import { one } from '@remote-scope/comp1';\nexport const two: number = one + 1;\n",
    );
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("tag --skip-build -m first");
    h.bit("export");
    h.write("comp1/index.ts", "export const one: number = 10;\n");
    h.bit("tag comp1 --skip-build --skip-auto-tag -m second");
    h.bit("export");
    h
}

fn ext<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == name || e["extensionId"]["name"] == name)
        .unwrap_or(&Value::Null)
}

fn hash_of(h: &Helper, id: &str, version: &str) -> String {
    let remote = h.root.join(R);
    let comp = cat(
        h,
        &remote,
        &format!("cat-component {id} --scope {}", remote.display()),
    );
    comp["versions"][version]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| version.to_string())
}

/// The dependent tagged with its dependency at the highest tag the range allows: legacy's Version - the dependency
/// entry (with its package name), the dependency-resolver data, the flattened dependencies at the new version, the
/// log update-dependencies writes (`ci`, `ci@bit.dev`), the previous version as parent, a pending-then-built status,
/// no batch id and no modifications - pushed to the remote with the Component's head on it.
#[test]
fn tags_the_dependent_with_the_dependency_at_the_version_its_range_allows() {
    let h = dependent_behind();
    let previous = hash_of(&h, "remote-scope/comp2", "0.0.1");
    let scope = bare(&h, "updater");
    let data =
        r#"[{"componentId":"remote-scope/comp2","dependencies":["remote-scope/comp1@^0.0.2"]}]"#;
    let (ok, out) = bitx(
        &h,
        &scope,
        &["update-dependencies", data, "--tag", "--partial", "--push"],
    );
    assert!(ok, "{out}");
    assert!(
        out.contains("the following 1 component(s) were updated:")
            && out.contains("remote-scope/comp2@0.0.2")
            && out.contains("\tremote-scope/comp1@0.0.2"),
        "{out}"
    );
    let v = remote_version(&h, "remote-scope/comp2", "0.0.2");
    assert_eq!(
        v["dependencies"][0]["id"],
        json!({ "scope": R, "name": "comp1", "version": "0.0.2" }),
        "{v}"
    );
    assert_eq!(v["dependencies"][0]["packageName"], "@remote-scope/comp1");
    assert_eq!(
        v["flattenedDependencies"],
        json!([{ "scope": R, "name": "comp1", "version": "0.0.2" }])
    );
    let dr = ext(&v, "teambit.dependencies/dependency-resolver");
    let dep = dr["data"]["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["__type"] == "component")
        .unwrap();
    assert_eq!(
        (
            dep["id"].as_str(),
            dep["version"].as_str(),
            dep["componentId"]["version"].as_str()
        ),
        (
            Some("remote-scope/comp1@0.0.2"),
            Some("0.0.2"),
            Some("0.0.2")
        ),
        "{dep}"
    );
    assert_eq!(
        (
            v["log"]["message"].as_str(),
            v["log"]["username"].as_str(),
            v["log"]["email"].as_str()
        ),
        (Some("update-dependencies"), Some("ci"), Some("ci@bit.dev")),
        "{}",
        v["log"]
    );
    assert_eq!(v["parents"], json!([previous]));
    assert_eq!(
        v["origin"],
        json!({ "id": { "scope": R, "name": "comp2" } })
    );
    assert!(v.get("batchId").is_none(), "{v}");
    assert_eq!(
        v["modified"],
        json!([]),
        "a version made by the run has no modified log: {}",
        v["modified"]
    );
    // built (--partial: recorded as failed), the build's artifacts on it
    assert_eq!(v["buildStatus"], "failed");
    let artifacts: Vec<&str> = ext(&v, "teambit.pipelines/builder")["data"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["name"].as_str())
        .collect();
    assert!(artifacts.contains(&"package tar file"), "{artifacts:?}");
    let comp = remote_component(&h, "remote-scope/comp2");
    assert_eq!(comp["head"], comp["versions"]["0.0.2"], "{comp}");
    // flattened edges at the new versions
    let edges = cat(
        &h,
        &h.root.join(R),
        &format!(
            "cat-object {} --scope {}",
            v["flattenedEdgesRef"].as_str().unwrap(),
            h.root.join(R).display()
        ),
    );
    assert_eq!(
        edges,
        json!([{ "source": { "scope": R, "name": "comp2", "version": "0.0.2" }, "target": { "scope": R, "name": "comp1", "version": "0.0.2" }, "type": "prod" }]),
        "{edges}"
    );
}

/// Snap by default: the version to snap given is the new Version's hash and the Component's head; an invalid hash or
/// one the scope has is refused as legacy refuses it.
#[test]
fn snaps_with_the_version_to_snap_given() {
    let h = dependent_behind();
    let scope = bare(&h, "updater");
    let bad = r#"[{"componentId":"remote-scope/comp2","dependencies":["remote-scope/comp1@^0.0.2"],"versionToSnap":"abc"}]"#;
    let (ok, out) = bitx(&h, &scope, &["update-dependencies", bad, "--partial"]);
    assert!(
        !ok && out.contains("received an invalid version abc to snap"),
        "{out}"
    );
    let existing = hash_of(&h, "remote-scope/comp2", "0.0.1");
    let taken = format!(
        r#"[{{"componentId":"remote-scope/comp2","dependencies":["remote-scope/comp1@^0.0.2"],"versionToSnap":"{existing}"}}]"#
    );
    let (ok, out) = bitx(
        &h,
        &scope,
        &[
            "update-dependencies",
            &taken,
            "--partial",
            "--skip-new-scope-validation",
        ],
    );
    assert!(
        !ok && out.contains("it's already exists in the scope"),
        "{out}"
    );
    let snap = "1111111111111111111111111111111111111111";
    let data = format!(
        r#"[{{"componentId":"remote-scope/comp2","dependencies":["remote-scope/comp1@0.0.2"],"versionToSnap":"{snap}"}}]"#
    );
    let fresh = bare(&h, "updater2");
    let (ok, out) = bitx(
        &h,
        &fresh,
        &["update-dependencies", &data, "--partial", "--push"],
    );
    assert!(ok, "{out}");
    let comp = remote_component(&h, "remote-scope/comp2");
    assert_eq!(comp["head"], snap, "{comp}");
    assert!(
        comp["versions"]
            .as_object()
            .unwrap()
            .values()
            .all(|v| v != snap),
        "a snap isn't tagged: {comp}"
    );
    let v = remote_version(&h, "remote-scope/comp2", snap);
    assert_eq!(v["dependencies"][0]["id"]["version"], "0.0.2");
}

/// `--simulation` (Ripple's lane simulations): the versions to snap and the dependencies as given - a dependency
/// snapped by an earlier step of the simulation is only in this scope - saved here, never pushed (and `--push` with it
/// refused).
#[test]
fn a_simulation_takes_the_versions_as_given_and_is_never_pushed() {
    let h = dependent_behind();
    let scope = bare(&h, "simulation");
    let (ok, out) = bitx(
        &h,
        &scope,
        &["update-dependencies", "[]", "--simulation", "--push"],
    );
    assert!(
        !ok && out.contains("you cannot use both --push and --simulation flags"),
        "{out}"
    );
    let (h1, h2) = (
        "2222222222222222222222222222222222222222",
        "3333333333333333333333333333333333333333",
    );
    let step1 = format!(
        r#"[{{"componentId":"remote-scope/comp1","dependencies":[],"versionToSnap":"{h1}"}}]"#
    );
    let (ok, out) = bitx(
        &h,
        &scope,
        &["update-dependencies", &step1, "--simulation", "--partial"],
    );
    assert!(ok, "{out}");
    let step2 = format!(
        r#"[{{"componentId":"remote-scope/comp2","dependencies":["remote-scope/comp1@{h1}"],"versionToSnap":"{h2}"}}]"#
    );
    let (ok, out) = bitx(
        &h,
        &scope,
        &[
            "update-dependencies",
            &step2,
            "--simulation",
            "--partial",
            "--skip-new-scope-validation",
        ],
    );
    assert!(ok, "{out}");
    let v = cat(
        &h,
        &scope,
        &format!("cat-object {h2} --scope {}", scope.display()),
    );
    assert_eq!(
        v["dependencies"][0]["id"],
        json!({ "scope": R, "name": "comp1", "version": h1 }),
        "{v}"
    );
    assert_eq!(
        v["flattenedDependencies"],
        json!([{ "scope": R, "name": "comp1", "version": h1 }])
    );
    let local = cat(
        &h,
        &scope,
        &format!(
            "cat-object {} --scope {}",
            sha1("remote-scope/comp2"),
            scope.display()
        ),
    );
    assert_eq!(local["head"], h2, "{local}");
    // nothing reached the remote
    let remote = remote_component(&h, "remote-scope/comp2");
    assert_ne!(remote["head"], h2);
    assert!(!h
        .root
        .join(R)
        .join("objects")
        .join(&h2[..2])
        .join(&h2[2..])
        .exists());
}

/// legacy validateScopeIsNew: a scope with components of its own is refused (unless --skip-new-scope-validation).
#[test]
fn an_existing_scope_is_refused() {
    let h = dependent_behind();
    let remote = h.root.join(R);
    let data =
        r#"[{"componentId":"remote-scope/comp2","dependencies":["remote-scope/comp1@^0.0.2"]}]"#;
    let (ok, out) = bitx(&h, &remote, &["update-dependencies", data, "--partial"]);
    assert!(
        !ok && out.contains(
            "unable to run update-dependencies command on an existing scope \"remote-scope\""
        ),
        "{out}"
    );
}

/// legacy's parseData errors.
#[test]
fn the_data_is_validated() {
    let h = Helper::new();
    let scope = bare(&h, "updater");
    for (data, msg) in [
        ("{", "failed parsing the data entered as JSON"),
        ("{}", "expect data to be an array"),
        (
            r#"[{"dependencies":[]}]"#,
            "expect data item to have \"componentId\" prop",
        ),
        (
            r#"[{"componentId":"a.b/c"}]"#,
            "expect data item to have \"dependencies\" prop",
        ),
    ] {
        let (ok, out) = bitx(&h, &scope, &["update-dependencies", data]);
        assert!(!ok && out.contains(msg), "{data}: {out}");
    }
    let (ok, out) = bitx(&h, &scope, &["_tag", "[{}]"]);
    assert!(
        !ok && out.contains("expect data item to have \"componentId\" prop"),
        "{out}"
    );
}

/// A build that fails (here: a pipeline bitx doesn't run natively yet, without --partial) fails the command and
/// saves nothing, as legacy's (`throwOnError`): the scope's Component keeps its head, the remote gets nothing.
#[test]
fn a_failed_build_saves_nothing() {
    let h = dependent_behind();
    let scope = bare(&h, "updater");
    let before = remote_component(&h, "remote-scope/comp2");
    let data =
        r#"[{"componentId":"remote-scope/comp2","dependencies":["remote-scope/comp1@^0.0.2"]}]"#;
    let code_file = h.root.join("exit-code.json");
    let (ok, out) = bitx(
        &h,
        &scope,
        &[
            "update-dependencies",
            data,
            "--tag",
            "--push",
            "--save-exit-code-file",
            code_file.to_str().unwrap(),
        ],
    );
    assert!(
        !ok && out.contains("can't build these components natively yet"),
        "{out}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&fs::read_to_string(&code_file).unwrap()).unwrap(),
        json!({ "exitCode": 1 })
    );
    let local = cat(
        &h,
        &scope,
        &format!(
            "cat-object {} --scope {}",
            sha1("remote-scope/comp2"),
            scope.display()
        ),
    );
    assert_eq!(local["head"], before["head"], "{local}");
    assert!(local["versions"].get("0.0.2").is_none(), "{local}");
    assert_eq!(
        remote_component(&h, "remote-scope/comp2")["head"],
        before["head"]
    );
}

/// On a lane: the dependency's version is the lane's head (whatever the range), the dependent is snapped on the lane
/// (its parent the version it had, the lane in its origin), the lane gets a history entry, and `--push` exports the
/// lane to its scope.
#[test]
fn on_a_lane_the_dependency_is_the_lanes_head_and_the_snap_goes_on_the_lane() {
    let h = dependent_behind();
    h.bit("lane create dev");
    h.write("comp1/index.ts", "export const one: number = 100;\n");
    h.bit("snap comp1 --skip-build --skip-auto-snap -m on-the-lane");
    h.bit("export");
    let remote = h.root.join(R);
    let exported = cat(
        &h,
        &remote,
        &format!("cat-lane remote-scope/dev --scope {}", remote.display()),
    );
    let lane_head = exported["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"]["name"] == "comp1")
        .map(|c| c["head"].as_str().unwrap().to_string())
        .unwrap_or_else(|| panic!("{exported}"));
    let previous = hash_of(&h, "remote-scope/comp2", "0.0.1");
    let scope = bare(&h, "updater");
    let data =
        r#"[{"componentId":"remote-scope/comp2","dependencies":["remote-scope/comp1@^0.0.1"]}]"#;
    let (ok, out) = bitx(
        &h,
        &scope,
        &[
            "update-dependencies",
            data,
            "--lane",
            "remote-scope/dev",
            "--partial",
            "--push",
        ],
    );
    assert!(ok, "{out}");
    let lanes = cat(
        &h,
        &remote,
        &format!("cat-lane remote-scope/dev --scope {}", remote.display()),
    );
    let entry = lanes["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"]["name"] == "comp2")
        .unwrap_or_else(|| panic!("comp2 isn't on the remote lane: {lanes}"));
    let head = entry["head"].as_str().unwrap();
    let v = cat(
        &h,
        &remote,
        &format!("cat-object {head} --scope {}", remote.display()),
    );
    assert_eq!(
        v["dependencies"][0]["id"]["version"],
        lane_head.as_str(),
        "{v}"
    );
    assert_eq!(v["parents"], json!([previous]));
    assert_eq!(v["origin"]["lane"]["name"], "dev", "{}", v["origin"]);
    // main's comp2 is untouched
    assert_eq!(remote_component(&h, "remote-scope/comp2")["head"], previous);
    // the LaneHistory (sha1 of "<lane hash>:LaneHistory") has an update-dependencies entry
    let index: Value =
        serde_json::from_str(&fs::read_to_string(scope.join("index.json")).unwrap()).unwrap();
    let lane_hash = index["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"]["name"] == "dev")
        .and_then(|l| l["hash"].as_str())
        .unwrap()
        .to_string();
    let history = cat(
        &h,
        &scope,
        &format!(
            "cat-object {} --scope {}",
            sha1(&format!("{lane_hash}:LaneHistory")),
            scope.display()
        ),
    );
    assert!(
        history["history"]
            .as_object()
            .unwrap()
            .values()
            .any(|e| e["log"]["message"] == "update-dependencies"),
        "{history}"
    );
}

/// comp1 and comp2 (depending on comp1) snapped with their build (a `file://` scope's default) and exported: the
/// case and the snaps' hashes.
fn built_snaps() -> (Helper, String, String) {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\n");
    h.write(
        "comp2/index.ts",
        "import { one } from '@remote-scope/comp1';\nexport const two: number = one + 1;\n",
    );
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("snap -m first-snap");
    h.bit("export");
    let s1 = remote_component(&h, "remote-scope/comp1")["head"]
        .as_str()
        .unwrap()
        .to_string();
    let s2 = remote_component(&h, "remote-scope/comp2")["head"]
        .as_str()
        .unwrap()
        .to_string();
    (h, s1, s2)
}

/// `_tag` from built snaps (legacy's populateArtifactsFrom): each tag is its snap's Version with the snap's build data
/// and a succeeded build, the snap's log with the message given (else the snap's) and a new date, the snap as parent;
/// the versions given (`versionToTag`, else `--increment`), a dependency tagged in the same run at its new tag; the
/// snaps marked hidden (a "marked as hidden" modification) - all pushed.
#[test]
fn tag_from_built_snaps_reuses_their_build() {
    let (h, s1, s2) = built_snaps();
    let snap1 = remote_version(&h, "remote-scope/comp1", &s1);
    assert_eq!(
        snap1["buildStatus"], "succeed",
        "the fixture's snaps are built: {}",
        snap1["buildStatus"]
    );
    let scope = bare(&h, "tagger");
    let data = format!(
        r#"[{{"componentId":"remote-scope/comp1@{s1}","versionToTag":"2.0.0","message":"release one"}},{{"componentId":"remote-scope/comp2@{s2}","dependencies":["remote-scope/comp1@^1.0.0"]}}]"#
    );
    let (ok, out) = bitx(
        &h,
        &scope,
        &["_tag", &data, "--push", "--increment", "minor"],
    );
    assert!(ok, "{out}");
    assert!(
        out.contains("tagging using bitx")
            && out.contains("2 component(s) tagged")
            && out.contains("remote-scope/comp1@2.0.0")
            && out.contains("remote-scope/comp2@0.1.0"),
        "{out}"
    );
    let t1 = remote_version(&h, "remote-scope/comp1", "2.0.0");
    assert_eq!(t1["buildStatus"], "succeed");
    // the snap's build data, with the tag pipeline's run first (combineBuildDataFrom): the package repacked as the tag
    let (tb, sb) = (
        &ext(&t1, "teambit.pipelines/builder")["data"],
        &ext(&snap1, "teambit.pipelines/builder")["data"],
    );
    let artifact = |b: &Value, name: &str| {
        b["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == name)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(
        artifact(tb, "dist"),
        artifact(sb, "dist"),
        "the snap's dist"
    );
    let pkg = artifact(tb, "package tar file");
    assert!(
        pkg["files"][0]["relativePath"]
            .as_str()
            .unwrap()
            .ends_with("remote-scope-comp1-2.0.0.tgz"),
        "{pkg}"
    );
    assert_eq!(
        tb["pipeline"][0]["taskName"], "PackComponents",
        "{}",
        tb["pipeline"]
    );
    let pkg_json = tb["aspectsData"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["aspectId"] == "teambit.pkg/pkg")
        .unwrap()["data"]["pkgJson"]
        .clone();
    assert_eq!(
        (
            pkg_json["version"].as_str(),
            pkg_json["componentId"]["version"].as_str()
        ),
        (Some("2.0.0"), Some("2.0.0")),
        "{pkg_json}"
    );
    let t2 = remote_version(&h, "remote-scope/comp2", "0.1.0");
    let t2b = &ext(&t2, "teambit.pipelines/builder")["data"];
    let pj2 = t2b["aspectsData"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["aspectId"] == "teambit.pkg/pkg")
        .unwrap()["data"]["pkgJson"]
        .clone();
    assert_eq!(
        pj2["dependencies"]["@remote-scope/comp1"], "2.0.0",
        "the tag's dependency versions: {pj2}"
    );
    assert_eq!(t1["log"]["message"], "release one");
    assert_eq!(t1["log"]["username"], snap1["log"]["username"]);
    assert_ne!(t1["log"]["date"], snap1["log"]["date"]);
    assert_eq!(t1["parents"], json!([s1]));
    let snap2 = remote_version(&h, "remote-scope/comp2", &s2);
    assert_eq!(
        t2["log"]["message"], snap2["log"]["message"],
        "no message given: the snap's"
    );
    assert_eq!(
        t2["dependencies"][0]["id"],
        json!({ "scope": R, "name": "comp1", "version": "2.0.0" }),
        "{}",
        t2["dependencies"]
    );
    assert_eq!(
        t2["flattenedDependencies"],
        json!([{ "scope": R, "name": "comp1", "version": "2.0.0" }])
    );
    let c1 = remote_component(&h, "remote-scope/comp1");
    assert_eq!(c1["head"], c1["versions"]["2.0.0"], "{c1}");
    // the snaps marked hidden, on the remote too
    let hidden = remote_version(&h, "remote-scope/comp1", &s1);
    assert_eq!(hidden["hidden"], true, "{hidden}");
    assert_eq!(
        hidden["modified"].as_array().unwrap().last().unwrap()["message"],
        "marked as hidden"
    );
}

/// A version older than the head is refused (legacy's message), unless --ignore-newest-version: then the head is the
/// tag's parent (legacy turns it into --override-head) and the tag the new head.
#[test]
fn tagging_an_older_snap_needs_ignore_newest_version() {
    let (h, s1, _) = built_snaps();
    h.write("comp1/index.ts", "export const one: number = 11;\n");
    h.bit("snap comp1 --skip-auto-snap -m second-snap");
    h.bit("export");
    let head = remote_component(&h, "remote-scope/comp1")["head"]
        .as_str()
        .unwrap()
        .to_string();
    let scope = bare(&h, "tagger");
    let data = format!(r#"[{{"componentId":"remote-scope/comp1@{s1}"}}]"#);
    let (ok, out) = bitx(&h, &scope, &["_tag", &data]);
    assert!(
        !ok && out.contains("this version is older than the head")
            && out.contains("--ignore-newest-version"),
        "{out}"
    );
    let (ok, out) = bitx(
        &h,
        &scope,
        &["_tag", &data, "--ignore-newest-version", "--push"],
    );
    assert!(ok, "{out}");
    let t = remote_version(&h, "remote-scope/comp1", "0.0.1");
    assert_eq!(t["parents"], json!([head]));
    let c = remote_component(&h, "remote-scope/comp1");
    assert_eq!(c["head"], c["versions"]["0.0.1"]);
}

/// A snap that wasn't built (or `--rebuild`): the tag is built again; a failed build saves nothing (legacy's
/// throwOnError), `--partial` records it.
#[test]
fn an_unbuilt_snap_is_built_again() {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\n");
    h.bit("add comp1");
    h.bit("snap --skip-build -m first");
    h.bit("export");
    let s1 = remote_component(&h, "remote-scope/comp1")["head"]
        .as_str()
        .unwrap()
        .to_string();
    let scope = bare(&h, "tagger");
    let data = format!(r#"[{{"componentId":"remote-scope/comp1@{s1}"}}]"#);
    let (ok, out) = bitx(&h, &scope, &["_tag", &data, "--push"]);
    assert!(
        !ok && out.contains("can't build these components natively yet"),
        "{out}"
    );
    assert!(remote_component(&h, "remote-scope/comp1")["versions"]
        .get("0.0.1")
        .is_none());
    let (ok, out) = bitx(
        &h,
        &scope,
        &["_tag", &data, "--push", "--rebuild", "--partial"],
    );
    assert!(ok, "{out}");
    let t = remote_version(&h, "remote-scope/comp1", "0.0.1");
    assert_eq!(t["buildStatus"], "failed", "--partial");
    let pkg = ext(&t, "teambit.pipelines/builder")["data"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "package tar file")
        .cloned()
        .unwrap();
    assert!(
        pkg["files"][0]["relativePath"]
            .as_str()
            .unwrap()
            .ends_with("comp1-0.0.1.tgz"),
        "the tag's own package: {pkg}"
    );
    // an unbuilt snap isn't hidden
    assert!(remote_version(&h, "remote-scope/comp1", &s1)
        .get("hidden")
        .is_none_or(|x| x.is_null()));
}

/// A component that publishes to an external registry (its pkg config's `publishConfig`) is published when its built
/// snap is tagged: legacy's tag pipeline runs on the copied build (PackComponents, then PublishComponents' `npm
/// publish`), here against the case's loopback registry. The tag's package is the snap's repacked at the tag's version.
#[test]
fn tag_from_built_snaps_publishes_to_the_external_registry() {
    const CI: &str = "ci.remote";
    let h = Helper::with_remote(CI);
    let reg = h.npm_registry(&["@ci"]);
    let ws = h.read("workspace.jsonc");
    let registry = format!("{}/", reg.url);
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", &format!("\"teambit.workspace/variants\": {{ \"*\": {{ \"teambit.pkg/pkg\": {{ \"packageJson\": {{ \"publishConfig\": {{ \"scope\": \"@ci\", \"registry\": \"{registry}\" }} }} }} }} }},\n  \"teambit.workspace/workspace\": {{"), 1));
    h.write("comp1/index.ts", "export const one: number = 1;\n");
    h.bit("add comp1");
    h.bit("snap -m first-snap");
    h.bit("export");
    let remote = h.root.join(CI);
    let snap = cat(
        &h,
        &remote,
        &format!(
            "cat-object {} --scope {}",
            sha1("ci.remote/comp1"),
            remote.display()
        ),
    )["head"]
        .as_str()
        .unwrap()
        .to_string();
    let scope = h.root.join("tagger");
    fs::create_dir_all(&scope).unwrap();
    assert!(bitx(&h, &scope, &["init", "--bare", "tagger"]).0);
    let sj = scope.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&sj).unwrap()).unwrap();
    v["remotes"][CI] = Value::String(format!("file://{}", remote.display()));
    fs::write(&sj, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    let data = format!(r#"[{{"componentId":"ci.remote/comp1@{snap}"}}]"#);
    let (ok, out) = bitx(&h, &scope, &["_tag", &data, "--push"]);
    assert!(ok, "{out}");
    let packument = reg
        .packument("@ci/remote.comp1")
        .unwrap_or_else(|| panic!("@ci/remote.comp1 wasn't published:\n{out}"));
    assert!(packument["versions"]["0.0.1"].is_object(), "{packument}");
    assert_eq!(packument["dist-tags"]["latest"], "0.0.1", "{packument}");
    let comp = cat(
        &h,
        &remote,
        &format!("cat-component ci.remote/comp1 --scope {}", remote.display()),
    );
    let t = cat(
        &h,
        &remote,
        &format!(
            "cat-object {} --scope {}",
            comp["versions"]["0.0.1"].as_str().unwrap(),
            remote.display()
        ),
    );
    let b = &ext(&t, "teambit.pipelines/builder")["data"];
    let publish = b["pipeline"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["taskName"] == "PublishComponents")
        .unwrap_or_else(|| panic!("{}", b["pipeline"]));
    assert_eq!(publish["errors"], json!([]));
    let pkg = b["aspectsData"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["aspectId"] == "teambit.pkg/pkg")
        .unwrap();
    assert_eq!(
        pkg["data"]["publishedPackage"], "@ci/remote.comp1@0.0.1",
        "{pkg}"
    );
}
