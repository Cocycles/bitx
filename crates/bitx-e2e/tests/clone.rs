//! `bitx clone` from bit.cloud into a new workspace: a component (at its head, or a version), a scope (all of it, or
//! the components a pattern matches), an org (its scopes listed by a local stand-in for bit.cloud's API), a lane by
//! itself; a git url or a path is refused, pointing at git; `--help`. The workspace-root clone (legacy `bit clone`) is
//! in add_legacy.rs. Remotes are scope directories (`file://`), registered globally: a clone runs outside any
//! workspace.

use crate::common;

use common::*;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

const REMOTE: &str = "remote-scope";

/// Run bitx in `cwd` (anywhere in the case, not necessarily a workspace) with the case's HOME, stdin closed.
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
        .env("BITX_RUNTIME", "lazy")
        .stdin(std::process::Stdio::null())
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

fn ok_in(h: &Helper, cwd: &Path, args: &[&str]) -> String {
    let (ok, out) = run_in(h, cwd, args);
    assert!(ok, "bitx {} failed:\n{out}", args.join(" "));
    out
}

fn bitmap_at(dir: &Path) -> Value {
    let s = fs::read_to_string(dir.join(".bitmap"))
        .unwrap_or_else(|e| panic!("no .bitmap in {}: {e}", dir.display()));
    serde_json::from_str(&s[s.find('{').unwrap()..]).unwrap()
}

/// The component entries of a .bitmap (meta keys left out), by name.
fn bitmap_components(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = bitmap_at(dir)
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| !k.starts_with('_') && !k.starts_with('$'))
        .cloned()
        .collect();
    v.sort();
    v
}

/// Every scope directory of the case registered as a global remote (no workspace to register them in).
fn global_remotes(h: &Helper, names: &[&str]) {
    for n in names {
        ok_in(
            h,
            &h.root,
            &[
                "remote",
                "add",
                &format!("file://{}", h.root.join(n).display()),
                "-g",
            ],
        );
    }
}

/// `remote-scope` with comp1 snapped twice (the first snap kept), comp2, ui/button, ui/card and utils/format,
/// exported. (helper, comp1's first snap, comp1's head)
fn exported_scope() -> (Helper, String, String) {
    let h = Helper::with_remote(REMOTE);
    for (dir, id) in [
        ("comp1", "comp1"),
        ("comp2", "comp2"),
        ("ui/button", "ui/button"),
        ("ui/card", "ui/card"),
        ("utils/format", "utils/format"),
    ] {
        h.write(
            &format!("{dir}/index.js"),
            &format!("module.exports = () => \"{id}\";\n"),
        );
        h.bit(&format!("add {dir} -i {id}"));
    }
    h.bit("snap --ignore-issues *");
    let first = h.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    h.write("comp1/index.js", "module.exports = () => \"comp1 v2\";\n");
    h.bit("snap --ignore-issues *");
    let head = h.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    h.bit("export");
    global_remotes(&h, &[REMOTE]);
    (h, first, head)
}

/// a component › into a new workspace named after it, at its head, alone; its scope the default one; what was cloned
/// and the next steps printed
#[test]
fn clone_a_component() {
    let (h, _, head) = exported_scope();
    let out = ok_in(&h, &h.root, &["clone", &format!("{REMOTE}/comp1"), "-x"]);
    let dir = h.root.join("comp1");
    assert_eq!(bitmap_components(&dir), vec!["comp1"], "{out}");
    assert_eq!(bitmap_at(&dir)["comp1"]["version"], head.as_str());
    let ws = fs::read_to_string(dir.join("workspace.jsonc")).unwrap();
    assert!(
        ws.contains(&format!("\"defaultScope\": \"{REMOTE}\"")),
        "{ws}"
    );
    assert!(
        out.contains("cloned component remote-scope/comp1@")
            && out.contains("1 component from 1 scope"),
        "{out}"
    );
    for step in ["cd comp1", "bitx status", "bitx start"] {
        assert!(out.contains(step), "no \"{step}\" in:\n{out}");
    }
    // a nested name: the directory is its last segment
    ok_in(
        &h,
        &h.root,
        &["clone", &format!("{REMOTE}/ui/button"), "-x"],
    );
    assert_eq!(bitmap_components(&h.root.join("button")), vec!["ui/button"]);
}

/// a component at a version › that version; into the directory given
#[test]
fn clone_a_component_at_a_version() {
    let (h, first, head) = exported_scope();
    assert_ne!(first, head);
    let dir = h.root.join("pinned");
    ok_in(
        &h,
        &h.root,
        &[
            "clone",
            &format!("{REMOTE}/comp1@{first}"),
            dir.to_str().unwrap(),
            "-x",
        ],
    );
    assert_eq!(bitmap_at(&dir)["comp1"]["version"], first.as_str());
}

