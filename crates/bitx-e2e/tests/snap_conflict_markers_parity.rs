//! Merge conflict markers left in a component's file: classic Bit's dependency detector can't parse the file, which
//! is a ParseErrors issue (a tag blocker), so `snap`/`tag` refuse until the conflict is resolved. Each case states
//! legacy's result.

use crate::common;
use crate::lane_support;

use common::*;
use lane_support::*;

/// comp3's file: six lines, the first and the last ones given (two edits that don't overlap, or the same line twice).
fn c3(top: &str, bottom: &str) -> String {
    format!("// top: {top}\nconst a = 1;\nconst b = 2;\nconst c = 3;\nconst d = 4;\nmodule.exports = () => 'comp3-{bottom}' + a + b + c + d;\n")
}

/// comp3 and comp4 snapped and exported on main; lane dev (exported) rewrites comp3 as `lane`; then a second
/// workspace on main (comp3 and comp4 imported, at `remote-scope/<name>`) runs `main`, snaps and exports. Returns
/// (the lane's workspace, main's workspace).
fn lane_then_main(lane: impl Fn(&Helper), main: impl Fn(&Helper)) -> (Helper, Helper) {
    let h = Helper::with_remote(R);
    h.write("comp3/index.js", &c3("base", "base"));
    h.write("comp4/index.js", "module.exports = () => 'comp4';\n");
    h.bit("add comp3");
    h.bit("add comp4");
    h.bit("snap -m main-1");
    h.bit("export");
    sw(&h, "lane create dev");
    lane(&h);
    h.bit("snap -m lane-1");
    h.bit("export");
    let m = h.another_workspace("ws-main", R);
    m.bit(&format!("import {R}/comp3 {R}/comp4 -x"));
    main(&m);
    m.bit("snap -m main-2");
    m.bit("export");
    (h, m)
}

/// comp3's issues in `status --json`.
fn issues_of(h: &Helper, name: &str) -> Vec<Value> {
    let st = h.status();
    st["componentsWithIssues"].as_array().unwrap().iter().filter(|c| c["id"].as_str().is_some_and(|i| i.contains(name))).flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default()).collect()
}

/// The lane and main changed the same line of comp3: `lane merge main` leaves conflict markers (bitx's default, as
/// `--manual`). Legacy: the file doesn't parse (a ParseErrors issue, a tag blocker), so `snap` refuses until the
/// conflict is resolved. bitx snaps the markers, and `export` + a merge to main ship them.
#[test]
fn snap_refuses_conflict_markers_left_by_merging_main() {
    let (h, _m) = lane_then_main(|h| h.write("comp3/index.js", &c3("base", "lane")), |m| m.write(&format!("{R}/comp3/index.js"), &c3("base", "main")));
    h.bit(&format!("lane merge {R}/main -x --manual"));
    assert!(h.read("comp3/index.js").contains("<<<<<<<"), "{}", h.read("comp3/index.js"));
    let out = h.fails("snap -m not-resolved");
    assert!(!out.is_empty());
    assert!(h.read("comp3/index.js").contains("<<<<<<<"));
}

/// A tracked component's file with conflict markers: `status` lists ParseErrors (legacy's data: file -> the parser's
/// message, a tag blocker), `snap` and `tag` refuse, `--ignore-issues ParseErrors` lets them through (as legacy), and
/// resolving the conflict clears it.
#[test]
fn conflict_markers_are_a_blocking_parse_error() {
    let h = Helper::new();
    h.write("comp1/index.ts", "export const x = 1;\n");
    h.bit("add comp1");
    h.bit("snap -m first");
    h.write("comp1/index.ts", "<<<<<<< ours\nexport const x = 2;\n=======\nexport const x = 3;\n>>>>>>> theirs\n");
    let issues = issues_of(&h, "comp1");
    let parse = issues.iter().find(|i| i["type"] == "ParseErrors").unwrap_or_else(|| panic!("no ParseErrors: {issues:?}"));
    assert_eq!(parse["isTagBlocker"], true);
    assert_eq!(parse["description"], "error found while parsing the file");
    assert!(parse["data"]["index.ts"].as_str().is_some_and(|m| m.contains("line: 1")), "{parse}");
    assert!(h.bit("status").contains("index.ts"));
    h.fails("snap -m conflicted");
    h.fails("tag -m conflicted");
    h.bit("snap -m anyway --ignore-issues ParseErrors");
    h.write("comp1/index.ts", "export const x = 3;\n");
    assert!(issues_of(&h, "comp1").iter().all(|i| i["type"] != "ParseErrors"));
    h.bit("snap -m resolved");
}

/// Not conflict markers to legacy's parser: a markdown setext underline (`=======`, .md isn't parsed - its detector
/// is a regex), a test fixture holding a conflicted file in a template literal after a regex with a backtick, `=======` as
/// JSX text, a stylesheet. `snap` goes through.
#[test]
fn markers_in_markdown_strings_and_styles_are_not_parse_errors() {
    let h = Helper::new();
    h.write("comp1/index.ts", "export const x = 1;\n");
    h.write("comp1/comp1.docs.md", "Comp1\n=======\n\nSome docs.\n");
    h.write("comp1/conflict.spec.ts", "export const esc = (s: string) => s.replace(/`/g, '');\nexport const conflicted = `a\n<<<<<<< ours\nb\n=======\nc\n>>>>>>> theirs\n`;\n");
    h.write("comp1/rule.tsx", "export const Rule = () => <pre>\n=======\n</pre>;\n");
    h.write("comp1/style.css", "<<<<<<< ours\n.a { color: red; }\n=======\n.a { color: blue; }\n>>>>>>> theirs\n");
    h.bit("add comp1");
    let issues = issues_of(&h, "comp1");
    assert!(issues.iter().all(|i| i["type"] != "ParseErrors"), "{issues:?}");
    h.bit("snap -m fine");
}
