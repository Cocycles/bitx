//! `impact` in a fresh clone whose local scope has none of the components' objects yet (a CI checkout, `--offline`):
//! the dependents are still what the files import, not "nothing uses them".

use crate::common;

use common::Helper;
use std::process::Command;

fn git(h: &Helper, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(&h.ws)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
}

#[test]
fn a_fresh_clone_counts_the_dependents_its_files_import() {
    let h = Helper::with_remote("fresh-scope");
    // comp1 uses comp2
    h.populate_in("fresh-scope", 2);
    h.bit("compile");
    h.bit("tag -m initial");
    h.bit("export");
    h.write(".gitignore", ".bit/\nnode_modules/\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    let changed = format!("{}\n// changed\n", h.read("comp2/index.js"));
    h.write("comp2/index.js", &changed);
    let warm = common::strip_ansi(&h.bit("impact --base HEAD --offline"));
    assert!(warm.contains("1 component uses it"), "{warm}");
    // the clone's local scope has none of the objects
    std::fs::remove_dir_all(h.ws.join(".bit")).unwrap();
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline"));
    assert!(out.contains("1 component uses it") && !out.contains("nothing outside these changes uses"), "{out}");
    assert!(out.contains("comp1"), "{out}");
}

/// The dependencies read from a pending component's files are `impact`'s only: in a workspace with a pending and a
/// local component, status reports no cycle through the pending ones and nothing else changes.
#[test]
fn a_pending_components_file_dependencies_stay_out_of_status() {
    let h = Helper::with_remote("mixed-scope");
    h.populate_in("mixed-scope", 2);
    h.bit("compile");
    h.bit("tag -m initial");
    h.bit("export");
    std::fs::remove_dir_all(h.ws.join(".bit")).unwrap();
    // comp2 now requires comp1 (which requires comp2): a cycle, but only through components pending import
    h.write("comp2/index.js", "const comp1 = require('@mixed-scope/comp1');\nmodule.exports = () => 'comp2' + typeof comp1;\n");
    // a local component next to them
    h.write("comp3/index.js", "const comp2 = require('@mixed-scope/comp2');\nmodule.exports = () => 'comp3 and ' + comp2();\n");
    h.bit("add comp3");
    let st = common::strip_ansi(&h.run("status").out);
    assert!(!st.to_lowercase().contains("circular"), "{st}");
    let json = h.json("status");
    assert!(json["circularDependencies"].as_array().is_some_and(|a| a.is_empty()) && !json.to_string().contains("CircularDependencies"), "{json}");
    assert_eq!(json["importPendingComponents"].as_array().map(|a| a.len()), Some(2), "{json}");
    // impact still counts comp1 as using comp2
    let out = common::strip_ansi(&h.bit("impact mixed-scope/comp2 --offline"));
    assert!(out.contains("comp1"), "{out}");
    assert!(json["autoTagPendingComponents"].as_array().is_none_or(|a| a.is_empty()), "{json}");
    // (named, its version not local: said, next to the dependents)
    assert!(out.contains("not measured") && out.contains("mixed-scope/comp2@0.0.1"), "{out}");
}

/// `impact --offline` (no --base) in a fresh clone whose local scope has none of the versions .bitmap records: what
/// changed since them can't be read, so it says that and how to fetch them - never "nothing changed", in its JSON
/// neither. Once fetched, the change shows.
#[test]
fn offline_impact_without_the_recorded_versions_never_says_nothing_changed() {
    let h = Helper::with_remote("offline-scope");
    h.populate_in("offline-scope", 2);
    h.bit("compile");
    h.bit("tag -m initial");
    h.bit("export");
    // a fresh clone: the local scope empty (its remotes kept)
    let scope_json = std::fs::read_to_string(h.ws.join(".bit/scope.json")).unwrap();
    std::fs::remove_dir_all(h.ws.join(".bit")).unwrap();
    std::fs::create_dir_all(h.ws.join(".bit/objects")).unwrap();
    std::fs::write(h.ws.join(".bit/scope.json"), scope_json).unwrap();
    h.write("comp2/index.js", &format!("{}\n// changed\n", h.read("comp2/index.js")));

    let r = h.run("impact --offline");
    let out = common::strip_ansi(&r.out);
    assert!(!r.ok && !out.contains("nothing changed"), "{out}");
    assert!(out.contains("can't tell what changed") && out.contains("aren't in the local scope") && out.contains("offline-scope/comp2@0.0.1"), "{out}");
    assert!(out.contains("without --offline") && out.contains("import"), "says how to fetch them: {out}");
    let r = h.run("impact --offline --json");
    assert!(!r.ok && r.out.contains("can't tell what changed"), "{}", r.out);

    // fetched: the change is measured
    h.bit("import");
    let out = common::strip_ansi(&h.bit("impact --offline"));
    assert!(out.contains("offline-scope/comp2") && !out.contains("nothing changed") && !out.contains("not measured"), "{out}");
}
