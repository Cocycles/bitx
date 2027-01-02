//! The Versions `update-dependencies` and `_tag` record, and what `_merge-lane` changes (its JSON, the Components,
//! the squashed Versions, the lane and its history), against legacy's on the same fixture. Legacy's commands left
//! the public Bit repo (#9654, #9658), so `fixtures/legacy_from_scope.js` runs their removed code on the APIs a
//! released legacy Bit still ships (`BITX_LEGACY_BIT`: its install directory, e.g.
//! `~/.bvm/versions/2.2.164/bit-2.2.164`; skipped without it), without the build. Compared: every field, in order,
//! but the build's (`buildStatus`, the builder's data), the date, `bitVersion` (bitx's marker), the batch id (random)
//! and the new version's own hash in its edges.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

/// A released legacy Bit's install directory (`BITX_LEGACY_BIT`): its cases need one (`legacy-bit`, which CI's
/// runners list in BITX_E2E_SKIP_TOOLS: they have none).
fn legacy_bit() -> Option<PathBuf> {
    let dir = std::env::var_os("BITX_LEGACY_BIT").map(PathBuf::from).filter(|d| d.join("node_modules/@teambit/bit").is_dir());
    if common::require("legacy-bit", dir.is_some()) { dir } else { None }
}

fn bitx(h: &Helper, dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(bin()).current_dir(dir).args(args).env("HOME", h.root.join("home")).env("USERPROFILE", h.root.join("home")).env("LOCALAPPDATA", h.root.join("home").join("AppData").join("Local")).env("CI", "1").envs(toolchain_env()).output().unwrap();
    (out.status.success(), strip_ansi(&format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))))
}

fn legacy(h: &Helper, legacy: &Path, dir: &Path, args: &[&str]) -> Value {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/legacy_from_scope.js");
    let out = Command::new("node").arg(script).args(args).current_dir(dir).env("BITX_LEGACY_BIT", legacy).env("HOME", h.root.join("home")).env("CI", "1").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "legacy: {text}{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_str(text.lines().find_map(|l| l.strip_prefix("LEGACY-RESULT ")).unwrap()).unwrap()
}

fn json_of(h: &Helper, dir: &Path, args: &[&str]) -> Value {
    let (ok, out) = bitx(h, dir, args);
    assert!(ok, "bitx {args:?}: {out}");
    serde_json::from_str(&out[out.find(['[', '{']).unwrap()..]).unwrap()
}

fn bare(h: &Helper, name: &str) -> PathBuf {
    let dir = h.root.join(name);
    fs::create_dir_all(&dir).unwrap();
    assert!(bitx(h, &dir, &["init", "--bare", name]).0);
    let p = dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][R] = Value::String(format!("file://{}", h.root.join(R).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    dir
}

/// The Version of `id` at `version` (a tag, a hash, or `head`) in the scope `dir`, with its edges, normalized.
fn version(h: &Helper, dir: &Path, id: &str, version: &str) -> (Value, Value) {
    let d = dir.display().to_string();
    let comp = json_of(h, dir, &["cat-component", id, "--scope", &d]);
    let hash = if version == "head" { comp["head"].as_str().unwrap().to_string() } else { comp["versions"][version].as_str().map(String::from).unwrap_or_else(|| version.to_string()) };
    let mut v = json_of(h, dir, &["cat-object", &hash, "--scope", &d]);
    let mut edges = json_of(h, dir, &["cat-object", v["flattenedEdgesRef"].as_str().unwrap(), "--scope", &d]);
    for e in edges.as_array_mut().unwrap() {
        for end in ["source", "target"] {
            if e[end]["version"] == hash.as_str() {
                e[end]["version"] = json!("<self>");
            }
        }
    }
    let o = v.as_object_mut().unwrap();
    for k in ["flattenedEdgesRef", "buildStatus", "bitVersion"] {
        o.insert(k.into(), json!("<normalized>"));
    }
    if o.contains_key("batchId") {
        o.insert("batchId".into(), json!("<random>"));
    }
    v["log"]["date"] = json!("<now>");
    for e in v["extensions"].as_array_mut().unwrap() {
        if e["name"] == "teambit.pipelines/builder" {
            e["data"] = json!("<build>");
        }
    }
    (v, edges)
}

fn assert_same(ours: (Value, Value), theirs: (Value, Value)) {
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&ours.0), keys(&theirs.0), "the fields, in order");
    for k in keys(&ours.0) {
        assert_eq!(ours.0[&k], theirs.0[&k], "{k}");
    }
    assert_eq!(ours.1, theirs.1, "the flattened edges");
}

fn dependent_behind() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\n");
    h.write("comp2/index.ts", "import { one } from '@remote-scope/comp1';\nexport const two: number = one + 1;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("tag --skip-build -m first");
    h.bit("export");
    h.write("comp1/index.ts", "export const one: number = 10;\n");
    h.bit("tag comp1 --skip-build --skip-auto-tag -m second");
    h.bit("export");
    h
}

