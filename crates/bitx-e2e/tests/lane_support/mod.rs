//! Helpers shared by the lane suites ported from e2e/harmony/lanes/*.e2e.ts (the `*_legacy.rs` files that declare
//! `mod lane_support;`): legacy's e2e-command-helper lookups (`getHead`, `getHeadOfLane`, `catComponent`,
//! `logParsed`), its fixtures (`populateComponents`), workspace/remote clones and the wait for bitx's background work.
#![allow(dead_code)]

use crate::common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const R: &str = "remote-scope";

/// Wait for bitx's detached background work (`refresh-heads` after an offline-first switch, `__complete-fetch` after a
/// lean `lane import`) so the next step (or a snapshot) doesn't race it.
pub fn settle() {
    for _ in 0..200 {
        let busy = Command::new("pgrep")
            .args(["-f", "bit (refresh-heads|__complete-fetch)"])
            .output()
            .map(|o| !o.stdout.is_empty())
            .unwrap_or(false);
        if !busy {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// `bit <line>` (a switch / lane import / lane merge), then `settle`.
pub fn sw(h: &Helper, line: &str) -> String {
    let out = h.bit(line);
    settle();
    out
}

pub fn copy_dir(src: &Path, dst: &Path) {
    let _ = fs::remove_dir_all(dst);
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(src)
        .arg(dst)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {}", src.display());
}

/// A copy of the workspace (`cloneWorkspace`), restorable with `restore`.
pub fn snapshot(h: &Helper, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("snapshot-{name}"));
    copy_dir(&h.ws, &dst);
    dst
}

/// Put back a workspace copy taken by `snapshot` (`getClonedWorkspace`).
pub fn restore(h: &Helper, snap: &Path) {
    settle();
    fs::remove_dir_all(&h.ws).unwrap();
    copy_dir(snap, &h.ws);
}

/// A copy of a remote scope directory (`cloneRemoteScope`).
pub fn snapshot_remote(h: &Helper, scope: &str, name: &str) -> PathBuf {
    settle();
    let dst = h.root.join(format!("remote-snapshot-{name}"));
    copy_dir(&h.root.join(scope), &dst);
    dst
}

/// Put back a remote copy taken by `snapshot_remote` (`getClonedRemoteScope`).
pub fn restore_remote(h: &Helper, scope: &str, snap: &Path) {
    settle();
    let dir = h.root.join(scope);
    fs::remove_dir_all(&dir).unwrap();
    copy_dir(snap, &dir);
}

pub fn len(v: &Value) -> usize {
    v.as_array().map(|a| a.len()).unwrap_or(0)
}

pub fn status_len(h: &Helper, key: &str) -> usize {
    len(&h.status()[key])
}

/// `expectStatusToBeClean()`: every status section is empty (`componentsWithIssues` aside).
pub fn assert_clean(h: &Helper) {
    let s = h.status();
    for (k, v) in s.as_object().unwrap() {
        if k == "componentsWithIssues" {
            continue;
        }
        if let Some(a) = v.as_array() {
            assert!(a.is_empty(), "status {k} is not empty: {s}");
        }
    }
}

/// `populateComponents(count, rewire, suffix)`: comp1 requires comp2 … requires compN, by relative path, or (rewired,
/// as legacy's `link` leaves it) by package name `@<scope>/compN`. Components already tracked are only rewritten.
/// Returns the app output (`comp1<suffix> and comp2<suffix> …`).
pub fn populate_with(h: &Helper, scope: &str, count: usize, suffix: &str, rewire: bool) -> String {
    for i in 1..=count {
        let body = if i == count {
            format!("module.exports = () => 'comp{i}{suffix}';")
        } else {
            let next = i + 1;
            let path = if rewire {
                format!("@{scope}/comp{next}")
            } else {
                format!("../comp{next}")
            };
            format!("const comp{next} = require('{path}');\n\nmodule.exports = () => `comp{i}{suffix} and ${{comp{next}()}}`;")
        };
        let dir = h
            .bitmap()
            .get(format!("comp{i}"))
            .and_then(|c| c["rootDir"].as_str().map(String::from))
            .unwrap_or(format!("comp{i}"));
        h.write(&format!("{dir}/index.js"), &body);
    }
    let tracked = h.bitmap();
    for i in 1..=count {
        if tracked.get(format!("comp{i}")).is_none() {
            h.bit(&format!("add comp{i}"));
        }
    }
    if rewire {
        h.bit("link");
    }
    (1..=count)
        .map(|i| format!("comp{i}{suffix}"))
        .collect::<Vec<_>>()
        .join(" and ")
}

/// `populateComponents(count, true, suffix)` with the remote `R` as the scope.
pub fn populate(h: &Helper, count: usize, suffix: &str) -> String {
    populate_with(h, R, count, suffix, true)
}

/// `catComponent(id)` / `catComponent(id@version)`.
pub fn cat(h: &Helper, id: &str) -> Value {
    serde_json::from_str(&h.bit(&format!("cat-component {id}"))).unwrap()
}

/// `getHead(id)`: the component's head in the local scope (`cat-component`).
pub fn head(h: &Helper, id: &str) -> String {
    let c = cat(h, id);
    c["head"]
        .as_str()
        .unwrap_or_else(|| panic!("{id} has no head: {c}"))
        .to_string()
}

/// `getHeadOfLane(lane, name)`: the local lane's head of the component `name`.
pub fn head_of_lane(h: &Helper, lane: &str, name: &str) -> String {
    let show = h.json(&format!("lane show {lane}"));
    show["components"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| {
            c["id"]
                .as_str()
                .is_some_and(|id| id.split('@').next().unwrap().ends_with(&format!("/{name}")))
                || c["id"]["name"] == name
        })
        .unwrap_or_else(|| panic!("{name} not on lane {lane}: {show}"))["head"]
        .as_str()
        .unwrap()
        .to_string()
}

pub fn parents(v: &Value) -> Vec<String> {
    v["parents"]
        .as_array()
        .unwrap_or_else(|| panic!("no parents: {v}"))
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect()
}

/// `logParsed(id)`.
pub fn log(h: &Helper, id: &str) -> Vec<Value> {
    h.json(&format!("log {id}"))
        .as_array()
        .unwrap_or_else(|| panic!("log {id}"))
        .clone()
}

/// `catObject(hash)` succeeds: the object is in the local scope.
pub fn has_object(h: &Helper, hash: &str) -> bool {
    h.run(&format!("cat-object {hash}")).ok
}

/// The lanes of `bit lane list --json` by name.
pub fn lane_names(h: &Helper, extra: &str) -> Vec<String> {
    let v = h.json(&format!("lane list {extra}"));
    v["lanes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l["name"].as_str().map(String::from))
        .collect()
}

/// `expectCurrentLaneToBe(name)`.
pub fn current_lane(h: &Helper) -> String {
    h.json("lane list")["currentLane"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// `listRemoteLanesParsed()`: the lane names of `lane list --remote <R> --json`.
pub fn remote_lanes(h: &Helper) -> Vec<String> {
    lane_names(h, &format!("--remote {R}"))
}

/// The components tracked in `.bitmap` (keys not starting with `_` or `$`).
pub fn bitmap_components(h: &Helper) -> Vec<String> {
    h.bitmap()
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, v)| !k.starts_with('_') && !k.starts_with('$') && v.is_object())
        .map(|(k, _)| k.clone())
        .collect()
}

/// The workspace-relative directory of a tracked component (its `.bitmap` rootDir).
pub fn root_dir(h: &Helper, key: &str) -> String {
    h.bitmap()[key]["rootDir"]
        .as_str()
        .unwrap_or_else(|| panic!("{key} has no rootDir: {}", h.bitmap()))
        .to_string()
}

/// Add `name` → `dir` to the remotes of the bare scope `scope_dir` (`addRemoteScope(dir, scopePath)`).
pub fn connect_bare(scope_dir: &Path, name: &str, dir: &Path) {
    let p = scope_dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][name] = Value::String(format!("file://{}", dir.display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

/// `workspaceJsonc.addDefaultScope(scope)`.
pub fn set_default_scope(h: &Helper, scope: &str) {
    let text = h.read("workspace.jsonc");
    let i = text
        .find("\"defaultScope\"")
        .expect("defaultScope in workspace.jsonc");
    let start = i + text[i..].find(':').unwrap() + 1;
    let q1 = start + text[start..].find('"').unwrap();
    let q2 = q1 + 1 + text[q1 + 1..].find('"').unwrap();
    h.write(
        "workspace.jsonc",
        &format!("{}\"{scope}\"{}", &text[..q1], &text[q2 + 1..]),
    );
}

/// `setWorkspaceWithRemoteScope` + `populateComponents(n)` + `tag` + `export` on main.
pub fn exported_main(n: usize) -> Helper {
    let h = Helper::with_remote(R);
    populate(&h, n, "");
    h.bit("tag");
    h.bit("export");
    h
}

/// `reInitWorkspace()` + `addRemoteScope()`: a fresh workspace of the case connected to its remotes.
pub fn fresh(h: &Helper, name: &str) -> Helper {
    h.another_workspace(name, R)
}

/// workspace.jsonc text without its comments.
pub fn strip_jsonc(s: &str) -> String {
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

/// `workspaceJsonc.addPolicyToDependencyResolver(policy)`: merged into the dependency-resolver policy.
pub fn add_policy(h: &Helper, policy: Value) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    let dr = &mut v["teambit.dependencies/dependency-resolver"];
    if !dr.is_object() {
        *dr = json!({});
    }
    let p = &mut dr["policy"];
    if !p.is_object() {
        *p = json!({});
    }
    for (k, val) in policy.as_object().unwrap() {
        if !p[k].is_object() {
            p[k] = json!({});
        }
        for (dep, ver) in val.as_object().unwrap() {
            p[k][dep] = ver.clone();
        }
    }
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `npm.addFakeNpmPackage(name, version)`: `node_modules/<name>` with an empty index.js and a package.json.
pub fn add_fake_npm_package(h: &Helper, name: &str, version: &str) {
    h.write(&format!("node_modules/{name}/index.js"), "");
    h.write(
        &format!("node_modules/{name}/package.json"),
        &serde_json::to_string_pretty(&json!({"name": name, "version": version})).unwrap(),
    );
}
