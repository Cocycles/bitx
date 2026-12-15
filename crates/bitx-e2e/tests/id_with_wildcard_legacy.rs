//! Component ids with wildcards (e2e/flows/id-with-wildcard.e2e.ts): tag, remove, remove from the remote, export, reset,
//! checkout, diff and list with `*`/`**` patterns over utils/is/{string,type}, utils/fs/{read,write} and bar/foo.
//!
//! Already covered by status_deps.rs (section "e2e/flows/id-with-wildcard.e2e.ts"): tag (no match; only the matched
//! tagged), remove (no match; only the matched removed), untag (no match; only the matched reset), checkout (no match;
//! the number switched and the matched/unmatched versions), diff (no match; matched/unmatched shown), export (no match:
//! nothing exported). This file ports the rest.
//!
//! Translation notes: "should indicate the tagged/removed/untagged/exported components" is checked on the ids whose
//! state changed (staged, gone from `list`, new again, on the remote). `listRemoteScopeParsed` is
//! `bit list <remote> --json`; `bit list --local-scope --namespace "bar/*"` is `bit list "bar/*" --json` (bitx's
//! patterns are positional; it has no --local-scope/--namespace); `bit list <remote> --namespace "bar/*" --ids` is
//! `bit list <remote> "bar/*" --json`. `removeComponentFromRemote` is legacy's `bit delete <id> --silent --hard` with `BIT_FEATURES=hard-delete` (as its helper
//! runs it).

use crate::common;

use common::*;

const R: &str = "remote-scope";

fn ids(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            e.as_str()
                .map(str::to_string)
                .or_else(|| e["id"].as_str().map(str::to_string))
        })
        .map(|i| i.split('@').next().unwrap().to_string())
        .collect();
    out.sort();
    out
}

fn full(names: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = names.iter().map(|n| format!("{R}/{n}")).collect();
    v.sort();
    v
}

/// `bit <args> --json` without the harness's shell-glob emulation (`bar/*` would expand to `bar/foo.js`).
fn json_raw(h: &Helper, args: &[&str]) -> Value {
    let out = std::process::Command::new(bin())
        .current_dir(&h.ws)
        .args(args)
        .arg("--json")
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "bit {args:?} failed:\n{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_str(&text[text.find(['[', '{']).unwrap_or(0)..])
        .unwrap_or_else(|e| panic!("{e}: {text}"))
}

fn remote_ids(h: &Helper) -> Vec<String> {
    ids(&h.json(&format!("list {R}")))
}

/// adding components with various namespaces (`scopeAfterAdd`)
fn wildcard_workspace() -> Helper {
    let h = Helper::with_remote(R);
    h.write("utils/is/string/string.js", "module.exports = 'string';");
    h.write("utils/is/type/type.js", "module.exports = 'type';");
    h.write("utils/fs/read/read.js", "module.exports = 'read';");
    h.write("utils/fs/write/write.js", "module.exports = 'write';");
    h.bar_foo();
    h.bit("add utils/is/* -n utils/is");
    h.bit("add utils/fs/* -n utils/fs");
    h
}

/// tag with wildcard › when wildcard match some of the components › should indicate the tagged components
#[test]
fn tag_with_a_wildcard_tags_the_matched_ids() {
    let h = wildcard_workspace();
    h.bit(r#"tag "**/utils/is/*""#);
    let status = h.status();
    assert_eq!(
        ids(&status["stagedComponents"]),
        full(&["utils/is/string", "utils/is/type"]),
        "{status}"
    );
}

/// remove with wildcard › when wildcard match some of the components › should indicate the removed components
#[test]
fn remove_with_a_wildcard_removes_the_matched_ids() {
    let h = wildcard_workspace();
    h.bit("tag");
    assert_eq!(h.status()["stagedComponents"].as_array().unwrap().len(), 5);
    h.bit(r#"remove "**/utils/fs/*" --silent"#);
    assert_eq!(
        ids(&h.json("list")),
        full(&["bar/foo", "utils/is/string", "utils/is/type"])
    );
}

/// `removeComponentFromRemote(id)`: `delete <id> --silent --hard` with the hard-delete feature on.
fn remove_from_remote(h: &Helper, id: &str) -> Run {
    let mut c = std::process::Command::new(bin());
    c.current_dir(&h.ws)
        .args(["delete", id, "--silent", "--hard"])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .env("BIT_FEATURES", "hard-delete");
    let o = c.output().unwrap();
    Run {
        out: strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )),
        ok: o.status.success(),
    }
}

