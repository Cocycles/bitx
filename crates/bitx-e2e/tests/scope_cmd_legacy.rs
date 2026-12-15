//! `bit scope` (e2e/harmony/scope-cmd.e2e.ts): `scope fork` (every component of a remote scope forked into a new
//! scope, recorded in `teambit.component/forking`), `scope rename` (new components renamed, `--refactor` rewriting
//! package names in code and workspace.jsonc keys, `--deprecate` for exported ones, the node_modules links moved),
//! `scope rename-owner`, and a fork whose components' paths nest.
//!
//! Translation notes:
//! - `forkScope` output "org.scope/compN": the forked ids in `list --json`.
//! - `showAspectConfig(id, aspect)`: the aspect's config in `show --json`, falling back to `.bitmap`.
//! - `setWorkspaceWithRemoteScope({ addRemoteScopeAsDefaultScope: false })`: default scope `my-scope`, the remote
//!   connected. `addDefaultScope(x)`: workspace.jsonc's `teambit.workspace/workspace.defaultScope`.
//! - `expectStatusToNotHaveIssues()`: `componentsWithIssues` empty.
//! - "should compile the renamed components": `node_modules/<pkg>/dist` exists (bitx compiles on link).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

fn strip_jsonc(s: &str) -> String {
    let mut out = String::new();
    let (mut in_str, mut esc) = (false, false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// `workspaceJsonc.read()`.

fn workspace_jsonc(h: &Helper) -> Value {
    let s = h.read("workspace.jsonc");
    serde_json::from_str(&strip_jsonc(&s)).unwrap_or_else(|e| panic!("workspace.jsonc: {e}\n{s}"))
}

fn edit_workspace_jsonc(h: &Helper, f: impl FnOnce(&mut Value)) {
    let mut v = workspace_jsonc(h);
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

fn set_default_scope(h: &Helper, scope: &str) {
    edit_workspace_jsonc(h, |v| {
        v["teambit.workspace/workspace"]["defaultScope"] = json!(scope)
    });
}

fn ids(h: &Helper) -> Vec<String> {
    let mut v: Vec<String> = h
        .json("list")
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            c["id"]
                .as_str()
                .unwrap()
                .split('@')
                .next()
                .unwrap()
                .to_string()
        })
        .collect();
    v.sort();
    v
}

/// `showAspectConfig`: the config of `aspect` on `id` - from `show --json`'s extensions, else `.bitmap`'s config.
fn aspect_config(h: &Helper, id: &str, aspect: &str) -> Value {
    let show = h.json(&format!("show {id}"));
    let ext = show
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["title"] == "extensions" || s["title"] == "configuration")
        .map(|s| s["json"].clone());
    if let Some(list) = ext.as_ref().and_then(|e| e.as_array()) {
        if let Some(e) = list
            .iter()
            .find(|e| e["name"] == aspect || e["id"] == aspect || e["extensionId"] == aspect)
        {
            return e["config"].clone();
        }
    }
    if let Some(v) = ext.as_ref().and_then(|e| e.get(aspect)) {
        return v.clone();
    }
    let name = id.rsplit('/').next().unwrap();
    h.bitmap()[name]["config"][aspect].clone()
}

/// bit scope fork › should show the forked components from the scope
#[test]
fn scope_fork_forks_every_component() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag");
    h.bit("export");
    let w = h.another_workspace("ws2", "my-scope");
    w.bit(&format!("scope fork {R} org.scope"));
    let got = ids(&w);
    for n in ["org.scope/comp1", "org.scope/comp2", "org.scope/comp3"] {
        assert!(got.iter().any(|i| i == n), "{got:?}");
    }
}

/// bit scope fork › bit show should show the original component in the fork section
#[test]
fn scope_fork_records_forked_from() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag");
    h.bit("export");
    let w = h.another_workspace("ws2", "my-scope");
    w.bit(&format!("scope fork {R} org.scope"));
    let fork = aspect_config(&w, "comp1", "teambit.component/forking");
    assert_eq!(fork["forkedFrom"]["scope"], R, "{fork}");
    assert_eq!(fork["forkedFrom"]["name"], "comp1", "{fork}");
}

fn renamed() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit(&format!("scope rename {R} new-scope"));
    h
}

/// bit scope rename › should rename the scope
#[test]
fn scope_rename_renames_the_components() {
    let h = renamed();
    assert_eq!(ids(&h), vec!["new-scope/comp1".to_string()]);
}

/// bit scope rename › should delete the old link to node_modules
#[test]
fn scope_rename_deletes_the_old_link() {
    let h = renamed();
    assert!(!h.path(&format!("node_modules/@{R}/comp1")).exists());
}

/// bit scope rename › should create a new link to node_modules
#[test]
fn scope_rename_creates_the_new_link() {
    let h = renamed();
    assert!(h.path("node_modules/@new-scope/comp1").is_dir());
}

/// bit scope rename › should compile the renamed components
#[test]
fn scope_rename_compiles_the_renamed_components() {
    let h = renamed();
    assert!(h.path("node_modules/@new-scope/comp1/dist").is_dir());
}

