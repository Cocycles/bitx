//! `bit doctor` (e2e/doctor/doctor-infra.e2e.ts and e2e/doctor/doctor-git-exec.e2e.ts).
//!
//! Translation notes:
//! - `helper.command.doctor({ j: '' })` = `bit doctor --json`, `doctorOne(name, …)` = `bit doctor "<name>" …`,
//!   `doctorList` = `bit doctor --list`.
//! - tar entries are listed with the system's `tar -tf` (legacy's tar-stream).
//! - `helper.config.setGitPath(dir)` = `bit config set git_path <dir>` (the case's private HOME, so there is nothing to
//!   restore).
//! - `helper.command.getHead('comp1')`: the `head` of `cat-component <id>`; `helper.fs.deleteRemoteObject` deletes the
//!   object's file from the file:// remote.
//! - bitx's diagnoses: legacy's minus the npm/yarn executable checks and "validate bit version" (see bit-core's
//!   doctor.rs); the format assertions hold for every result.
//! - "validate scope objects" in a workspace also checks each workspace component's .bitmap version and every
//!   unexported version (legacy checks only the components named after the scope, which in a workspace is the local
//!   scope's own name, so none).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

fn tar_entries(path: &std::path::Path) -> Vec<String> {
    let out = std::process::Command::new("tar")
        .arg("-tf")
        .arg(path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "tar -tf {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim_start_matches("./").to_string())
        .collect()
}

/// legacy `_validateCheckResultFormat`
fn is_check_result(r: &Value) -> bool {
    let m = &r["diagnosisMetaData"];
    m["category"].is_string()
        && m["name"].is_string()
        && m["description"].is_string()
        && r["bareResult"]["valid"].is_boolean()
        && r["formattedSymptoms"].is_string()
        && r["formattedManualTreat"].is_string()
}

/// bit doctor infra › run all diagnoses › should return all the fields for each check
#[test]
fn every_result_has_all_the_fields() {
    let h = Helper::new();
    let v = h.json("doctor");
    let results = v["examineResults"]
        .as_array()
        .expect("examineResults is an array");
    assert!(!results.is_empty());
    for r in results {
        assert!(is_check_result(r), "{r}");
    }
}

/// bit doctor infra › run all diagnoses › save results as tar file › with default file name › should print the output
/// file name; should create a non empty tar file in the file system
#[test]
fn save_with_the_default_file_name() {
    let h = Helper::new();
    let out = h.bit("doctor --save");
    assert!(
        out.contains("File written to doctor-results-") && out.contains(".tar"),
        "{out}"
    );
    let v = h.json("doctor --save");
    let file = h.path(v["savedFilePath"].as_str().unwrap());
    assert!(file.metadata().unwrap().len() > 0, "{}", file.display());
}

/// bit doctor infra › run all diagnoses › save results as tar file › with provided file name › should print the
/// output file name with tar extension; should create a non empty tar file in the file system
#[test]
fn save_with_a_file_name() {
    let h = Helper::new();
    let out = h.bit("doctor --save doc-file");
    assert!(out.contains("File written to doc-file.tar"), "{out}");
    assert!(h.path("doc-file.tar").metadata().unwrap().len() > 0);
    let entries = tar_entries(&h.path("doc-file.tar"));
    for e in ["env-meta.json", "doc-results.json", ".bitmap"] {
        assert!(entries.iter().any(|x| x == e), "{e} not in {entries:?}");
    }
}

/// (bitx) the archive carries bitx's own log, with the error of a command that failed before it
#[test]
fn archive_includes_bitx_log_with_a_failed_commands_error() {
    let h = Helper::new();
    h.fails("doctor non-existing-diagnosis");
    h.bit("doctor --save doc-file");
    let entries = tar_entries(&h.path("doc-file.tar"));
    assert!(entries.iter().any(|e| e == "bitx.log"), "{entries:?}");
    let out = std::process::Command::new("tar")
        .arg("-xOf")
        .arg(h.path("doc-file.tar"))
        .arg("bitx.log")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(
        log.contains("error: diagnosis non-existing-diagnosis not found"),
        "{log}"
    );
}

/// bit doctor infra › run one diagnosis › should show error when the diagnosis not exist
#[test]
fn an_unknown_diagnosis() {
    let h = Helper::new();
    let out = h.fails("doctor non-existing-diagnosis --json");
    assert!(
        out.contains("diagnosis non-existing-diagnosis not found"),
        "{out}"
    );
}

fn archive_excluding_local_scope() -> (Helper, Vec<String>) {
    let h = Helper::new();
    h.populate(1);
    h.bit("tag");
    let archive = h.path("doctor-archive");
    // from a nested directory (legacy's bug: the workspace root became an absolute path)
    let out = std::process::Command::new(bin())
        .current_dir(h.path("comp1"))
        .args(["doctor", "--archive"])
        .arg(&archive)
        .arg("--exclude-local-scope")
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
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let entries = tar_entries(&h.path("doctor-archive.tar"));
    (h, entries)
}

/// bit doctor infra › archive with --exclude-local-scope flag › should exclude .bit/objects, .bit/cache, .bit/tmp
/// contents; should include .bit/scope.json
#[test]
fn archive_excludes_the_local_scope_objects() {
    let (_h, entries) = archive_excluding_local_scope();
    for dir in [".bit/objects/", ".bit/cache/", ".bit/tmp/"] {
        assert!(
            !entries.iter().any(|e| e.contains(dir)),
            "{dir} in {entries:?}"
        );
    }
    assert_eq!(
        entries
            .iter()
            .filter(|e| e.contains(".bit/scope.json"))
            .count(),
        1,
        "{entries:?}"
    );
}

/// bit doctor infra › archive with --exclude-local-scope flag › should include .bit/command-history
#[test]
#[ignore = "bitx differs: bitx keeps no .bit/command-history (legacy's command history file)"]
fn archive_includes_the_command_history() {
    let (_h, entries) = archive_excluding_local_scope();
    assert!(
        entries.iter().any(|e| e.contains(".bit/command-history")),
        "{entries:?}"
    );
}

/// bit doctor infra › archive should exclude previously created doctor-results archives
#[test]
fn archive_excludes_earlier_doctor_results() {
    let h = Helper::new();
    h.populate(1);
    let first = h.path("doctor-results-1000000000000.tar");
    let second = h.path("doctor-results-2000000000000.tar");
    h.bit(&format!("doctor --archive {}", first.display()));
    h.bit(&format!("doctor --archive {}", second.display()));
    assert!(first.metadata().unwrap().len() > 0);
    let entries = tar_entries(&second);
    assert!(
        entries.iter().any(|e| e.contains("workspace.jsonc")),
        "{entries:?}"
    );
    assert!(
        !entries.iter().any(|e| e
            .rsplit('/')
            .next()
            .is_some_and(|b| b.starts_with("doctor-results-") && b.ends_with(".tar"))),
        "{entries:?}"
    );
}

/// bit doctor infra › list all checks › should return all the fields for each check item
#[test]
fn list_the_diagnoses() {
    let h = Helper::new();
    let v = h.json("doctor --list");
    let list = v.as_array().expect("an array");
    assert!(!list.is_empty());
    for d in list {
        assert!(
            d["category"].is_string() && d["name"].is_string() && d["description"].is_string(),
            "{d}"
        );
    }
}

fn exported_comp1() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    h
}