/// The workspace tagged and exported: the remote has all 5.
fn exported() -> Helper {
    let h = wildcard_workspace();
    h.bit("tag");
    h.bit("export");
    assert_eq!(remote_ids(&h).len(), 5);
    h
}

/// remove from remote with wildcard › when wildcard does not match any component › should throw NoIdMatchWildcard
#[test]
fn remove_from_remote_with_a_wildcard_matching_nothing_fails() {
    let h = exported();
    let r = remove_from_remote(&h, &format!("{R}/none/*"));
    assert!(!r.ok, "{}", r.out);
    let out = r.out;
    assert!(out.contains(&format!("{R}/none/*")), "{out}");
    assert_eq!(remote_ids(&h).len(), 5);
}

/// remove from remote with wildcard › when wildcard match some of the components › should indicate the removed
/// components; should remove only the matched components
#[test]
fn remove_from_remote_with_a_wildcard() {
    let h = exported();
    assert!(remove_from_remote(&h, &format!("{R}/utils/fs/*")).ok);
    assert_eq!(
        remote_ids(&h),
        full(&["bar/foo", "utils/is/string", "utils/is/type"])
    );
}

/// remove from remote with wildcard after removed locally › should indicate the removed components; should remove only
/// the matched components
#[test]
fn remove_from_remote_with_a_wildcard_after_removed_locally() {
    let h = exported();
    h.bit(&format!("remove {R}/** --silent"));
    assert_eq!(h.json("list").as_array().unwrap().len(), 0);
    assert!(remove_from_remote(&h, &format!("{R}/utils/fs/*")).ok);
    assert_eq!(
        remote_ids(&h),
        full(&["bar/foo", "utils/is/string", "utils/is/type"])
    );
}

/// export with wildcard › when wildcard match some of the components › should indicate the exported components; should
/// export only the matched components; should not export the non matched components
#[test]
fn export_with_a_wildcard_exports_only_the_matched() {
    let h = wildcard_workspace();
    h.bit("tag");
    h.bit(r#"export "*/fs/*""#);
    assert_eq!(remote_ids(&h), full(&["utils/fs/read", "utils/fs/write"]));
    assert_eq!(
        ids(&h.status()["stagedComponents"]),
        full(&["bar/foo", "utils/is/string", "utils/is/type"])
    );
}

/// untag with wildcard › when wildcard match some of the components › should indicate the untagged components
#[test]
fn reset_with_a_wildcard_resets_the_matched_ids() {
    let h = wildcard_workspace();
    h.bit("tag");
    h.bit(r#"reset "**/*/is/*""#);
    assert_eq!(
        ids(&h.status()["newComponents"]),
        full(&["utils/is/string", "utils/is/type"])
    );
}

/// list with wildcard › should list only the matched components; should not list unmatched components
#[test]
fn list_with_a_namespace_wildcard() {
    let h = wildcard_workspace();
    h.bit("tag");
    assert_eq!(ids(&json_raw(&h, &["list", "bar/*"])), full(&["bar/foo"]));
}

/// list remote with wildcard › should list only the matched components; should not list unmatched components
#[test]
fn list_remote_with_a_namespace_wildcard() {
    let h = wildcard_workspace();
    h.bit("tag");
    h.bit("export");
    assert_eq!(
        ids(&json_raw(&h, &["list", R, "bar/*"])),
        full(&["bar/foo"])
    );
}
