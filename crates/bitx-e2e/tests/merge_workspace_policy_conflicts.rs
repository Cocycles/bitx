//! A merge's workspace.jsonc dependency updates and conflicts for the same package (legacy config-merger
//! updateWorkspaceJsoncWithDepsIfNeeded + writeWorkspaceJsoncWithConflicts): components that merged a package's
//! version cleanly update the policy first, and the components that conflict on it conflict with the updated version -
//! legacy sets each update on the policy object before it looks at the conflicts. The conflict markers are
//! `git merge-file`'s over an empty base (the file with the updates against the same file at the other versions).
//! bitx looked the conflict up at the version the update had just replaced and stopped the merge with "unable to find
//! the dependency … in the workspace.jsonc". (A conflict that can't be written doesn't stop the merge either, as
//! legacy's writeWorkspaceJsoncWithConflictsGracefully: config_merge's unit tests.)

use crate::common;

use common::*;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const R: &str = "remote-scope";
const DEP_RESOLVER: &str = "teambit.dependencies/dependency-resolver";

/// `npm.addFakeNpmPackage(name, version)`: a package in node_modules, not installed.
fn fake_package(h: &Helper, name: &str, version: &str) {
    h.write(&format!("node_modules/{name}/index.js"), "");
    h.write(
        &format!("node_modules/{name}/package.json"),
        &serde_json::to_string_pretty(&json!({"name": name, "version": version})).unwrap(),
    );
}

/// workspace.jsonc without its comments.
fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars) = (String::new(), s.chars().peekable());
    let mut in_str = false;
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
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// ramda in node_modules at `version`, and in workspace.jsonc's policy at the same version.
fn ramda_at(h: &Helper, version: &str) {
    fake_package(h, "ramda", version);
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    v[DEP_RESOLVER]["policy"]["dependencies"]["ramda"] = json!(version);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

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

/// comp1 and comp2 (independent) both import ramda, tagged on main at ramda 0.0.19. Lane dev snaps both, comp2 with
/// ramda set to 0.0.21 (`deps set`). Main moves on: comp2 snapped at 0.0.20, then comp1 at 0.0.22. A workspace on the
/// lane (ramda 0.0.19 in its policy and node_modules) merges main: comp1 merges ramda cleanly (only main changed it:
/// 0.0.22), comp2 conflicts on it (lane 0.0.21, main 0.0.20).
fn both_updated_and_conflicted() -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    for c in ["comp1", "comp2"] {
        h.write(
            &format!("{c}/index.js"),
            &format!("const R = require('ramda');\nmodule.exports = () => '{c}';"),
        );
        h.bit(&format!("add {c}"));
    }
    ramda_at(&h, "0.0.19");
    h.bit("tag");
    h.bit("export");
    let main_before = snapshot(&h, "main");
    h.bit("lane create dev");
    h.bit("deps set comp2 ramda@0.0.21");
    h.bit("snap --unmodified");
    h.bit("export");
    restore(&h, &main_before);
    ramda_at(&h, "0.0.20");
    h.write(
        "comp2/index.js",
        "const R = require('ramda');\nmodule.exports = () => 'comp2 on main';",
    );
    h.bit("snap comp2");
    ramda_at(&h, "0.0.22");
    h.write(
        "comp1/index.js",
        "const R = require('ramda');\nmodule.exports = () => 'comp1 on main';",
    );
    h.bit("snap comp1");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.bit(&format!("lane import {R}/dev -x"));
    settle_all();
    ramda_at(&w, "0.0.19");
    (h, w)
}

/// The merge completes: ramda updated to comp1's merged 0.0.22, then conflicted with comp2's main 0.0.20 against that
/// updated version, in git merge-file's markers. Legacy 2.2.164 on this workspace (with `--ignore-config-changes
/// --auto-merge-resolve manual`, as it has no env loaded) writes the same workspace.jsonc.
#[test]
fn a_package_both_updated_and_conflicted() {
    let (_h, w) = both_updated_and_conflicted();
    let out = w.bit("lane merge main --no-auto-snap -x");
    assert!(!out.contains("unable to find the dependency"), "{out}");
    let ws = w.read("workspace.jsonc");
    let expected = "<<<<<<< ours\n        \"ramda\": \"0.0.22\"\n=======\n        \"ramda\": \"0.0.20\"\n>>>>>>> theirs\n";
    assert!(ws.contains(expected), "{ws}\n{out}");
    assert!(!ws.contains("0.0.19"), "{ws}");
    assert!(out.contains("0.0.19 → 0.0.22"), "{out}");
}