/// bit doctor infra › validate scope objects diagnosis › when all objects are present › should pass the diagnosis;
/// should have empty symptoms when valid
#[test]
fn scope_objects_all_present() {
    let h = exported_comp1();
    let v = h.json("doctor \"validate scope objects\"");
    assert_eq!(
        v["examineResult"]["bareResult"]["valid"],
        json!(true),
        "{v}"
    );
    assert_eq!(v["examineResult"]["formattedSymptoms"], json!(""));
}

/// bit doctor infra › validate scope objects diagnosis › when head version object is missing (on the remote, run with
/// --remote) › should fail the diagnosis; should show the component with missing head in symptoms; should suggest
/// restoring from backups
#[test]
fn scope_objects_missing_head_on_the_remote() {
    let h = exported_comp1();
    let cat = h.bit(&format!("cat-component {R}/comp1"));
    let model: Value = serde_json::from_str(&cat[cat.find('{').unwrap()..]).unwrap();
    let head = model["head"].as_str().unwrap().to_string();
    std::fs::remove_file(
        h.root
            .join(R)
            .join("objects")
            .join(&head[..2])
            .join(&head[2..]),
    )
    .unwrap();
    let v = h.json(&format!("doctor \"validate scope objects\" --remote {R}"));
    let r = &v["examineResult"];
    assert_eq!(r["bareResult"]["valid"], json!(false), "{v}");
    let symptoms = r["formattedSymptoms"].as_str().unwrap();
    assert!(
        symptoms.contains("comp1") && symptoms.contains(&head),
        "{symptoms}"
    );
    assert!(
        r["formattedManualTreat"]
            .as_str()
            .unwrap()
            .contains("restored from backups"),
        "{r}"
    );
}