/// a directory that exists and isn't empty › refused, left as it was
#[test]
fn clone_refuses_a_non_empty_directory() {
    let (h, _, _) = exported_scope();
    let dir = h.root.join("comp1");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("keep.txt"), "mine").unwrap();
    let (ok, out) = run_in(&h, &h.root, &["clone", &format!("{REMOTE}/comp1"), "-x"]);
    assert!(!ok && out.contains("not empty"), "{out}");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
}

/// a scope › all its components (into a directory of its name by default - here the scope directory's, so given)
#[test]
fn clone_a_scope() {
    let (h, _, head) = exported_scope();
    let dir = h.root.join("scope-copy");
    let out = ok_in(&h, &h.root, &["clone", REMOTE, dir.to_str().unwrap(), "-x"]);
    assert_eq!(
        bitmap_components(&dir),
        vec!["comp1", "comp2", "ui/button", "ui/card", "utils/format"],
        "{out}"
    );
    assert_eq!(bitmap_at(&dir)["comp1"]["version"], head.as_str());
    assert!(
        out.contains("cloned scope remote-scope") && out.contains("5 components from 1 scope"),
        "{out}"
    );
}

/// a scope with --pattern › only the components it matches
#[test]
fn clone_a_scope_with_a_pattern() {
    let (h, _, _) = exported_scope();
    let dir = h.root.join("ui-only");
    let out = ok_in(
        &h,
        &h.root,
        &[
            "clone",
            REMOTE,
            dir.to_str().unwrap(),
            "--pattern",
            "ui/**",
            "-x",
        ],
    );
    assert_eq!(
        bitmap_components(&dir),
        vec!["ui/button", "ui/card"],
        "{out}"
    );
    // nothing matching: refused, no directory left
    let none = h.root.join("none");
    let (ok, out) = run_in(
        &h,
        &h.root,
        &[
            "clone",
            REMOTE,
            none.to_str().unwrap(),
            "--pattern",
            "nothing/**",
            "-x",
        ],
    );
    assert!(!ok && out.contains("no components matching"), "{out}");
    assert!(!none.exists());
}

/// A stand-in for bit.cloud's API: every request answered with `listScopes` = `scopes`; the request bodies kept.
fn org_api(scopes: &[&str]) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let body = json!({ "data": { "listScopes": scopes.iter().map(|s| json!({ "id": s })).collect::<Vec<_>>() } }).to_string();
    let kept = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut req = vec![0; len];
            let _ = reader.read_exact(&mut req);
            kept.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&req).to_string());
            let mut s = stream;
            let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    (url, seen)
}

/// an org › the components of all its scopes (listed by bit.cloud's API, read only), counted per scope first;
/// with a pattern, the ones it matches
#[test]
fn clone_an_org() {
    let h = Helper::with_remote("my-org.alpha");
    h.write("a1/index.js", "module.exports = 1;\n");
    h.write("ui/a2/index.js", "module.exports = 2;\n");
    h.bit("add a1 -i a1");
    h.bit("add ui/a2 -i ui/a2");
    h.bit("snap --ignore-issues *");
    h.bit("export");
    h.remote("my-org.beta");
    let other = h.another_workspace("ws2", "my-org.beta");
    other.write("b1/index.js", "module.exports = 3;\n");
    other.bit("add b1 -i b1");
    other.bit("snap --ignore-issues *");
    other.bit("export");
    global_remotes(&h, &["my-org.alpha", "my-org.beta"]);
    let (api, seen) = org_api(&["my-org.alpha", "my-org.beta"]);
    ok_in(&h, &h.root, &["config", "set", "symphony_url", &api]);

    let out = ok_in(&h, &h.root, &["clone", "my-org", "-x"]);
    let dir = h.root.join("my-org");
    let bm = bitmap_at(&dir);
    assert_eq!(bitmap_components(&dir), vec!["a1", "b1", "ui/a2"], "{out}");
    assert_eq!(bm["b1"]["scope"], "my-org.beta");
    assert!(
        out.contains("org my-org: 3 components in 2 scopes"),
        "{out}"
    );
    assert!(
        out.contains("my-org.alpha  2 components") && out.contains("my-org.beta  1 component"),
        "{out}"
    );
    assert!(out.contains("3 components from 2 scopes"), "{out}");
    let asked = seen.lock().unwrap().clone();
    assert!(
        asked
            .iter()
            .any(|b| b.contains("listScopes") && b.contains("\"my-org\"")),
        "{asked:?}"
    );

    let ui = h.root.join("org-ui");
    ok_in(
        &h,
        &h.root,
        &[
            "clone",
            "my-org",
            ui.to_str().unwrap(),
            "--pattern",
            "ui/**",
            "-x",
        ],
    );
    assert_eq!(bitmap_components(&ui), vec!["ui/a2"]);
}

