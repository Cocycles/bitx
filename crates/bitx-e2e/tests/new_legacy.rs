//! `bit new` (e2e/harmony/new.e2e.ts): a workspace from a starter: `--load-from` a non-existing workspace,
//! a workspace-template aspect exported to a remote, running inside a workspace, and the react starter of
//! `teambit.react/react-env`.
//!
//! Translation notes:
//! - `helper.command.new(template, flags, name = 'my-workspace', cwd)` = `bit new <template> <name> <flags>`.
//! - `cleanWorkspace` (delete the workspace's content, no init): a fresh empty directory of the case.
//! - `addRemoteScope(…, isGlobal=true)` (for `bit new`, the remote registered in the global config): the remote
//!   connected to the starter workspace; the new workspace gets connected the same way before its `bit list`.
//! - `expectStatusToNotHaveIssues`: no `componentsWithIssues` / `invalidComponents` in `status --json`.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::path::Path;
use std::process::Command;

const R: &str = "remote";

/// `bit <args>` run in `dir` with the case's HOME.
fn bit_in(h: &Helper, dir: &Path, args: &[&str]) -> (bool, String) {
    fs::create_dir_all(dir).unwrap();
    let o = Command::new(bin())
        .current_dir(dir)
        .args(args)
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

fn json_in(h: &Helper, dir: &Path, args: &[&str]) -> Value {
    let (ok, out) = bit_in(h, dir, args);
    assert!(ok, "bit {args:?} failed in {}:\n{out}", dir.display());
    serde_json::from_str(&out[out.find(['[', '{']).unwrap_or(0)..])
        .unwrap_or_else(|e| panic!("{e}: {out}"))
}

fn expect_status_no_issues(h: &Helper, dir: &Path) {
    let status = json_in(h, dir, &["status", "--json"]);
    for key in ["componentsWithIssues", "invalidComponents"] {
        assert!(
            status[key].as_array().map_or(true, |a| a.is_empty()),
            "{key}: {status}"
        );
    }
}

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

fn add_ext_to_variant(h: &Helper, variant: &str, ext: &str, config: Value) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    if !v["teambit.workspace/variants"].is_object() {
        v["teambit.workspace/variants"] = json!({});
    }
    if !v["teambit.workspace/variants"][variant].is_object() {
        v["teambit.workspace/variants"][variant] = json!({});
    }
    v["teambit.workspace/variants"][variant][ext] = config;
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

#[test]
fn entering_a_non_existing_workspace_throws_a_descriptive_error() {
    let h = Helper::with_remote(R);
    let empty = h.root.join("empty");
    let (ok, out) = bit_in(
        &h,
        &empty,
        &[
            "new",
            "non-exist",
            "my-workspace",
            "--aspect",
            "non.exist/aspect",
            "--load-from",
            "/non/exist/workspace",
        ],
    );
    assert!(!ok, "{out}");
    assert!(
        out.contains(
            "\"/non/exist/workspace\" is not a valid Bit workspace, make sure the path is correct"
        ),
        "{out}"
    );
}

/// The starter `remote/react` (from the `standalone-starter` template, pointed at the exported `remote/comp1`)
/// exported, then `bit new react-workspace my-workspace --aspect remote/react` in an empty directory.
fn workspace_template_aspect() -> (Helper, std::path::PathBuf) {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    let starter = h.another_workspace("starter", R);
    starter.bit("create standalone-starter react");
    add_ext_to_variant(&starter, "*", "teambit.harmony/aspect", json!({}));
    starter.bit("install");
    let starter_path = format!("{R}/react/react.starter.ts");
    let content = starter.read(&starter_path).replace(
        "teambit.community/component-showcase",
        &format!("{R}/comp1"),
    );
    starter.write(&starter_path, &content);
    starter.bit("tag");
    starter.bit("export");
    let empty = h.root.join("empty");
    let (ok, out) = bit_in(
        &h,
        &empty,
        &[
            "new",
            "react-workspace",
            "my-workspace",
            "--aspect",
            &format!("{R}/react"),
        ],
    );
    assert!(ok, "bit new failed:\n{out}");
    (h, empty.join("my-workspace"))
}

#[test]
#[ignore = "bitx missing: the standalone-starter template, and bit new from a starter aspect exported to a remote"]
fn template_aspect_generates_a_workspace_importing_components_with_no_issues() {
    let (h, ws) = workspace_template_aspect();
    let list = json_in(&h, &ws, &["list", "--json"]);
    assert_eq!(list.as_array().map(|a| a.len()), Some(1), "{list}");
    expect_status_no_issues(&h, &ws);
}

#[test]
#[ignore = "bitx missing: the standalone-starter template, and bit new from a starter aspect exported to a remote"]
fn template_aspect_does_not_add_env_dependencies_to_workspace_jsonc() {
    let (_h, ws) = workspace_template_aspect();
    let v: Value = serde_json::from_str(&strip_jsonc(
        &fs::read_to_string(ws.join("workspace.jsonc")).unwrap(),
    ))
    .unwrap();
    let deps = &v["teambit.dependencies/dependency-resolver"]["policy"]["dependencies"];
    for p in ["@babel/runtime", "@types/jest", "@types/node"] {
        assert!(deps.get(p).is_none(), "{p} in {deps}");
    }
}

#[test]
fn running_inside_a_workspace_throws() {
    let h = Helper::new();
    h.fails("new react my-workspace --aspect teambit.react/react-env");
    assert!(!h.path("my-workspace").exists());
}

#[test]
#[ignore = "needs: bit.cloud (teambit.react/react-env, whose `react` workspace starter this is, is a bit.cloud component: @teambit/react.react-env isn't on npm)"]
fn new_react_workspace_status_is_clean() {
    let h = Helper::new();
    let e2e = h.root.join("e2e");
    let (ok, out) = bit_in(
        &h,
        &e2e,
        &[
            "new",
            "react",
            "local",
            "--aspect",
            "teambit.react/react-env",
        ],
    );
    assert!(ok, "bit new failed:\n{out}");
    expect_status_no_issues(&h, &e2e.join("local"));
}