#[test]
fn update_dependencies_tag_records_legacys_version() {
    let Some(lb) = legacy_bit() else { return };
    let h = dependent_behind();
    let data = r#"[{"componentId":"remote-scope/comp2","dependencies":["remote-scope/comp1@^0.0.2"]}]"#;
    let (ours, theirs) = (bare(&h, "bitx-scope"), bare(&h, "legacy-scope"));
    let (ok, out) = bitx(&h, &ours, &["update-dependencies", data, "--tag", "--partial"]);
    assert!(ok, "{out}");
    legacy(&h, &lb, &theirs, &["update-dependencies", &theirs.display().to_string(), data, "--tag"]);
    assert_same(version(&h, &ours, "remote-scope/comp2", "0.0.2"), version(&h, &theirs, "remote-scope/comp2", "0.0.2"));
}

#[test]
fn update_dependencies_on_a_lane_records_legacys_version() {
    let Some(lb) = legacy_bit() else { return };
    let h = dependent_behind();
    h.bit("lane create dev");
    h.write("comp1/index.ts", "export const one: number = 100;\n");
    h.bit("snap comp1 --skip-build --skip-auto-snap -m on-the-lane");
    h.bit("export");
    let data = r#"[{"componentId":"remote-scope/comp2","dependencies":["remote-scope/comp1@^0.0.2"]}]"#;
    let (ours, theirs) = (bare(&h, "bitx-scope"), bare(&h, "legacy-scope"));
    let (ok, out) = bitx(&h, &ours, &["update-dependencies", data, "--lane", "remote-scope/dev", "--partial"]);
    assert!(ok, "{out}");
    legacy(&h, &lb, &theirs, &["update-dependencies", &theirs.display().to_string(), data, "--lane", "remote-scope/dev"]);
    let head = |dir: &Path| {
        let lane = json_of(&h, dir, &["cat-lane", "remote-scope/dev", "--scope", &dir.display().to_string()]);
        lane["components"].as_array().unwrap().iter().find(|c| c["id"]["name"] == "comp2").unwrap()["head"].as_str().unwrap().to_string()
    };
    let (hb, hl) = (head(&ours), head(&theirs));
    assert_same(version(&h, &ours, "remote-scope/comp2", &hb), version(&h, &theirs, "remote-scope/comp2", &hl));
}

#[test]
fn tag_from_scope_records_legacys_versions() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\n");
    h.write("comp2/index.ts", "import { one } from '@remote-scope/comp1';\nexport const two: number = one + 1;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("snap -m first-snap");
    h.bit("export");
    let ws = h.ws.clone();
    let head = |name: &str| json_of(&h, &ws, &["cat-component", &format!("{R}/{name}")])["head"].as_str().unwrap().to_string();
    let data = format!(r#"[{{"componentId":"remote-scope/comp1@{}","versionToTag":"2.0.0","message":"release one"}},{{"componentId":"remote-scope/comp2@{}","dependencies":["remote-scope/comp1@^1.0.0"]}}]"#, head("comp1"), head("comp2"));
    let (ours, theirs) = (bare(&h, "bitx-scope"), bare(&h, "legacy-scope"));
    let (ok, out) = bitx(&h, &ours, &["_tag", &data, "--increment", "minor"]);
    assert!(ok, "{out}");
    legacy(&h, &lb, &theirs, &["tag", &theirs.display().to_string(), &data, "minor"]);
    for (id, v) in [("remote-scope/comp1", "2.0.0"), ("remote-scope/comp2", "0.1.0")] {
        assert_same(version(&h, &ours, id, v), version(&h, &theirs, id, v));
    }
}

// `_merge-lane`: legacy's mergeFromScope (on MergeLanesMain.mergeLane) and bitx's, each in its own new bare scope
// against the same remote, without the push. Compared: the `--json` data, the Components (head, local state), the
// squashed Versions, the target lane and its LaneHistory entry - all but the dates and the history's random keys.

fn merge_bitx(h: &Helper, dir: &Path, args: &[&str]) -> Value {
    let mut all = vec!["_merge-lane"];
    all.extend_from_slice(args);
    all.push("--json");
    let out = Command::new(bin()).current_dir(dir).args(&all).env("HOME", h.root.join("home")).env("USERPROFILE", h.root.join("home")).env("CI", "1").envs(toolchain_env()).output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("bitx _merge-lane {args:?}: {e}\n{stdout}{}", String::from_utf8_lossy(&out.stderr)))
}

fn merge_legacy(h: &Helper, lb: &Path, dir: &Path, from: &str, to: &str, flags: &[&str]) -> Value {
    let mut args = vec!["merge-lane", dir.to_str().unwrap(), from, to];
    args.extend_from_slice(flags);
    legacy(h, lb, dir, &args)
}

/// An object of the scope `dir` with its dates (and a LaneHistory's random keys) normalized.
fn object_normalized(h: &Helper, dir: &Path, hash: &str) -> Value {
    let mut v = json_of(h, dir, &["cat-object", hash, "--scope", &dir.display().to_string()]);
    for m in v["modified"].as_array_mut().into_iter().flatten() {
        m["date"] = json!("<now>");
    }
    v
}

fn component_normalized(h: &Helper, dir: &Path, id: &str) -> Value {
    let mut c = json_of(h, dir, &["cat-component", id, "--scope", &dir.display().to_string()]);
    // (the scope list records where it was fetched from and when)
    c.as_object_mut().unwrap().remove("remotes");
    c
}

