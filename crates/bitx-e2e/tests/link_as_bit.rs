//! `bitx link --as bit`: a `bit` command that runs bitx, next to the bitx that ran; an existing `bit` that isn't
//! bitx's is left alone unless `--force`, which moves it aside as `bit-legacy`; `--remove` undoes both. Each case
//! uses a bin directory of its own (a `bitx` link to the binary under test in the case's directory, or `--dir`):
//! never the user's PATH or npm prefix.

use crate::common;

use common::*;
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(h: &Helper, exe: &Path, args: &[&str], env: &[(&str, &str)]) -> (bool, String) {
    let (code, out) = run_code(h, exe, args, env);
    (code == Some(0), out)
}

/// The exit code, and stdout and stderr together without colors.
fn run_code(h: &Helper, exe: &Path, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String) {
    let out = Command::new(exe)
        .args(args)
        .current_dir(&h.ws)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env("CI", "1")
        .env_remove("BITX_INVOKED_AS")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    (
        out.status.code(),
        strip_ansi(&format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )),
    )
}

/// The case's bin directory with `bitx` in it, linked to the binary under test (as `~/bin/bitx` would be).
#[cfg(unix)]
fn bin_dir(h: &Helper) -> PathBuf {
    let dir = h.root.join("bin");
    std::fs::create_dir_all(&dir).unwrap();
    symlink(bin(), dir.join("bitx")).unwrap();
    dir
}

/// The command words of `help --all` (and git and Bit's clone, remote and fetch, which bitx dispatches itself): what `<name> <word>` is a command reference to.
#[cfg_attr(not(unix), allow(dead_code))]
fn command_words(h: &Helper, exe: &Path) -> Vec<String> {
    let (_, all) = run(h, exe, &["help", "--all"], &[]);
    let mut words: Vec<String> = all
        .lines()
        .filter(|l| l.starts_with("  ") && l.as_bytes().get(2).is_some_and(u8::is_ascii_lowercase))
        .filter_map(|l| l.split_whitespace().next())
        .map(String::from)
        .collect();
    words.extend(["git", "help", "clone", "remote", "fetch"].map(String::from));
    words
}

/// Where `name <command>` (a known command word, a flag or `<…>`) starts in `text`, `name` a word of its own.
#[cfg_attr(not(unix), allow(dead_code))]
fn refs(text: &str, name: &str, words: &[String]) -> Vec<usize> {
    let pat = format!("{name} ");
    text.match_indices(&pat)
        .map(|(i, _)| i)
        .filter(|&i| {
            let before = text[..i].chars().next_back();
            let boundary = before.is_none_or(|c| !(c.is_alphanumeric() || "_-./@\\".contains(c)));
            let after = &text[i + pat.len()..];
            let word: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect();
            boundary && (after.starts_with('-') || after.starts_with('<') || words.contains(&word))
        })
        .collect()
}

/// Output with its `from <command>` references spelled `bitx`, and timings (`8 ms`, different run to run) left out.
#[cfg_attr(not(unix), allow(dead_code))]
fn normalized(text: &str, from: &str, words: &[String]) -> String {
    let mut out = text.to_string();
    for i in refs(text, from, words).into_iter().rev() {
        out.replace_range(i..i + from.len(), "bitx");
    }
    timeless(&out)
}

#[cfg_attr(not(unix), allow(dead_code))]
fn timeless(out: &str) -> String {
    let w: Vec<&str> = out.split_whitespace().collect();
    let timing = |i: usize| {
        w[i].chars().all(|c| c.is_ascii_digit() || c == '.')
            && matches!(w.get(i + 1), Some(&"ms") | Some(&"s"))
    };
    (0..w.len())
        .map(|i| if timing(i) { "<t>" } else { w[i] })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(unix)]
