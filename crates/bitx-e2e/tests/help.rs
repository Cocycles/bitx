//! The top-level help: `bit --help` shows the one flow that fits where it runs (a Bit workspace, a repository with
//! packages that isn't one yet, neither); `bit help --all` lists every command grouped by workflow. And
//! `bit impact` works in a repository never initialized.

use crate::common;

use common::{bin, strip_ansi, Helper};
use std::path::Path;
use std::process::Command;

/// `bit <args>` in `dir` (with the case's HOME): its output, which must be a success.
fn bit_in(h: &Helper, dir: &Path, args: &[&str]) -> String {
    let home = h.root.join("home");
    let out = Command::new(bin())
        .current_dir(dir)
        .args(args)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("NO_COLOR", "1")
        .env("BITX_BIT_CLOUD", "off")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "bitx {} failed:\n{}{}",
        args.join(" "),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    strip_ansi(&format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A git repository (not a Bit workspace) with two npm packages, `b` using `a`'s `greet`; committed.
fn npm_repo(h: &Helper) -> std::path::PathBuf {
    let r = h.root.join("repo");
    let w = |rel: &str, s: &str| {
        std::fs::create_dir_all(r.join(rel).parent().unwrap()).unwrap();
        std::fs::write(r.join(rel), s).unwrap();
    };
    w(
        "package.json",
        r#"{ "name": "root", "private": true, "workspaces": ["packages/*"] }"#,
    );
    w(
        "packages/a/package.json",
        r#"{ "name": "@demo/a", "version": "1.0.0", "main": "index.ts" }"#,
    );
    w(
        "packages/a/index.ts",
        "export function greet(name: string): string { return 'hi ' + name; }\n",
    );
    w(
        "packages/b/package.json",
        r#"{ "name": "@demo/b", "version": "1.0.0", "main": "index.ts", "dependencies": { "@demo/a": "^1.0.0" } }"#,
    );
    w(
        "packages/b/index.ts",
        "import { greet } from '@demo/a';\nexport const b = () => greet('b');\n",
    );
    git(&r, &["init", "-q", "-b", "main"]);
    git(&r, &["add", "-A"]);
    git(&r, &["commit", "-qm", "init"]);
    r
}

#[test]
fn in_a_bitmap_workspace_the_workspace_flow() {
    let h = Helper::new();
    git(&h.ws, &["init", "-q"]);
    let out = bit_in(&h, &h.ws, &["--help"]);
    assert!(
        out.starts_with("bitx: software is a graph. Build it that way.\n\n"),
        "the title, alone in a workspace:\n{out}"
    );
    assert!(
        out.contains("\nws\n"),
        "header: the workspace's name alone on main:\n{out}"
    );
    for line in [
        "Get going",
        "Run an app",
        "Check changes",
        "Check it works",
        "Start a change",
        "Ship",
        "Stay in sync",
        "CI",
    ] {
        assert!(
            out.contains(&format!("\n  {line} ")),
            "no {line} row:\n{out}"
        );
    }
    assert!(
        out.contains("bitx lane create <name>")
            && out.contains("bitx snap")
            && out.contains("(or straight to main: bitx tag  bitx export)"),
        "on main without bitx CI, a change starts on a lane:\n{out}"
    );
    assert!(
        out.contains("bitx checkout head")
            && out.contains("(bitx app list)")
            && out.contains("checks every pull request"),
        "{out}"
    );
    assert!(
        out.contains("bitx validate")
            && out.contains("bitx lint · bitx check-types · bitx test · bitx build"),
        "{out}"
    );
    assert!(
        out.contains("bitx <command> --help · bitx help --all for every command"),
        "{out}"
    );
    assert!(
        !out.contains("cat-object") && !out.contains("Start:"),
        "the default page lists no groups:\n{out}"
    );
    // on a lane: snap, and merging main
    h.bit("lane create dev");
    let out = bit_in(&h, &h.ws, &["--help"]);
    assert!(
        out.contains("ws · lane my-scope/dev\n")
            && out.contains("bitx snap")
            && !out.contains("bitx tag")
            && out.contains("bitx lane merge main"),
        "{out}"
    );
    // `bit help` is the same page; a command's help is still clap's
    assert_eq!(bit_in(&h, &h.ws, &["help"]), out);
    // (`bit.exe` on Windows)
    assert!(usage(&bit_in(&h, &h.ws, &["help", "status"]), "status"));
    assert!(usage(&bit_in(&h, &h.ws, &["status", "--help"]), "status"));
}

#[test]
fn in_a_manifest_workspace_manifest_mode() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write(
        "package.json",
        r#"{ "name": "root", "private": true, "workspaces": ["packages/*"] }"#,
    );
    h.write(
        "packages/a/package.json",
        r#"{ "name": "a", "version": "1.0.0", "main": "index.js" }"#,
    );
    h.write("packages/a/index.js", "module.exports = 1;\n");
    std::fs::create_dir_all(h.ws.join("packages/a/sub")).unwrap();
    // from a subdirectory too, as any command finds its workspace
    let out = bit_in(&h, &h.ws.join("packages/a/sub"), &["--help"]);
    assert!(
        out.contains(
            "\nws · manifest mode\nNew packages in the workspace are picked up automatically.\n"
        ),
        "{out}"
    );
    assert!(
        out.contains("(versions written to your package.json)"),
        "{out}"
    );
    assert!(
        out.contains("bitx tag") && !out.contains("bitx snap"),
        "{out}"
    );
}

#[test]
fn in_a_repo_with_packages_impact_and_init() {
    let h = Helper::new();
    let repo = npm_repo(&h);
    let out = bit_in(&h, &repo.join("packages/a"), &["--help"]);
    assert!(
        out.contains("This repo isn't a Bit workspace yet. bitx found 2 packages."),
        "{out}"
    );
    assert!(
        out.contains("See what your changes break")
            && out.contains("bitx impact")
            && out.contains("(no setup needed)"),
        "{out}"
    );
    assert!(
        out.contains("bitx init")
            && out.contains("keeps your package.json")
            && out.contains("bitx ci init")
            && out.contains("checks every pull request (after bitx init)"),
        "{out}"
    );
    assert!(!out.contains("No workspace here."), "{out}");
}

#[test]
fn impact_needs_no_init() {
    let h = Helper::new();
    let repo = npm_repo(&h);
    std::fs::write(
        repo.join("packages/a/index.ts"),
        "export function greet(name: string, loud: boolean): string { return 'hi ' + name; }\n",
    )
    .unwrap();
    let r = serde_json::from_str::<serde_json::Value>(&bit_in(&h, &repo, &["impact", "--json"]))
        .unwrap_or_else(|e| panic!("impact --json: {e}"));
    assert!(
        r["seeds"].as_array().is_some_and(|s| s
            .iter()
            .any(|x| x.as_str().is_some_and(|x| x.contains("/a")))),
        "a's change is measured: {r:#}"
    );
    // nothing written into the repository
    let out = Command::new("git")
        .args(["status", "--porcelain", "--ignored"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "M packages/a/index.ts"
    );
    assert!(
        !repo.join(".bit").exists()
            && !repo.join(".git/bit").exists()
            && !repo.join("workspace.jsonc").exists()
    );
}

#[test]
fn outside_a_workspace_init_new_clone() {
    let h = Helper::new();
    let outside = h.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let out = bit_in(&h, &outside, &["--help"]);
    assert!(out.starts_with("bitx: software is a graph. Build it that way.\nUnderstand and manage your software: every app, service and library, how they connect, and what each change breaks.\n"), "{out}");
    assert!(out.contains("No workspace here."), "{out}");
    let cells = [
        "bitx init",
        "(here, in this folder)",
        "bitx new",
        "(bitx templates)",
        "bitx clone <workspace | component | scope | org>",
        "bitx clone --lane <org.scope/lane>",
    ];
    let at: Vec<usize> = cells
        .iter()
        .map(|c| out.find(c).unwrap_or_else(|| panic!("no {c}:\n{out}")))
        .collect();
    assert!(
        at.windows(2).all(|w| w[0] < w[1]),
        "init first, then new, then the clones:\n{out}"
    );
    assert!(
        !out.contains("This repo isn't") && !out.contains("Ship"),
        "{out}"
    );
    // a bare `bit` shows the same page (on stderr, clap's exit code for a missing command)
    let bare = Command::new(bin())
        .current_dir(&outside)
        .env("HOME", h.root.join("home"))
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert_eq!(bare.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bare.stderr).contains("No workspace here."));
}

#[test]
fn every_command_grouped_with_all() {
    let h = Helper::new();
    for args in [&["help", "--all"][..], &["--help", "--all"][..]] {
        let all = bit_in(&h, &h.ws, args);
        let headings = [
            "Start:",
            "Develop:",
            "Version & release:",
            "Lanes & merge:",
            "Dependencies & envs:",
            "CI:",
            "Workspace & config:",
            "Advanced & debug:",
        ];
        let at: Vec<usize> = headings
            .iter()
            .map(|g| {
                all.find(&format!("\n{g}\n"))
                    .unwrap_or_else(|| panic!("no {g} heading:\n{all}"))
            })
            .collect();
        assert!(
            at.windows(2).all(|w| w[0] < w[1]),
            "groups out of order:\n{all}"
        );
        assert!(
            all[at[1]..at[2]].contains("\n  compile ") && all[at[2]..at[3]].contains("\n  export "),
            "{all}"
        );
        assert!(
            all[at[7]..].contains("\n  cat-object ") && all[at[7]..].contains("\n  verify-scope "),
            "{all}"
        );
    }
    // left off the default page, still a command
    assert!(usage(
        &bit_in(&h, &h.ws, &["cat-object", "--help"]),
        "cat-object"
    ));
}

/// A workspace command where `bit init` hasn't run says what to do, by the same detection as the help's flows.
#[test]
fn not_a_workspace_errors_follow_the_flow() {
    let h = Helper::new();
    let home = h.root.join("home");
    let fails_in = |dir: &Path, args: &[&str]| {
        let out = Command::new(bin())
            .current_dir(dir)
            .args(args)
            .env("HOME", &home)
            .env("NO_COLOR", "1")
            .env("BITX_BIT_CLOUD", "off")
            .output()
            .unwrap();
        assert!(!out.status.success(), "bitx {} succeeded", args.join(" "));
        String::from_utf8_lossy(&out.stderr).to_string()
    };
    let repo = npm_repo(&h);
    for args in [&["status"][..], &["snap", "-m", "x"][..]] {
        let err = fails_in(&repo, args);
        assert!(err.contains("This repo isn't a Bit workspace yet: run `bitx init` (keeps your package.json). To see what your changes break first: `bitx impact`."), "{err}");
    }
    let outside = h.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let err = fails_in(&outside, &["status"]);
    assert!(err.contains("No Bit workspace here: `bitx init` to start one, or `bitx clone <workspace|component|scope|org>`."), "{err}");
}

/// The CI row (and, with bitx's CI, the Ship rows) follow the CI files already there.
#[test]
fn ci_rows_follow_the_ci_set_up() {
    let h = Helper::new();
    git(&h.ws, &["init", "-q"]);
    let page = |h: &Helper| bit_in(h, &h.ws, &["--help"]);
    h.write(
        ".github/workflows/test.yml",
        "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npm test\n",
    );
    let out = page(&h);
    assert!(
        out.contains("bitx ci init") && out.contains("adds checks to your existing pipeline"),
        "CI without Bit steps:\n{out}"
    );
    h.write(".github/workflows/bit.yml", "on: pull_request\njobs:\n  pr:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: bit-tasks/init@v2\n      - run: bit ci pr\n");
    let out = page(&h);
    assert!(
        out.contains("bitx ci init --migrate") && out.contains("move your Bit CI to bitx"),
        "the classic Bit CI:\n{out}"
    );
    h.write(".github/workflows/bit.yml", "on: pull_request\njobs:\n  bit:\n    runs-on: ubuntu-latest\n    steps:\n      - run: bitx ci run\n");
    let out = page(&h);
    assert!(
        !out.contains("\n  CI "),
        "bitx's CI is set up: no CI row:\n{out}"
    );
    assert!(
        out.contains("git checkout -b <branch>")
            && out.contains("push and open a pull request")
            && !out.contains("bitx snap"),
        "on main with bitx's CI, a git branch:\n{out}"
    );
    h.bit("lane create dev");
    let out = page(&h);
    assert!(
        out.contains("bitx snap")
            && out.contains("When ready")
            && out.contains("CI merges and tags"),
        "on a lane with bitx's CI:\n{out}"
    );
}

/// A workspace outside any git repository: lanes are the branches; no CI or pull-request rows.
#[test]
fn without_git_lanes_only() {
    let h = Helper::new();
    assert!(
        !h.ws.ancestors().any(|d| d.join(".git").exists()),
        "the case's workspace is in a git repository"
    );
    let out = bit_in(&h, &h.ws, &["--help"]);
    assert!(
        out.contains("bitx lane create <name>")
            && out.contains("(or straight to main: bitx tag  bitx export)"),
        "{out}"
    );
    assert!(
        !out.contains("\n  CI ")
            && !out.contains("pull request\n")
            && !out.contains("git checkout -b"),
        "{out}"
    );
    assert!(
        !out.contains("git init") && !out.contains("No git"),
        "no extra text without git:\n{out}"
    );
    // with git, the CI row is back
    git(&h.ws, &["init", "-q"]);
    let out = bit_in(&h, &h.ws, &["--help"]);
    assert!(out.contains("\n  CI "), "{out}");
}

/// Whether `out` is `cmd`'s help: `Usage: bitx <cmd>` (the name it runs as, on every platform).
fn usage(out: &str, cmd: &str) -> bool {
    out.contains(&format!("Usage: bitx {cmd}"))
}

/// Legacy's `bit -v`: the version, the same as `--version` and `-V`.
#[test]
fn dash_v_alone_prints_the_version() {
    let out = |a: &str| {
        std::process::Command::new(common::bin())
            .arg(a)
            .output()
            .unwrap()
    };
    let v = out("-v");
    assert!(v.status.success(), "{}", String::from_utf8_lossy(&v.stderr));
    assert_eq!(
        String::from_utf8_lossy(&v.stdout),
        String::from_utf8_lossy(&out("--version").stdout)
    );
}

/// Legacy's `start` and `run` flags the platform passes (Bit Cloud's workspaces: `bit start -p 3000 --use-source`)
/// are accepted, never an unknown-argument exit.
#[test]
fn legacy_start_and_run_flags_are_accepted() {
    for args in [
        vec!["start", "--use-source", "--help"],
        vec![
            "start",
            "--use-root-modules",
            "--show-internal-urls",
            "--help",
        ],
        vec!["run", "app", "--skip-watch", "--help"],
    ] {
        let o = std::process::Command::new(common::bin())
            .args(&args)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
}

/// `apply` is git's too: `bitx apply --help` (or `-h`) alone is Bit's apply (Bit Cloud's, from JSON), with its flags;
/// `bitx git apply --help` stays git's.
#[test]
fn apply_help_is_bits_and_git_apply_help_is_gits() {
    for flag in ["--help", "-h"] {
        let o = std::process::Command::new(common::bin())
            .args(["apply", flag])
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert!(
            usage(&out, "apply")
                && out.contains("--file")
                && out.contains("--skip-dependency-installation")
                && out.contains("bitx git apply"),
            "{flag}:\n{out}"
        );
    }
    // git's own help (its manual page, or its usage where no manual is installed): never Bit's
    let o = std::process::Command::new(common::bin())
        .args(["git", "apply", "-h"])
        .output()
        .unwrap();
    let out = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        out.contains("git apply") && !out.contains("--skip-dependency-installation"),
        "{out}"
    );
}