/// The entries of a lane's LaneHistory (sorted by message, the random keys and the dates dropped).
fn lane_history(h: &Helper, dir: &Path, lane: &str) -> Vec<Value> {
    let index: Value = serde_json::from_str(&fs::read_to_string(dir.join("index.json")).unwrap()).unwrap();
    let (scope, name) = lane.split_once('/').unwrap();
    let hash = index["lanes"].as_array().unwrap().iter().find(|l| l["id"]["scope"] == scope && l["id"]["name"] == name).unwrap()["hash"].as_str().unwrap().to_string();
    let hist = json_of(h, dir, &["cat-object", &sha1_smol::Sha1::from(format!("{hash}:LaneHistory")).digest().to_string(), "--scope", &dir.display().to_string()]);
    let mut entries: Vec<Value> = hist["history"].as_object().unwrap().values().cloned().collect();
    for e in entries.iter_mut() {
        e["log"]["date"] = json!("<now>");
    }
    entries.sort_by_key(|e| e["log"]["message"].as_str().unwrap_or_default().to_string());
    entries
}

fn lane_to_main_fixture() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "import { two } from '@remote-scope/comp2';\nexport const one: number = two + 1;\n");
    h.write("comp2/index.ts", "export const two: number = 2;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("tag comp2 --skip-build -m first-tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified --skip-build -m first-snap");
    h.bit("snap --unmodified --skip-build -m second-snap");
    h.bit("export");
    h
}

#[test]
fn merge_lane_to_main_records_legacys_objects() {
    let Some(lb) = legacy_bit() else { return };
    let h = lane_to_main_fixture();
    let (ours, theirs) = (bare(&h, "bitx-scope"), bare(&h, "legacy-scope"));
    let o = merge_bitx(&h, &ours, &[&format!("{R}/dev")]);
    let t = merge_legacy(&h, &lb, &theirs, &format!("{R}/dev"), "main", &[]);
    assert_eq!(o, t, "the --json data");
    for id in ["remote-scope/comp1", "remote-scope/comp2"] {
        let (co, ct) = (component_normalized(&h, &ours, id), component_normalized(&h, &theirs, id));
        assert_eq!(co["head"], ct["head"], "{id} head");
        assert_eq!(co["state"], ct["state"], "{id} local state");
        let head = co["head"].as_str().unwrap();
        let (vo, vt) = (object_normalized(&h, &ours, head), object_normalized(&h, &theirs, head));
        assert_eq!(vo.as_object().unwrap().keys().collect::<Vec<_>>(), vt.as_object().unwrap().keys().collect::<Vec<_>>(), "{id}'s squashed Version: the fields, in order");
        assert_eq!(vo, vt, "{id}'s squashed Version");
    }
}

#[test]
fn merge_lane_to_main_with_a_title_records_legacys_message() {
    let Some(lb) = legacy_bit() else { return };
    let h = lane_to_main_fixture();
    let (ours, theirs) = (bare(&h, "bitx-scope"), bare(&h, "legacy-scope"));
    let (ok, out) = bitx(&h, &ours, &["_merge-lane", &format!("{R}/dev"), "--title", "the CR title"]);
    assert!(ok, "{out}");
    merge_legacy(&h, &lb, &theirs, &format!("{R}/dev"), "main", &["--title", "the CR title"]);
    let head = component_normalized(&h, &ours, "remote-scope/comp2")["head"].as_str().unwrap().to_string();
    assert_eq!(object_normalized(&h, &ours, &head), object_normalized(&h, &theirs, &head));
}

#[test]
fn merge_lane_partial_and_errors_match_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = lane_to_main_fixture();
    for (i, flags) in [vec!["--pattern", "remote-scope/comp2"], vec!["--pattern", "remote-scope/comp1"], vec!["--pattern", "remote-scope/comp1", "--include-deps"], vec!["--pattern", "nothing/here"], vec!["--no-squash"]].into_iter().enumerate() {
        let (ours, theirs) = (bare(&h, &format!("bitx-scope-{i}")), bare(&h, &format!("legacy-scope-{i}")));
        let mut args = vec![format!("{R}/dev")];
        args.extend(flags.iter().map(|f| f.to_string()));
        let args: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let o = merge_bitx(&h, &ours, &args);
        let t = merge_legacy(&h, &lb, &theirs, &format!("{R}/dev"), "main", &flags);
        assert_eq!(o, t, "{flags:?}");
    }
}

#[test]
fn merge_main_to_lane_records_legacys_lane_and_history() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\n");
    h.write("comp2/index.ts", "export const two: number = 2;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap comp1 --unmodified --skip-build");
    h.bit("export");
    h.bit("switch main -x");
    h.bit(&format!("lane merge {R}/dev -x"));
    h.bit("tag --unmodified --skip-build");
    h.bit("export");
    let (ours, theirs) = (bare(&h, "bitx-scope"), bare(&h, "legacy-scope"));
    let o = merge_bitx(&h, &ours, &["main", &format!("{R}/dev")]);
    let t = merge_legacy(&h, &lb, &theirs, "main", &format!("{R}/dev"), &[]);
    assert_eq!(o, t, "the --json data");
    let lane = |dir: &Path| json_of(&h, dir, &["cat-lane", "remote-scope/dev", "--scope", &dir.display().to_string()]);
    assert_eq!(lane(&ours), lane(&theirs), "the lane object");
    // (each bare scope's own name is in the message: `merge from "<scope>/main"`)
    let norm = |mut v: Vec<Value>, name: &str| {
        for e in v.iter_mut() {
            if let Some(m) = e["log"]["message"].as_str() {
                e["log"]["message"] = json!(m.replace(name, "<bare>"));
            }
        }
        v
    };
    assert_eq!(norm(lane_history(&h, &ours, "remote-scope/dev"), "bitx-scope"), norm(lane_history(&h, &theirs, "remote-scope/dev"), "legacy-scope"), "the LaneHistory");
}

