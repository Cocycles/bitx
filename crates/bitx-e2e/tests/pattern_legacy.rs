//! `bit pattern` (e2e/commands/pattern.e2e.ts): which component ids a pattern matches in the workspace (`**`, names,
//! comma-separated lists, `!` exclusions) and, with `--remote`, in remote scopes. Assertions are on the ids
//! `bit pattern --json` returns (legacy's `json()` is what its `report()` prints, so the console checks - the listed
//! ids and "found N components" - become the id set and its size) and on exit codes.
//!
//! bitx has no `pattern` command yet ("bitx doesn't have \"pattern\" yet"), so every case is kept with
//! `#[ignore = "bitx missing: pattern"]`.

use crate::common;

use common::*;

const R: &str = "remote-scope";

/// `bit pattern "<p>" --json [flags]`: the matched ids, versions stripped, sorted.
fn matched(h: &Helper, pattern: &str, flags: &str) -> Vec<String> {
    let v = h.json(&format!("pattern \"{pattern}\" {flags}"));
    let mut ids: Vec<String> = v
        .as_array()
        .unwrap_or_else(|| panic!("pattern {pattern} --json is not an array: {v}"))
        .iter()
        .map(|e| {
            e.as_str()
                .map(str::to_string)
                .unwrap_or_else(|| e.to_string())
        })
        .map(|id| id.split('@').next().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

fn ids(names: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    v.sort();
    v
}

fn rid(name: &str) -> String {
    format!("{R}/{name}")
}

/// `setWorkspaceWithRemoteScope` + `populateComponents(n)`.
fn populated(n: usize) -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, n);
    h
}

// ------------------------------------------------------------------------------------------------------------------
// general pattern matching

/// pattern command › general pattern matching › should match all components with ** (and › should return JSON format
/// when using --json flag: an array of the 3 ids)
#[test]
fn double_star_matches_all() {
    let h = populated(3);
    assert_eq!(
        matched(&h, "**", ""),
        ids(&[&rid("comp1"), &rid("comp2"), &rid("comp3")])
    );
}

/// pattern command › general pattern matching › should match specific component by name
#[test]
fn a_name_matches_one() {
    let h = populated(3);
    assert_eq!(matched(&h, "comp1", ""), ids(&[&rid("comp1")]));
}

/// pattern command › general pattern matching › should match components with comma-separated patterns
#[test]
fn comma_separated_patterns() {
    let h = populated(3);
    assert_eq!(
        matched(&h, "**/comp1, **/comp3", ""),
        ids(&[&rid("comp1"), &rid("comp3")])
    );
}

/// pattern command › general pattern matching › should handle non-matching patterns gracefully (it fails)
#[test]
fn a_non_matching_pattern_fails() {
    let h = populated(3);
    h.fails("pattern non-existent-component");
}

// ------------------------------------------------------------------------------------------------------------------
// pattern exclusion with negation (!)

/// pattern command › pattern exclusion with negation (!) › basic exclusion patterns › should exclude comp1 when using
/// pattern "**, !**/comp1"
#[test]
fn exclusion_with_wildcards() {
    let h = populated(2);
    assert_eq!(matched(&h, "**, !**/comp1", ""), ids(&[&rid("comp2")]));
}

/// pattern command › pattern exclusion with negation (!) › full component ID exclusion › should exclude comp1 when
/// using pattern with just "!scope-name/comp1"
#[test]
fn exclusion_only_by_full_id() {
    let h = populated(2);
    assert_eq!(
        matched(&h, &format!("!{R}/comp1"), ""),
        ids(&[&rid("comp2")])
    );
}

/// pattern command › pattern exclusion with negation (!) › full component ID exclusion › should exclude both components
/// when using "!scope-name/comp1, !scope-name/comp2"
#[test]
fn excluding_every_component_matches_none() {
    let h = populated(2);
    assert_eq!(
        matched(&h, &format!("!{R}/comp1, !{R}/comp2"), ""),
        Vec::<String>::new()
    );
}

// ------------------------------------------------------------------------------------------------------------------
// pattern with --remote flag

/// `utils/is/{string,type}` and `utils/fs/read` (namespaces `utils/is`, `utils/fs`), tagged and exported.
fn remote_utils() -> Helper {
    let h = Helper::with_remote(R);
    h.write("utils/is/string/string.js", "");
    h.write("utils/is/type/type.js", "");
    h.write("utils/fs/read/read.js", "");
    h.bit("add utils/is/* -n utils/is");
    h.bit("add utils/fs/* -n utils/fs");
    h.bit("tag");
    h.bit("export");
    h
}

/// pattern command › pattern with --remote flag › should list all components from remote scope with **
#[test]
fn remote_double_star() {
    let h = remote_utils();
    assert_eq!(
        matched(&h, &format!("{R}/**"), "--remote"),
        ids(&[
            &rid("utils/is/string"),
            &rid("utils/is/type"),
            &rid("utils/fs/read")
        ])
    );
}

/// pattern command › pattern with --remote flag › should support wildcard exclusion patterns from remote
#[test]
fn remote_exclusion() {
    let h = remote_utils();
    assert_eq!(
        matched(&h, &format!("{R}/**, !{R}/utils/fs/*"), "--remote"),
        ids(&[&rid("utils/is/string"), &rid("utils/is/type")])
    );
}

/// pattern command › pattern with --remote flag › should throw error when pattern does not include scope name
#[test]
fn remote_pattern_without_a_scope_fails() {
    let h = remote_utils();
    h.fails("pattern invalid-pattern --remote");
}

/// pattern command › pattern with --remote flag › with multiple remote scopes › should list components from multiple
/// remote scopes
#[test]
fn remote_multiple_scopes() {
    let h = remote_utils();
    let another = "another-remote";
    h.remote(another);
    h.write("other/comp/comp.js", "");
    let wj = h.read("workspace.jsonc");
    let mut v: Value = serde_json::from_str(&strip_jsonc(&wj)).unwrap();
    v["teambit.workspace/variants"] = json!({ "other/comp": { "defaultScope": another } });
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
    h.bit("add other/comp");
    h.bit("tag");
    h.bit("export");
    assert_eq!(
        matched(&h, &format!("{R}/utils/is/*, {another}/**"), "--remote"),
        ids(&[
            &rid("utils/is/string"),
            &rid("utils/is/type"),
            &format!("{another}/comp")
        ])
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