#[test]
fn bit_is_linked_next_to_the_bitx_that_ran_and_differs_from_bitx_only_in_the_name() {
    let h = Helper::new();
    // a new component: status hints at what's next
    h.bar_foo();
    let dir = bin_dir(&h);
    let (ok, out) = run(&h, &dir.join("bitx"), &["link", "--as", "bit"], &[]);
    assert!(ok, "{out}");
    assert_eq!(
        std::fs::read_link(dir.join("bit")).unwrap(),
        Path::new("bitx")
    );
    let (bit, bitx) = (dir.join("bit"), dir.join("bitx"));
    let words = command_words(&h, &bitx);
    assert!(
        words.iter().any(|w| w == "status") && words.iter().any(|w| w == "lane"),
        "{words:?}"
    );
    // help, a command's help, a workspace's status (with its hint), an unknown command (its suggestion), an error
    // naming a command to run, and the version: the same output but for the name, and the same exit code
    let cases: [(&[&str], &[&str]); 8] = [
        (&["--help"], &["<command> --help", "help --all"]),
        (&["help", "--all"], &["<command> --help"]),
        (&["clone", "--help"], &["clone <org.scope> [DIR]", "init"]),
        (&["status", "--help"], &["status [OPTIONS]"]),
        (&["status"], &["status ·", "tag   or", "snap"]),
        (&["stauts"], &["--help lists the commands", "git <command>"]),
        (&["show", "my-scope/nope"], &["show <scope/name> --remote"]),
        (&["--version"], &[]),
    ];
    for (args, says) in cases {
        let (bit_code, as_bit) = run_code(&h, &bit, args, &[]);
        let (bitx_code, as_bitx) = run_code(&h, &bitx, args, &[]);
        assert_eq!(
            bit_code, bitx_code,
            "{args:?}: exit codes\nas bit:\n{as_bit}\nas bitx:\n{as_bitx}"
        );
        // (both sides: `bit <command>` in text both print, legacy's `bit run-action`, reads the same either way)
        assert_eq!(
            normalized(&as_bit, "bit", &words),
            normalized(&as_bitx, "bit", &words),
            "{args:?}: only the name differs\nas bit:\n{as_bit}\nas bitx:\n{as_bitx}"
        );
        // as bit, every command it names is a bit command (bitx only where it means the product); as bitx, bitx
        assert!(
            refs(&as_bit, "bitx", &words).is_empty(),
            "{args:?}: as bit, a bitx command:\n{as_bit}"
        );
        for s in says {
            assert!(
                as_bit.contains(&format!("bit {s}")),
                "{args:?}: as bit, no `bit {s}`:\n{as_bit}"
            );
            assert!(
                as_bitx.contains(&format!("bitx {s}")),
                "{args:?}: as bitx, no `bitx {s}`:\n{as_bitx}"
            );
        }
        if args.ends_with(&["--help"]) && args.len() > 1 {
            assert!(
                as_bit.contains(&format!("Usage: bit {}", args[0]))
                    && as_bitx.contains(&format!("Usage: bitx {}", args[0])),
                "{args:?}\n{as_bit}"
            );
        }
    }
    // the hint and the suggestion say bit (the cases above checked they're there)
    let (_, status) = run(&h, &bit, &["status"], &[]);
    assert!(
        status.contains("next › bit tag   or   bit snap"),
        "{status}"
    );
    // the product's name stays: --version is bitx's
    let (_, version) = run(&h, &bit, &["--version"], &[]);
    assert!(version.starts_with("bitx "), "{version}");
    // machine-readable output is byte for byte the same, without any normalizing
    for args in [
        &["status", "--json"][..],
        &["list", "--json"],
        &["stauts", "--json"],
    ] {
        let a = run_code(&h, &bit, args, &[]);
        let b = run_code(&h, &bitx, args, &[]);
        assert_eq!(a, b, "{args:?}");
    }
    // BITX_INVOKED_AS names it where argv[0] can't (the Windows bit.cmd, npm's launcher)
    let (_, out) = run(
        &h,
        &bitx,
        &["status", "--help"],
        &[("BITX_INVOKED_AS", "bit")],
    );
    assert!(out.contains("Usage: bit status"), "{out}");
    let (_, out) = run(
        &h,
        &bit,
        &["status", "--help"],
        &[("BITX_INVOKED_AS", "bitx")],
    );
    assert!(out.contains("Usage: bitx status"), "{out}");
    // again: nothing to do
    let (ok, out) = run(&h, &dir.join("bitx"), &["link", "--as", "bit"], &[]);
    assert!(ok && out.contains("already"), "{out}");
    // removed, through the link itself too
    let (ok, out) = run(
        &h,
        &dir.join("bit"),
        &["link", "--as", "bit", "--remove"],
        &[],
    );
    assert!(ok, "{out}");
    assert!(std::fs::symlink_metadata(dir.join("bit")).is_err());
    assert!(dir.join("bitx").exists());
}