#[test]
fn merge_main_to_lane_conflicts_match_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\n");
    h.bit("add comp1");
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.ts", "export const one: number = 10;\n");
    h.bit("snap --skip-build");
    h.bit("export");
    h.bit("switch main -x");
    h.write("comp1/index.ts", "export const one: number = 100;\n");
    h.bit("tag --skip-build");
    h.bit("export");
    let (ours, theirs) = (bare(&h, "bitx-scope"), bare(&h, "legacy-scope"));
    let o = merge_bitx(&h, &ours, &["main", &format!("{R}/dev")]);
    let t = merge_legacy(&h, &lb, &theirs, "main", &format!("{R}/dev"), &[]);
    assert_eq!(o, t, "the --json data");
}

#[test]
fn merge_lane_not_up_to_date_matches_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = lane_to_main_fixture();
    h.bit("switch main -x");
    h.bit("snap comp2 --unmodified --skip-build");
    h.bit("export");
    let (ours, theirs) = (bare(&h, "bitx-scope"), bare(&h, "legacy-scope"));
    let o = merge_bitx(&h, &ours, &[&format!("{R}/dev")]);
    let t = merge_legacy(&h, &lb, &theirs, &format!("{R}/dev"), "main", &[]);
    assert_eq!(o, t);
}

// `_merge-lane main <lane>` with diverged components and no conflicts: legacy's merge snaps (snapFromScope with the
// merged config and dependencies) and the lane's components snapped along. The new versions' hashes are random: each
// side's are replaced by a name before comparing (in the JSON, the lane, the Versions and their edges).

/// The lane `remote-scope/dev` of the scope `dir` after a merge: (the lane, each component's head Version with its
/// edges, normalized, by name, the history entries) with the new versions' hashes named `<new:name>`.
fn merged_lane(h: &Helper, dir: &Path, before: &Value, out: &Value) -> (Value, Value, Vec<Value>, Value) {
    let d = dir.display().to_string();
    let lane = json_of(h, dir, &["cat-lane", "remote-scope/dev", "--scope", &d]);
    let old: Vec<String> = before["components"].as_array().unwrap().iter().map(|c| c["head"].as_str().unwrap().to_string()).collect();
    let mut names: Vec<(String, String)> = Vec::new();
    let mut versions = serde_json::Map::new();
    for c in lane["components"].as_array().unwrap() {
        let (name, head) = (c["id"]["name"].as_str().unwrap().to_string(), c["head"].as_str().unwrap().to_string());
        if !old.contains(&head) {
            names.push((head.clone(), format!("<new:{name}>")));
        }
        let mut v = object_normalized(h, dir, &head);
        let edges = v["flattenedEdgesRef"].as_str().map(|r| json_of(h, dir, &["cat-object", r, "--scope", &d])).unwrap_or(Value::Null);
        let o = v.as_object_mut().unwrap();
        for k in ["flattenedEdgesRef", "bitVersion", "batchId"] {
            if o.contains_key(k) {
                o.insert(k.into(), json!("<normalized>"));
            }
        }
        v["log"]["date"] = json!("<now>");
        if v["origin"]["lane"].is_object() {
            v["origin"]["lane"]["hash"] = json!("<lane>");
        }
        versions.insert(name, json!({ "version": v, "edges": edges }));
    }
    let rename = |v: Value| -> Value {
        let mut s = serde_json::to_string(&v).unwrap();
        for (hash, name) in &names {
            s = s.replace(hash, name);
        }
        serde_json::from_str(&s).unwrap()
    };
    let mut lane = lane;
    lane["log"] = json!("<normalized>");
    let hist: Vec<Value> = lane_history(h, dir, "remote-scope/dev").into_iter().map(&rename).collect();
    (rename(lane), rename(Value::Object(versions)), hist, rename(out.clone()))
}

fn diverged_parity(h: &Helper, lb: &Path) {
    let (ours, theirs) = (bare(h, "bitx-scope"), bare(h, "legacy-scope"));
    let before = json_of(h, &h.root.join(R), &["cat-lane", "remote-scope/dev", "--scope", &h.root.join(R).display().to_string()]);
    let o = merge_bitx(h, &ours, &["main", "remote-scope/dev"]);
    let t = merge_legacy(h, lb, &theirs, "main", "remote-scope/dev", &[]);
    assert!(!o["snappedIds"].as_array().unwrap().is_empty(), "{o}");
    let (lo, vo, ho, oo) = merged_lane(h, &ours, &before, &o);
    let (lt, vt, ht, ot) = merged_lane(h, &theirs, &before, &t);
    assert_eq!(oo, ot, "the --json data");
    assert_eq!(lo, lt, "the lane");
    for (name, ov) in vo.as_object().unwrap() {
        let tv = &vt[name];
        let keys = |v: &Value| v["version"].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(ov), keys(tv), "{name}: the fields, in order");
        assert_eq!(ov["version"], tv["version"], "{name}'s Version");
        assert_eq!(ov["edges"], tv["edges"], "{name}'s flattened edges");
    }
    let norm = |mut v: Vec<Value>, name: &str| {
        for e in v.iter_mut() {
            if let Some(m) = e["log"]["message"].as_str() {
                e["log"]["message"] = json!(m.replace(name, "<bare>"));
            }
        }
        v
    };
    assert_eq!(norm(ho, "bitx-scope"), norm(ht, "legacy-scope"), "the LaneHistory");
}