/// The head Version object of a component in the local scope (`cat-component`'s `head`), and its file there.
fn local_head(h: &Helper, comp: &str) -> (String, std::path::PathBuf) {
    let cat = h.bit(&format!("cat-component {R}/{comp}"));
    let model: Value = serde_json::from_str(&cat[cat.find('{').unwrap()..]).unwrap();
    let head = model["head"].as_str().unwrap().to_string();
    let file = h
        .path(".bit")
        .join("objects")
        .join(&head[..2])
        .join(&head[2..]);
    (head, file)
}

/// bitx: a dependency's Component object without its Version objects is how a workspace's local scope normally holds
/// an external component - not a corrupt scope. comp2 leaves the workspace (comp1 still depends on it) and its head
/// Version leaves the local scope: the diagnosis passes. comp1, in the workspace, missing its .bitmap version's object:
/// the diagnosis fails, naming comp1 only.
#[test]
fn scope_objects_ignore_dependencies_and_flag_workspace_components() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    let mut b = h.bitmap();
    b.as_object_mut().unwrap().remove("comp2");
    let text = h.read(".bitmap");
    let header = &text[..text.find('{').unwrap()];
    h.write(
        ".bitmap",
        &format!("{header}{}", serde_json::to_string_pretty(&b).unwrap()),
    );
    std::fs::remove_dir_all(h.path("comp2")).unwrap();
    let (dep_head, dep_file) = local_head(&h, "comp2");
    std::fs::remove_file(&dep_file).unwrap();
    let v = h.json("doctor \"validate scope objects\"");
    assert_eq!(
        v["examineResult"]["bareResult"]["valid"],
        json!(true),
        "{v}"
    );

    let (head, file) = local_head(&h, "comp1");
    std::fs::remove_file(&file).unwrap();
    let v = h.json("doctor \"validate scope objects\"");
    let r = &v["examineResult"];
    assert_eq!(r["bareResult"]["valid"], json!(false), "{v}");
    let symptoms = r["formattedSymptoms"].as_str().unwrap();
    assert!(
        symptoms.contains(&format!("{R}/comp1")) && symptoms.contains(&head),
        "{symptoms}"
    );
    assert!(
        !symptoms.contains("comp2") && !symptoms.contains(&dep_head),
        "{symptoms}"
    );
}

/// bit doctor - git exec validation › without configuration changes › should run the correct diagnosis; should pass
#[test]
fn git_exec_passes() {
    let h = Helper::new();
    let v = h.json("doctor \"validate git exec\"");
    assert_eq!(
        v["examineResult"]["diagnosisMetaData"]["name"],
        json!("validate git exec")
    );
    assert_eq!(v["examineResult"]["bareResult"]["valid"], json!(true));
}

/// bit doctor - git exec validation › with wrong git path › should fail the diagnosis; should show the symptoms and
/// the suggestion for fix correctly
#[test]
fn git_exec_with_a_wrong_git_path() {
    let h = Helper::new();
    let dir = h.ws.display().to_string();
    h.bit(&format!("config set git_path {dir}"));
    let v = h.json("doctor \"validate git exec\"");
    let r = &v["examineResult"];
    assert_eq!(r["bareResult"]["valid"], json!(false), "{v}");
    assert_eq!(
        r["formattedSymptoms"],
        json!(format!("git executable not found (path '{dir}')"))
    );
    assert_eq!(r["formattedManualTreat"], json!("please ensure that git is installed and/or git_path is configured correctly - 'bit config set git_path <GIT_PATH>'"));
}
