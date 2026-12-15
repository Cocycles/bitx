//! Legacy Bit's short flags and flag spellings that bitx accepts the same way (legacy 2.2.164 `<cmd> --help`): a
//! help assertion per command for the visible ones, a parse (or the behaviour) for the hidden ones.

use crate::common;

use common::*;

const R: &str = "remote-scope";

/// `<cmd> --help` lists each `-x, --long` pair.
fn help_has(h: &Helper, cmd: &str, pairs: &[&str]) {
    let out = strip_ansi(&h.bit(&format!("{cmd} --help")));
    for p in pairs {
        assert!(out.contains(p), "bit {cmd} --help has no \"{p}\":\n{out}");
    }
}

/// A run clap accepted (whatever the command made of it afterwards).
fn parses(h: &Helper, line: &str) {
    let r = h.run(line);
    assert!(
        !r.out.contains("unexpected argument") && !r.out.contains("unrecognized"),
        "bit {line}: {}",
        r.out
    );
}

#[test]
fn visible_short_flags_match_legacy() {
    let h = Helper::new();
    help_has(
        &h,
        "status",
        &["-j, --json", "-w, --warnings", "-l, --updates"],
    );
    help_has(
        &h,
        "list",
        &["-s, --scope", "-j, --json", "-n, --namespace", "-i, --ids"],
    );
    help_has(&h, "show", &["-l, --legacy"]);
    help_has(&h, "import", &["-o, --objects", "-O, --override"]);
    help_has(&h, "login", &["-p, --port"]);
    help_has(&h, "lane create", &["-s, --scope"]);
    help_has(&h, "lane import", &["-p, --pattern"]);
    help_has(&h, "lane merge-move", &["-s, --scope"]);
    help_has(&h, "deps set", &["-o, --optional"]);
    help_has(&h, "app list", &["-j, --json"]);
    help_has(
        &h,
        "stash load",
        &[
            "-r, --auto-merge-resolve",
            "--manual",
            "--force-ours",
            "--force-theirs",
        ],
    );
    help_has(
        &h,
        "log",
        &["-o, --one-line", "-f, --full-hash", "-m, --full-message"],
    );
    help_has(
        &h,
        "reset",
        &[
            "-a, --all",
            "-f, --force",
            "-s, --silent",
            "--never-exported",
        ],
    );
}

#[test]
fn hidden_legacy_flags_parse() {
    let h = Helper::new();
    h.bar_foo();
    h.bit("tag bar/foo");
    h.bit("cat-component bar/foo -j");
    parses(&h, "lane merge-abort -x");
    parses(&h, "log bar/foo --show-hidden");
    // legacy refuses lane merge's deprecated --ours/--theirs with a pointer to --auto-merge-resolve
    let out = h.fails("lane merge main --ours");
    assert!(out.contains("--auto-merge-resolve"), "{out}");
}

/// `list --ids`: the ids with their versions as a JSON array (one line; indented with --json)
#[test]
fn list_ids() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.write("bar2/foo2.js", FOO_FIXTURE);
    h.bit("add bar2 -i bar/foo2");
    h.bit("tag bar/foo");
    let out = h.bit("list --ids");
    let ids: Vec<String> =
        serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(
        ids,
        vec![format!("{R}/bar/foo@0.0.1"), format!("{R}/bar/foo2")]
    );
    assert_eq!(out.trim().lines().count(), 1, "{out}");
    let j = h.json("list -i");
    assert_eq!(
        j,
        serde_json::json!([format!("{R}/bar/foo@0.0.1"), format!("{R}/bar/foo2")])
    );
}

/// `log --one-line`: a line per version (newest first), the hash cut to 9 characters unless --full-hash; the tag
/// and the message's first line (all of it with --full-message)
#[test]
fn log_one_line() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag bar/foo -m first");
    h.write("bar/foo.js", "module.exports = () => 'v2';");
    h.bit("tag bar/foo -m \"second\nmore lines\"");
    let out = strip_ansi(&h.bit("log bar/foo --one-line"));
    let lines: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 2, "{out}");
    assert!(
        lines[0].contains(" 0.0.2 ") && lines[0].ends_with("second"),
        "{out}"
    );
    assert!(
        lines[1].contains(" 0.0.1 ") && lines[1].ends_with("first"),
        "{out}"
    );
    let hash = lines[0].split_whitespace().next().unwrap();
    assert_eq!(hash.len(), 9, "{out}");
    let full = strip_ansi(&h.bit("log bar/foo -o -f -m"));
    assert_eq!(full.split_whitespace().next().unwrap().len(), 40, "{full}");
    assert!(full.contains("more lines"), "{full}");
}

/// `log --remote` (`-r`): the history the remote scope has, as legacy prints it - the local scope's versions not
/// exported yet aren't in it
#[test]
fn log_remote_shows_the_remote_scope_history() {
    let h = Helper::with_remote(R);
    h.bar_foo();
    h.bit("tag bar/foo -m first");
    h.bit("export");
    h.write("bar/foo.js", "module.exports = () => 'v2';");
    h.bit("tag bar/foo -m second");
    let out = strip_ansi(&h.bit(&format!("log {R}/bar/foo --remote")));
    assert!(
        out.contains("tag 0.0.1 (") && out.contains("      first") && out.contains("date: "),
        "{out}"
    );
    assert!(
        !out.contains("0.0.2") && !out.contains("second"),
        "not exported yet:\n{out}"
    );
    // the id as the workspace knows it, and -r
    let out = strip_ansi(&h.bit("log bar/foo -r -o"));
    assert_eq!(
        out.lines().filter(|l| !l.trim().is_empty()).count(),
        1,
        "{out}"
    );
    assert!(
        out.contains(" 0.0.1 ") && out.trim_end().ends_with("first"),
        "{out}"
    );
    let j = h.json("log bar/foo --remote");
    assert_eq!(j.as_array().map(|a| a.len()), Some(1), "{j}");
    assert_eq!(j[0]["tag"], "0.0.1", "{j}");
    // locally: both
    assert!(h.bit("log bar/foo").contains("0.0.2"));
    // piped: no colour; --one-line cuts the hash unless --full-hash (and --show-hidden is accepted)
    let raw = h.bit("log bar/foo -r");
    assert!(!raw.contains('\x1b'), "{raw:?}");
    let short = h.bit("log bar/foo -r -o");
    assert_eq!(short.split_whitespace().next().unwrap().len(), 9, "{short}");
    let full = h.bit("log bar/foo -r -o -f -m --show-hidden");
    assert_eq!(full.split_whitespace().next().unwrap().len(), 40, "{full}");
    // a component the remote doesn't have: said, and a failure
    let out = h.fails(&format!("log {R}/bar/nope --remote"));
    assert!(
        out.contains(&format!("no history on {R} for {R}/bar/nope")),
        "{out}"
    );
}

/// `bit lane` without a sub-command lists the lanes, with `lane list`'s flags (legacy)
#[test]
fn lane_without_sub_command_lists() {
    let h = Helper::new();
    h.bit("lane create dev");
    let j = h.json("lane");
    assert!(j.to_string().contains("dev"), "{j}");
    let out = strip_ansi(&h.bit("lane -d"));
    assert!(out.contains("dev"), "{out}");
    assert!(strip_ansi(&h.bit("lane")).contains("dev"));
}