fn two_comps(h: &Helper) {
    h.write("comp1/index.ts", "import { two } from '@remote-scope/comp2';\nexport const one: number = two + 1;\n");
    h.write("comp2/index.ts", "export const two: number = 2;\n");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("link");
}

#[test]
fn merge_main_to_lane_diverged_dependencies_match_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    two_comps(&h);
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap comp1 --unmodified --skip-build -m on-lane");
    h.bit("export");
    h.bit("switch main -x");
    h.bit("tag --unmodified --skip-build -m second-tag-on-main");
    h.bit("export");
    diverged_parity(&h, &lb);
}

#[test]
fn merge_main_to_lane_diverged_files_match_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base';\n");
    h.bit("add comp1");
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.ts", "export const one: number = 1; // on-lane\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base';\n");
    h.bit("snap --skip-build -m on-lane");
    h.bit("export");
    h.bit("switch main -x");
    h.write("comp1/index.ts", "export const one: number = 1;\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base'; // on-main\n");
    h.bit("tag --skip-build -m on-main");
    h.bit("export");
    diverged_parity(&h, &lb);
}

#[test]
fn merge_main_to_lane_diverged_new_dependency_matches_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\n");
    h.bit("add comp1");
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap comp1 --unmodified --skip-build -m on-lane");
    h.bit("export");
    h.bit("switch main -x");
    h.write("comp3/index.ts", "export const three: number = 3;\n");
    h.bit("add comp3");
    h.write("comp1/index.ts", "import { three } from '@remote-scope/comp3';\nexport const one: number = three - 2;\n");
    h.bit("link");
    h.bit("tag --skip-build -m new-dep-on-main");
    h.bit("export");
    diverged_parity(&h, &lb);
}

#[test]
fn merge_main_to_lane_diverged_snaps_the_lane_dependents_as_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "import { two } from '@remote-scope/comp2';\nexport const one: number = two - 1;\n");
    h.write("comp2/index.ts", "import { three } from '@remote-scope/comp3';\nexport const two: number = three - 1;\n");
    h.write("comp3/index.ts", "export const three: number = 3;\n");
    for c in ["comp1", "comp2", "comp3"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("link");
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified --skip-build -m on-lane");
    h.bit("export");
    h.bit("switch main -x");
    h.write("comp3/index.ts", "export const three: number = 3; // on-main\n");
    h.bit("tag comp3 --skip-build --skip-auto-tag -m comp3-on-main");
    h.bit("export");
    diverged_parity(&h, &lb);
}

// Bit Cloud's change-request merge (`_merge-lane <lane> --json [--pattern] [--push]`, into main) on more lane shapes:
// each side in its own new bare scope against its own copy of the remote (`--push` changes it), compared: the `--json`
// data, then each component's Component and head Version in the bare scope and, pushed, on the remote.

/// A copy of the remote `R` as it is now, at `name` in the case directory.
fn remote_copy(h: &Helper, name: &str) -> PathBuf {
    let dst = h.root.join(name);
    let _ = fs::remove_dir_all(&dst);
    assert!(Command::new(posix_tool("cp")).arg("-a").arg(h.root.join(R)).arg(&dst).status().unwrap().success());
    dst
}