fn renamed_refactor() -> Helper {
    let h = Helper::new();
    h.remote(R);
    h.populate_in("my-scope", 3);
    edit_workspace_jsonc(&h, |v| v["my-scope/comp2"] = json!({}));
    h.bit(&format!("scope rename my-scope {R} --refactor"));
    h
}

/// bit scope rename --refactor › should change the package name in the component files
#[test]
fn scope_rename_refactor_changes_package_names_in_code() {
    let h = renamed_refactor();
    let c = h.read(&format!("{R}/comp2/index.js"));
    assert!(!c.contains("my-scope"), "{c}");
    assert!(c.contains(R), "{c}");
}

/// bit scope rename --refactor › should also change the aspect-id in the workspace.jsonc
#[test]
fn scope_rename_refactor_changes_workspace_jsonc_keys() {
    let h = renamed_refactor();
    let w = workspace_jsonc(&h);
    assert!(w.get(format!("{R}/comp2")).is_some(), "{w}");
    assert!(w.get("my-scope/comp2").is_none(), "{w}");
}

fn renamed_some_exported() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 3);
    h.bit("tag comp3 --skip-auto-tag");
    h.bit("export");
    h.bit(&format!("scope rename {R} my-scope --refactor --deprecate"));
    h
}

/// bit scope rename, some components are exported some are new › should deprecate the exported one (comp3)
#[test]
fn scope_rename_deprecates_the_exported_one() {
    let h = renamed_some_exported();
    let d = aspect_config(&h, &format!("{R}/comp3"), "teambit.component/deprecation");
    assert_eq!(d["deprecate"], true, "{d}");
    assert_eq!(d["newId"]["name"], "comp3", "{d}");
    assert_eq!(d["newId"]["scope"], "my-scope", "{d}");
}

/// bit scope rename, some components are exported some are new › should rename the new ones
#[test]
fn scope_rename_renames_the_new_ones() {
    let h = renamed_some_exported();
    let mut want = vec![
        "my-scope/comp1".to_string(),
        "my-scope/comp2".into(),
        "my-scope/comp3".into(),
        format!("{R}/comp3"),
    ];
    want.sort();
    assert_eq!(ids(&h), want);
}

/// bit scope rename, some components are exported some are new › bit status should not have issues
#[test]
fn scope_rename_leaves_no_issues() {
    let h = renamed_some_exported();
    let s = h.status();
    assert!(
        s["componentsWithIssues"]
            .as_array()
            .map_or(true, Vec::is_empty),
        "{s}"
    );
}

/// bit scope rename, some components are exported some are new › bit status should show 3 new components and one
/// modified (comp3 due to deprecation)
#[test]
fn scope_rename_three_new_one_modified() {
    let h = renamed_some_exported();
    let s = h.status();
    assert_eq!(s["newComponents"].as_array().map(Vec::len), Some(3), "{s}");
    assert_eq!(
        s["modifiedComponents"].as_array().map(Vec::len),
        Some(1),
        "{s}"
    );
}

fn renamed_owner() -> Helper {
    let h = Helper::with_remote(R);
    set_default_scope(&h, "old-org.my-scope");
    h.populate_in("old-org.my-scope", 2);
    h.bit("scope set old-org.my-scope1 comp1");
    h.bit("scope set old-org.my-scope2 comp2");
    h.bit("scope rename-owner old-org new-org");
    h
}

/// bit scope rename-owner › should rename the default-scope in workspace.jsonc
#[test]
fn rename_owner_renames_the_default_scope() {
    let h = renamed_owner();
    assert_eq!(
        workspace_jsonc(&h)["teambit.workspace/workspace"]["defaultScope"],
        "new-org.my-scope"
    );
}

/// bit scope rename-owner › should rename the scope of the components
#[test]
fn rename_owner_renames_the_components_scopes() {
    let h = renamed_owner();
    assert_eq!(
        ids(&h),
        vec![
            "new-org.my-scope1/comp1".to_string(),
            "new-org.my-scope2/comp2".into()
        ]
    );
}

/// bit scope rename-owner › should delete the old link to node_modules
#[test]
fn rename_owner_deletes_the_old_links() {
    let h = renamed_owner();
    assert!(!h.path("node_modules/@old-org/my-scope1.comp1").exists());
    assert!(!h.path("node_modules/@old-org/my-scope2.comp2").exists());
}

/// bit scope rename-owner › should create a new link to node_modules
#[test]
fn rename_owner_creates_the_new_links() {
    let h = renamed_owner();
    assert!(h.path("node_modules/@new-org/my-scope1.comp1").is_dir());
    assert!(h.path("node_modules/@new-org/my-scope2.comp2").is_dir());
}

/// bit scope rename-owner › should compile the renamed components
#[test]
fn rename_owner_compiles_the_renamed_components() {
    let h = renamed_owner();
    assert!(h
        .path("node_modules/@new-org/my-scope1.comp1/dist")
        .is_dir());
}

/// bit scope fork when the paths of two components conflicting › should not throw an error about a component is
/// nested in another component dir
#[test]
fn scope_fork_with_nested_paths() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.write("comp1/ui/index.js", "");
    w.bit("add comp1/ui --id comp1/ui");
    w.bit("tag");
    w.bit("export");
    let w3 = h.another_workspace("ws3", "my-scope");
    w3.bit(&format!("scope fork {R} org.scope -x"));
}
