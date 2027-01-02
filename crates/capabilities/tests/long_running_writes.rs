//! A process that serves many write calls (`bitx start`'s `/api/v1`, MCP) while another bitx process writes the same
//! workspace in between: each call's merges start from what that call read, not from what an earlier call of the
//! same process read (bit_core::scope_write::begin, called by the workspace's write lock).

use bit_core::workspace::init::{init, InitOptions};
use harmony::Progress;
use serde_json::json;

/// Where the other process' workspace is (set for the helper below).
const OTHER_PROCESS_DIR: &str = "BITX_TEST_OTHER_PROCESS_DIR";

/// A workspace with one new component, `acme.web/comp1` (its env's packages aren't installed: snaps pass `ignore_issues`).
fn workspace_with_component() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), &InitOptions { default_scope: Some("acme.web".into()), ..Default::default() }).unwrap();
    let comp = dir.path().join("comp1");
    std::fs::create_dir_all(&comp).unwrap();
    std::fs::write(comp.join("index.js"), "module.exports = () => 1;\n").unwrap();
    let ws = bit_core::workspace::Workspace::find(dir.path()).unwrap();
    let opts = bit_core::add::AddOptions { paths: vec!["comp1".into()], cwd: dir.path().to_path_buf(), id: None, main: None, namespace: None, scope: None, env: None, root: false };
    bit_core::add::add(&ws, &opts).unwrap();
    dir
}

/// comp1's head in the scope, its version in `.bitmap` and the staged snaps.
fn state(dir: &std::path::Path) -> (Option<String>, String, String) {
    let ws = bit_core::workspace::Workspace::find(dir).unwrap();
    let repo = bit_core::repo::Repository::open(&ws.scope_path).unwrap();
    let id = bit_core::models::ComponentId::new("acme.web", "comp1");
    let head = bit_core::models::ModelComponent::load(&repo, &id).unwrap().and_then(|m| m.head());
    let bitmap = ws.bitmap().unwrap();
    let version = bitmap.entries.iter().find(|e| e.id().name == "comp1").map(|e| e.version().to_string()).unwrap_or_default();
    let staged = std::fs::read_to_string(ws.scope_path.join("staged-snaps")).unwrap_or_default();
    (head, version, staged)
}

/// The other process: snaps comp1 in the workspace at [`OTHER_PROCESS_DIR`]. Run only as the subprocess of the test
/// below (it's ignored otherwise).
#[test]
#[ignore]
fn other_process_snaps() {
    let Ok(dir) = std::env::var(OTHER_PROCESS_DIR) else { return };
    let app = bitx_capabilities::app(dir.into()).unwrap();
    app.call("units.snap", json!({ "ids": ["comp1"], "message": "from the other process", "ignore_issues": "*" }), &Progress::silent()).unwrap();
}

/// This process snaps h1; another process snaps h2 after it; this process' next call resets the head (h2): the
/// workspace ends on h1 - head, `.bitmap` and staged snaps. With bases kept from the first call, the reset's h1 state
/// equalled the stale base, read as "nothing changed here", and the other process' h2 stayed on disk while the reset
/// reported success.
#[test]
fn a_later_call_merges_against_what_it_read_not_what_an_earlier_call_did() {
    let dir = workspace_with_component();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let p = Progress::silent();

    app.call("units.snap", json!({ "message": "first", "ignore_issues": "*" }), &p).unwrap();
    let (h1, v1, _) = state(dir.path());
    let h1 = h1.expect("snapped");
    assert_eq!(v1, h1);

    // another bitx process snaps comp1 again (h2), strictly after
    std::fs::write(dir.path().join("comp1/index.js"), "module.exports = () => 2;\n").unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["other_process_snaps", "--exact", "--ignored", "--nocapture", "--test-threads=1"])
        .env(OTHER_PROCESS_DIR, dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "the other process' snap failed:\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let (h2, v2, staged) = state(dir.path());
    let h2 = h2.unwrap();
    assert_ne!(h2, h1, "the other process snapped");
    assert_eq!(v2, h2);
    assert!(staged.lines().any(|l| l == h2), "{staged}");

    // this process resets the head: back to h1 everywhere
    let reset = app.call("units.reset", json!({ "ids": ["comp1"], "head": true }), &p).unwrap();
    assert_eq!(reset["reset"][0]["id"], "acme.web/comp1", "{reset}");
    let (head, version, staged) = state(dir.path());
    assert_eq!(head.as_deref(), Some(h1.as_str()), "the Component's head went back to h1 ({reset})");
    assert_eq!(version, h1, ".bitmap went back to h1");
    // (reset doesn't prune staged-snaps, with or without the merge - export reads it against the Components)
    assert!(staged.lines().any(|l| l == h1), "h1 is still staged: {staged}");
}

/// A call classified as a read still writes `.bitmap` (status syncs it with the scope) and takes no write lock, so no
/// fresh bases: its write merges against the text that bitmap was loaded from. This process snaps h1; another writer
/// blanks comp1's version in `.bitmap` (a git checkout of an older one); status puts h1 back - on disk, not only in
/// its report. Against the stale base (what the snap wrote, h1), h1 read as "unchanged here" and the blank stayed.
#[test]
fn a_read_call_that_syncs_the_bitmap_merges_against_what_it_loaded() {
    let dir = workspace_with_component();
    let app = bitx_capabilities::app(dir.path().to_path_buf()).unwrap();
    let p = Progress::silent();

    app.call("units.snap", json!({ "message": "first", "ignore_issues": "*" }), &p).unwrap();
    let (h1, v1, _) = state(dir.path());
    let h1 = h1.expect("snapped");
    assert_eq!(v1, h1);

    // another writer blanks comp1's version
    let path = dir.path().join(".bitmap");
    let mut bitmap = bit_core::workspace::bitmap::BitMap::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let entry = bitmap.entries.iter_mut().find(|e| e.id().name == "comp1").unwrap();
    entry.value["version"] = json!("");
    std::fs::write(&path, bitmap.to_string().unwrap()).unwrap();
    assert_eq!(state(dir.path()).1, "");

    let status = app.call("workspace.status", json!({}), &p).unwrap();
    assert_eq!(status["components"][0]["version"], h1.as_str(), "{status}");
    assert_eq!(state(dir.path()).1, h1, "status synced .bitmap back to h1 on disk");
}