/// A new bare scope `name` whose remote `R` is the scope directory `remote`.
fn bare_on(h: &Helper, name: &str, remote: &Path) -> PathBuf {
    let dir = bare(h, name);
    let p = dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][R] = Value::String(format!("file://{}", remote.display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    dir
}

/// The ids `scope/name` of the remote lane `dev`: its components, then its updateDependents.
fn remote_lane_ids(h: &Helper) -> Vec<String> {
    let remote = h.root.join(R);
    let lane = json_of(h, &remote, &["cat-lane", "remote-scope/dev", "--scope", &remote.display().to_string()]);
    let mut ids: Vec<String> = lane["components"].as_array().into_iter().flatten().map(|c| format!("{}/{}", c["id"]["scope"].as_str().unwrap(), c["id"]["name"].as_str().unwrap())).collect();
    ids.extend(lane["updateDependents"].as_array().into_iter().flatten().filter_map(|u| u.as_str()).map(|u| u.split('@').next().unwrap().to_string()));
    ids
}

/// The Component `id` and its head Version in the scope `dir` (none: the scope doesn't have it).
fn comp_and_head(h: &Helper, dir: &Path, id: &str) -> Option<(Value, Value)> {
    let (ok, out) = bitx(h, dir, &["cat-component", id, "--scope", &dir.display().to_string()]);
    if !ok || !out.trim_start().starts_with('{') {
        return None;
    }
    let mut c: Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
    c.as_object_mut().unwrap().remove("remotes");
    let head = c["head"].as_str().map(String::from);
    let v = head.map(|hh| object_normalized(h, dir, &hh)).unwrap_or(Value::Null);
    Some((c, v))
}

/// `unchanged_too`: the head Versions the merge didn't change compared too (the remotes: what the export left there).
fn assert_scopes_same(h: &Helper, ours: &Path, theirs: &Path, ids: &[String], what: &str, unchanged_too: bool) {
    for id in ids {
        let (o, t) = (comp_and_head(h, ours, id), comp_and_head(h, theirs, id));
        let (Some((co, vo)), Some((ct, vt))) = (o.clone(), t.clone()) else {
            assert_eq!(o.is_some(), t.is_some(), "{what}: whether {id} is there");
            continue;
        };
        assert_eq!(co, ct, "{what}: {id}'s Component");
        // (a Version the merge didn't change: legacy keeps the one it fetched in its own format, bitx as fetched)
        let (mut vo, mut vt) = (vo, vt);
        if vo.get("squashed").is_none() && vt.get("squashed").is_none() {
            if !unchanged_too {
                continue;
            }
            // (legacy's export writes the Version again as it serializes one: a component dependency without the
            // package name bitx records - the fixtures' Versions are bitx's)
            for v in [&mut vo, &mut vt] {
                for k in ["dependencies", "devDependencies"] {
                    for d in v[k].as_array_mut().into_iter().flatten() {
                        d.as_object_mut().unwrap().remove("packageName");
                    }
                }
            }
        }
        if vo.is_object() {
            assert_eq!(vo.as_object().unwrap().keys().collect::<Vec<_>>(), vt.as_object().unwrap().keys().collect::<Vec<_>>(), "{what}: {id}'s head Version, the fields in order");
        }
        assert_eq!(vo, vt, "{what}: {id}'s head Version");
    }
}

/// The `--json` data with `exportResult.newIdsOnRemote` sorted: legacy lists them in the order its remotes answered
/// (Bit Cloud reads `mergedNow`, `mergedPreviously` and `exportedIds`).
fn sorted_remote_ids(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(ids) = v["exportResult"]["newIdsOnRemote"].as_array_mut() {
        ids.sort_by_key(|i| i.as_str().unwrap_or_default().to_string());
    }
    v
}

/// `_merge-lane remote-scope/dev <flags>` into main by bitx and by legacy (`push`: `--push`, each to its own copy of
/// the remote), compared; the two JSON outputs returned.
fn ripple_merge_parity(h: &Helper, lb: &Path, tag: &str, flags: &[&str], push: bool) -> (Value, Value) {
    let ids = remote_lane_ids(h);
    let (ro, rt) = if push { (remote_copy(h, &format!("{tag}-remote-bitx")), remote_copy(h, &format!("{tag}-remote-legacy"))) } else { (h.root.join(R), h.root.join(R)) };
    let (ours, theirs) = (bare_on(h, &format!("{tag}-bitx"), &ro), bare_on(h, &format!("{tag}-legacy"), &rt));
    let lane = format!("{R}/dev");
    let mut args: Vec<&str> = vec![&lane];
    args.extend_from_slice(flags);
    let mut lflags: Vec<&str> = flags.to_vec();
    if push {
        args.push("--push");
        lflags.push("--push");
    }
    let o = merge_bitx(h, &ours, &args);
    let t = merge_legacy(h, lb, &theirs, &lane, "main", &lflags);
    assert_eq!(sorted_remote_ids(&o), sorted_remote_ids(&t), "{tag}: the --json data");
    // (refused: nothing to compare but the remote - legacy rewrites the Versions it fetched in its own format)
    if o.get("code").is_none() {
        assert_scopes_same(h, &ours, &theirs, &ids, &format!("{tag}: the bare scope"), false);
    }
    if push {
        assert_scopes_same(h, &ro, &rt, &ids, &format!("{tag}: the remote"), true);
    }
    (o, t)
}

fn comps(h: &Helper, n: usize) {
    for i in 1..=n {
        h.write(&format!("comp{i}/index.ts"), &format!("export const v{i}: number = {i};\n"));
        h.bit(&format!("add comp{i}"));
    }
}

#[test]
fn ripple_merge_clean_fast_forward_and_export_match_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = lane_to_main_fixture();
    let (o, _) = ripple_merge_parity(&h, &lb, "ff", &[], true);
    assert_eq!(o["exportedIds"].as_array().unwrap().len(), 2, "{o}");
    ripple_merge_parity(&h, &lb, "ff-no-squash", &["--no-squash"], true);
}

#[test]
fn ripple_merge_main_moved_elsewhere_matches_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    comps(&h, 3);
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.ts", "export const v1: number = 10;\n");
    h.bit("snap comp1 --skip-build -m on-lane");
    h.bit("export");
    h.bit("switch main -x");
    // main moves on a component the lane doesn't have
    h.write("comp3/index.ts", "export const v3: number = 30;\n");
    h.bit("tag comp3 --skip-build -m on-main");
    h.bit("export");
    ripple_merge_parity(&h, &lb, "moved", &[], true);
}