/// a lane by itself › exactly its components at their heads there, the workspace on the lane, in a directory named
/// after it
#[test]
fn clone_a_lane() {
    let h = Helper::with_remote(REMOTE);
    for c in ["comp1", "comp2"] {
        h.write(
            &format!("{c}/index.js"),
            &format!("module.exports = \"{c}\";\n"),
        );
        h.bit(&format!("add {c} -i {c}"));
    }
    h.bit("snap --ignore-issues *");
    h.bit("export");
    let comp1_main = h.bitmap()["comp1"]["version"].as_str().unwrap().to_string();
    h.bit("lane create dev");
    h.write(
        "comp1/index.js",
        "module.exports = \"comp1 on the lane\";\n",
    );
    h.write("comp3/index.js", "module.exports = \"comp3\";\n");
    h.bit("add comp3 -i comp3");
    h.bit("snap --ignore-issues *");
    h.bit("export");
    let lane = h.json("cat-lane dev");
    let lane_head = |name: &str| -> String {
        lane["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"]["name"] == name)
            .and_then(|c| c["head"].as_str())
            .unwrap_or_else(|| panic!("{name} not on the lane: {lane}"))
            .to_string()
    };
    global_remotes(&h, &[REMOTE]);

    let out = ok_in(
        &h,
        &h.root,
        &["clone", "--lane", &format!("{REMOTE}/dev"), "-x"],
    );
    let dir = h.root.join("dev");
    let bm = bitmap_at(&dir);
    assert_eq!(
        bm["_bit_lane"]["id"],
        json!({ "name": "dev", "scope": REMOTE }),
        "{out}"
    );
    assert_eq!(bitmap_components(&dir), vec!["comp1", "comp3"], "{out}");
    assert_ne!(lane_head("comp1"), comp1_main);
    assert_eq!(bm["comp1"]["version"], lane_head("comp1").as_str());
    assert_eq!(bm["comp3"]["version"], lane_head("comp3").as_str());
    assert!(
        out.contains("cloned lane remote-scope/dev") && out.contains("on lane remote-scope/dev"),
        "{out}"
    );
    let lanes = ok_in(&h, &dir, &["lane", "list"]);
    assert!(
        lanes
            .lines()
            .any(|l| l.contains("dev")
                && (l.contains('*') || l.contains("current") || l.contains('●'))),
        "dev is not the current lane:\n{lanes}"
    );

    // into a directory given after the lane
    let named = h.root.join("lane-copy");
    ok_in(
        &h,
        &h.root,
        &[
            "clone",
            "--lane",
            &format!("{REMOTE}/dev"),
            named.to_str().unwrap(),
            "-x",
        ],
    );
    assert_eq!(bitmap_components(&named), vec!["comp1", "comp3"]);
}

/// a git url or a local path › refused, pointing at git; nothing created; `bitx git clone` still reaches git
#[test]
fn clone_refuses_git_urls_and_paths() {
    let h = Helper::new();
    let before: Vec<PathBuf> = fs::read_dir(&h.root)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    for arg in [
        "https://github.com/some-org/some-repo.git",
        "git@github.com:some-org/some-repo.git",
        "some-org/some-repo.git",
        "./some-dir",
        "../other",
        "/tmp/x",
    ] {
        let (ok, out) = run_in(&h, &h.root, &["clone", arg]);
        assert!(!ok, "clone {arg} succeeded:\n{out}");
        assert!(
            out.contains("bitx clone clones from bit.cloud: bitx clone <workspace | component | scope | org>. For a git repository: git clone <url>, then bitx init (or bitx install if it's already a Bit workspace)."),
            "{arg}:\n{out}"
        );
    }
    let after: Vec<PathBuf> = fs::read_dir(&h.root)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(
        before.len(),
        after.len(),
        "a refused clone created something"
    );
    // git's own clone, explicitly
    let (ok, out) = run_in(&h, &h.root, &["git", "clone"]);
    assert!(!ok && out.contains("git clone"), "{out}");
}

/// `bitx clone --help` › the forms, examples, the options, and the line for git users
#[test]
fn clone_help() {
    let h = Helper::new();
    let out = ok_in(&h, &h.root, &["clone", "--help"]);
    for s in [
        "bitx clone <org.scope/workspace> [DIR]",
        "bitx clone <org.scope/name[@version]> [DIR]",
        "bitx clone <org.scope> [DIR]",
        "bitx clone <org> [DIR]",
        "bitx clone --lane <org.scope/lane> [DIR]",
        "Examples:",
        "--pattern <PATTERN>",
        "--lane <LANE>",
        "--yes",
        "--remote <REMOTE>",
        "--skip-dependency-installation",
        "A git repository: git clone <url>, then bitx init (or bitx install if it's already a Bit workspace).",
    ] {
        assert!(out.contains(s), "no \"{s}\" in:\n{out}");
    }
}