/// Any other name (a copy named `bit-dev`): bitx
#[cfg(unix)]
#[test]
fn another_name_reads_as_bitx() {
    let h = Helper::new();
    let dir = bin_dir(&h);
    symlink(bin(), dir.join("bit-dev")).unwrap();
    let (_, out) = run(&h, &dir.join("bit-dev"), &["status", "--help"], &[]);
    assert!(out.contains("Usage: bitx status"), "{out}");
}

#[cfg(unix)]
#[test]
fn an_existing_bit_is_left_alone_unless_forced_then_moved_aside_and_restored() {
    let h = Helper::new();
    let dir = bin_dir(&h);
    let legacy = "#!/bin/sh\necho classic bit\n";
    std::fs::write(dir.join("bit"), legacy).unwrap();
    let (ok, out) = run(&h, &dir.join("bitx"), &["link", "--as", "bit"], &[]);
    assert!(!ok && out.contains("--force"), "{out}");
    assert_eq!(std::fs::read_to_string(dir.join("bit")).unwrap(), legacy);
    let (ok, out) = run(
        &h,
        &dir.join("bitx"),
        &["link", "--as", "bit", "--force"],
        &[],
    );
    assert!(ok && out.contains("bit-legacy"), "{out}");
    assert_eq!(
        std::fs::read_to_string(dir.join("bit-legacy")).unwrap(),
        legacy
    );
    assert_eq!(
        std::fs::read_link(dir.join("bit")).unwrap(),
        Path::new("bitx")
    );
    // --remove takes bitx's bit away and puts the classic one back
    let (ok, out) = run(
        &h,
        &dir.join("bitx"),
        &["link", "--as", "bit", "--remove"],
        &[],
    );
    assert!(ok && out.contains("restored"), "{out}");
    assert_eq!(std::fs::read_to_string(dir.join("bit")).unwrap(), legacy);
    assert!(!dir.join("bit-legacy").exists());
    // a bit that isn't bitx's isn't removed
    let (ok, out) = run(
        &h,
        &dir.join("bitx"),
        &["link", "--as", "bit", "--remove"],
        &[],
    );
    assert!(!ok && out.contains("isn't bitx's"), "{out}");
    assert_eq!(std::fs::read_to_string(dir.join("bit")).unwrap(), legacy);
}

/// `--dir`: a directory without bitx in it gets a command that runs this binary
#[test]
fn dir_names_where_the_command_goes() {
    let h = Helper::new();
    let dir = h.root.join("elsewhere");
    std::fs::create_dir_all(&dir).unwrap();
    let r = h.run(&format!("link --as bit --dir {}", dir.display()));
    assert!(r.ok, "{}", r.out);
    // run as bit: the commands it names say bit (the Windows shim says so in BITX_INVOKED_AS)
    let bit = dir.join(if cfg!(windows) { "bit.cmd" } else { "bit" });
    if cfg!(windows) {
        let shim = std::fs::read_to_string(&bit).unwrap();
        assert!(
            shim.contains("SETLOCAL\r\nSET \"BITX_INVOKED_AS=bit\"\r\n"),
            "{shim}"
        );
    } else {
        assert_eq!(
            std::fs::canonicalize(&bit).unwrap(),
            std::fs::canonicalize(bin()).unwrap()
        );
    }
    let (ok, out) = run(&h, &bit, &["status", "--help"], &[]);
    assert!(ok && out.contains("Usage: bit status"), "{out}");
    let r = h.run(&format!("link --as bit --remove --dir {}", dir.display()));
    assert!(r.ok, "{}", r.out);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}