#[test]
fn ripple_merge_lane_that_merged_main_matches_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    h.write("comp1/index.ts", "export const one: number = 1;\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base';\n");
    h.bit("add comp1");
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.ts", "export const one: number = 1; // on-lane\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base';\n");
    h.bit("snap --skip-build -m on-lane");
    h.bit("export");
    h.bit("switch main -x");
    h.write("comp1/index.ts", "export const one: number = 1;\nexport const a = 1;\nexport const b = 2;\nexport const c = 3;\nexport const extra = 'base'; // on-main\n");
    h.bit("tag --skip-build -m on-main");
    h.bit("export");
    // Bit Cloud's "update from main" first: a merge snap on the lane, both heads its parents
    let up = bare(&h, "update-from-main");
    let out = merge_bitx(&h, &up, &["main", &format!("{R}/dev"), "--push"]);
    assert_eq!(out["snappedIds"].as_array().unwrap().len(), 1, "{out}");
    ripple_merge_parity(&h, &lb, "merged-main", &[], true);
}

#[test]
fn ripple_merge_new_components_on_the_lane_match_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    comps(&h, 1);
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp2/index.ts", "import { v1 } from '@remote-scope/comp1';\nexport const v2: number = v1 + 1;\n");
    h.write("comp3/index.ts", "export const v3: number = 3;\n");
    h.bit("add comp2");
    h.bit("add comp3");
    h.bit("link");
    h.bit("snap --skip-build -m new-on-lane");
    h.bit("snap --unmodified --skip-build -m second-on-lane");
    h.bit("export");
    ripple_merge_parity(&h, &lb, "new", &[], true);
}

#[test]
fn ripple_merge_deleted_components_on_the_lane_match_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    comps(&h, 3);
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified --skip-build -m on-lane");
    h.bit("export");
    h.bit("delete comp2 --lane --silent");
    h.bit("delete comp3 --update-main --silent");
    h.bit("snap --skip-build -m deleted-on-lane");
    h.bit("export");
    ripple_merge_parity(&h, &lb, "deleted", &[], true);
}

#[test]
fn ripple_merge_some_components_changed_match_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    comps(&h, 4);
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp2/index.ts", "export const v2: number = 20;\n");
    h.write("comp4/index.ts", "export const v4: number = 40;\n");
    h.bit("snap --skip-build -m some-changed");
    h.bit("export");
    ripple_merge_parity(&h, &lb, "some", &[], true);
    ripple_merge_parity(&h, &lb, "some-pattern", &["--pattern", "remote-scope/comp4"], true);
}

/// zlib (RFC 1950) around stored deflate blocks (what bitx inflates when it reads an object).
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = if data.is_empty() { vec![&[][..]] } else { data.chunks(65535).collect() };
    for (i, c) in chunks.iter().enumerate() {
        out.push(u8::from(i + 1 == chunks.len()));
        let len = c.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for x in data {
        a = (a + u32::from(*x)) % 65521;
        b = (b + a) % 65521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

/// The remote lane `dev` with `names` moved from its components to its updateDependents (as Ripple's "snap updates"
/// leaves the dependents it cascaded onto a lane).
fn hide_on_remote_lane(h: &Helper, names: &[&str]) {
    let remote = h.root.join(R);
    let idx: Value = serde_json::from_str(&fs::read_to_string(remote.join("index.json")).unwrap()).unwrap();
    let hash = idx["lanes"].as_array().unwrap().iter().find(|l| l["id"]["name"] == "dev").unwrap()["hash"].as_str().unwrap().to_string();
    let (_, raw) = bitx(h, &remote, &["cat-object", &hash, "--scope", &remote.display().to_string(), "--raw"]);
    let mut lane: Value = serde_json::from_str(&raw[raw.find('{').unwrap()..]).unwrap();
    let mut uds: Vec<Value> = lane["updateDependents"].as_array().cloned().unwrap_or_default();
    let mut keep = Vec::new();
    for c in lane["components"].as_array().cloned().unwrap_or_default() {
        if names.contains(&c["id"]["name"].as_str().unwrap()) {
            uds.push(json!(format!("{}/{}@{}", c["id"]["scope"].as_str().unwrap(), c["id"]["name"].as_str().unwrap(), c["head"].as_str().unwrap())));
        } else {
            keep.push(c);
        }
    }
    lane["components"] = Value::Array(keep);
    lane["updateDependents"] = Value::Array(uds);
    let body = serde_json::to_string(&lane).unwrap();
    let mut plain = format!("Lane {hash} {}\0", body.encode_utf16().count()).into_bytes();
    plain.extend_from_slice(body.as_bytes());
    fs::write(remote.join("objects").join(&hash[..2]).join(&hash[2..]), zlib_stored(&plain)).unwrap();
}

#[test]
fn ripple_merge_lane_with_update_dependents_matches_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    two_comps(&h);
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp2/index.ts", "export const two: number = 20;\n");
    // comp1 (a dependent of comp2) is auto-snapped along, then made a hidden updateDependent
    h.bit("snap --skip-build -m on-lane");
    h.bit("export");
    hide_on_remote_lane(&h, &["comp1"]);
    let (o, _) = ripple_merge_parity(&h, &lb, "uds", &[], true);
    assert_eq!(o["mergedNow"].as_array().unwrap().len(), 2, "the updateDependent is merged too: {o}");
}

#[test]
fn ripple_merge_deps_only_behind_is_refused_as_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = Helper::with_remote(R);
    two_comps(&h);
    h.bit("tag --skip-build");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp1/index.ts", "import { two } from '@remote-scope/comp2';\nexport const one: number = two + 100;\n");
    h.bit("snap comp1 --skip-build -m on-lane");
    h.bit("export");
    h.bit("switch main -x");
    // comp2 changes on main: comp1 is auto-tagged there, a dependency-version-only change
    h.write("comp2/index.ts", "export const two: number = 22;\n");
    h.bit("tag --skip-build -m on-main");
    h.bit("export");
    let (o, _) = ripple_merge_parity(&h, &lb, "deps-only", &[], true);
    assert_eq!(o["code"], 1, "{o}");
    assert!(o["error"].as_str().unwrap().contains("not up-to-date"), "{o}");
}

