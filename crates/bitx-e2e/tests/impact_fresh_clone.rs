//! `impact` in a fresh clone whose local scope has none of the components' objects yet (a CI checkout, `--offline`):
//! the dependents are still what the files import, not "nothing uses them".

mod common;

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
