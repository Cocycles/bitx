//! `bitx init --bare [name]` (legacy `bit init --bare`): an empty bare scope - objects/, components/, tmp/ and
//! scope.json - that workspaces export to and import from as a `file://` remote. (Checked by hand against legacy
//! 2.2.164 both ways: legacy imports and exports with a bitx-created bare scope, lanes included, and bitx works with
//! a legacy-created one.)

use crate::common;

use common::*;
use std::fs;
use std::path::Path;
use std::process::Command;

/// `bitx init --bare [name]` run in `dir` (created), with the case's HOME: (ok, output).
fn init_bare(h: &Helper, dir: &Path, name: Option<&str>) -> (bool, String) {
    fs::create_dir_all(dir).unwrap();
    let mut args = vec!["init", "--bare"];
    args.extend(name);
    let o = Command::new(bin())
        .current_dir(dir)
        .args(&args)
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

fn scope_json(dir: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(dir.join("scope.json")).unwrap()).unwrap()
}

/// creates legacy's bare scope layout, named after its directory
#[test]
fn init_bare_creates_the_scope_layout() {
    let h = Helper::new();
    let dir = h.root.join("shared");
    let (ok, out) = init_bare(&h, &dir, None);
    assert!(ok, "{out}");
    for sub in ["objects", "components", "tmp"] {
        assert!(dir.join(sub).is_dir(), "{sub} missing");
    }
    let v = scope_json(&dir);
    assert_eq!(v["name"], "shared");
    assert_eq!(v["remotes"], json!({}));
    assert_eq!(v["lanes"]["current"], "main");
    assert!(!dir.join(".bitmap").exists() && !dir.join("workspace.jsonc").exists());
}

/// `--bare <name>` names the scope; running it again keeps the scope as it is
#[test]
fn init_bare_with_a_name_and_again() {
    let h = Helper::new();
    let dir = h.root.join("dir");
    assert!(init_bare(&h, &dir, Some("my.scope")).0);
    assert_eq!(scope_json(&dir)["name"], "my.scope");
    fs::write(dir.join("objects").join("keep"), "x").unwrap();
    assert!(init_bare(&h, &dir, Some("other")).0);
    assert_eq!(scope_json(&dir)["name"], "my.scope");
    assert!(dir.join("objects").join("keep").exists());
}

/// a workspace isn't turned into a bare scope
#[test]
fn init_bare_in_a_workspace_fails() {
    let h = Helper::new();
    let (ok, out) = init_bare(&h, &h.ws, None);
    assert!(!ok, "{out}");
    assert!(!h.ws.join("components").exists());
}

/// one workspace exports to a bitx-created bare scope, another imports from it (and sees the next tag)
#[test]
fn a_bare_scope_is_a_remote_for_export_and_import() {
    let a = Helper::new_with_scope("shared");
    let dir = a.root.join("shared");
    assert!(init_bare(&a, &dir, None).0);
    a.connect("shared", &dir);
    a.write("comp1/index.js", "module.exports = () => 'v1';\n");
    a.bit("add comp1");
    a.bit("tag");
    a.bit("export");
    assert!(fs::read_to_string(dir.join("index.json"))
        .unwrap()
        .contains("comp1"));

    let b = a.another_workspace("ws2", "shared");
    b.bit("import shared/comp1 -x");
    assert_eq!(
        b.read("shared/comp1/index.js"),
        "module.exports = () => 'v1';\n"
    );

    a.write("comp1/index.js", "module.exports = () => 'v2';\n");
    a.bit("tag");
    a.bit("export");
    b.bit("import");
    b.bit("checkout head -x");
    assert_eq!(
        b.read("shared/comp1/index.js"),
        "module.exports = () => 'v2';\n"
    );
    assert_eq!(b.bitmap()["comp1"]["version"], "0.0.2");
}