#[test]
fn ripple_merge_again_from_a_new_scope_matches_legacy() {
    let Some(lb) = legacy_bit() else { return };
    let h = lane_to_main_fixture();
    let ids = remote_lane_ids(&h);
    let lane = format!("{R}/dev");
    let (ro, rt) = (remote_copy(&h, "rerun-remote-bitx"), remote_copy(&h, "rerun-remote-legacy"));
    // a merge pushed, then again from a new scope (Bit Cloud retrying a merge, each in a new capsule): everything
    // merged previously, nothing exported
    let (o1, t1) = (bare_on(&h, "rerun-bitx-1", &ro), bare_on(&h, "rerun-legacy-1", &rt));
    let o = merge_bitx(&h, &o1, &[&lane, "--push"]);
    let t = merge_legacy(&h, &lb, &t1, &lane, "main", &["--push"]);
    assert_eq!(sorted_remote_ids(&o), sorted_remote_ids(&t), "the merge");
    let (o2, t2) = (bare_on(&h, "rerun-bitx-2", &ro), bare_on(&h, "rerun-legacy-2", &rt));
    let o = merge_bitx(&h, &o2, &[&lane, "--push"]);
    let t = merge_legacy(&h, &lb, &t2, &lane, "main", &["--push"]);
    assert_eq!(sorted_remote_ids(&o), sorted_remote_ids(&t), "merged again from a new scope");
    assert_eq!(o["mergedPreviously"].as_array().unwrap().len(), 2, "{o}");
    assert_scopes_same(&h, &ro, &rt, &ids, "the remote after merging again", true);
}

/// A merge stopped after it changed the bare scope but before its export, then run again in that scope with --push:
/// the components are "merged previously" there. Legacy exports nothing and reports success (the remote never gets
/// the merge); bitx exports the versions the earlier run left local. Everything else as legacy.
#[test]
fn ripple_merge_rerun_in_the_scope_of_an_unexported_merge_exports_it() {
    let Some(lb) = legacy_bit() else { return };
    let h = lane_to_main_fixture();
    let lane = format!("{R}/dev");
    let (ro, rt) = (remote_copy(&h, "stopped-remote-bitx"), remote_copy(&h, "stopped-remote-legacy"));
    let (ours, theirs) = (bare_on(&h, "stopped-bitx", &ro), bare_on(&h, "stopped-legacy", &rt));
    assert_eq!(merge_bitx(&h, &ours, &[&lane]), merge_legacy(&h, &lb, &theirs, &lane, "main", &[]));
    let o = merge_bitx(&h, &ours, &[&lane, "--push"]);
    let t = merge_legacy(&h, &lb, &theirs, &lane, "main", &["--push"]);
    let without_export = |v: &Value| {
        let mut v = v.clone();
        v.as_object_mut().unwrap().remove("exportResult");
        v.as_object_mut().unwrap().remove("exportedIds");
        v
    };
    assert_eq!(without_export(&o), without_export(&t), "the merge status");
    assert_eq!(o["mergedPreviously"].as_array().unwrap().len(), 2, "{o}");
    assert_eq!(t["exportedIds"], json!([]), "legacy exports nothing: {t}");
    assert_eq!(strs_of(&o["exportedIds"]), [format!("{R}/comp1"), format!("{R}/comp2")], "{o}");
    let head_on = |dir: &Path, id: &str| comp_and_head(&h, dir, id).and_then(|(c, _)| c["head"].as_str().map(String::from));
    let lane_heads = json_of(&h, &h.root.join(R), &["cat-lane", &lane, "--scope", &h.root.join(R).display().to_string()]);
    for c in lane_heads["components"].as_array().unwrap() {
        let id = format!("{R}/{}", c["id"]["name"].as_str().unwrap());
        assert_eq!(head_on(&ro, &id).as_deref(), c["head"].as_str(), "{id} merged on bitx's remote");
        assert_ne!(head_on(&rt, &id).as_deref(), c["head"].as_str(), "{id} not on legacy's remote");
    }
    // exported: run again there, nothing left to export
    let o = merge_bitx(&h, &ours, &[&lane, "--push"]);
    assert_eq!(o["exportedIds"], json!([]), "{o}");
}

fn strs_of(v: &Value) -> Vec<String> {
    let mut s: Vec<String> = v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
    s.sort();
    s
}
