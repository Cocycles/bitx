//! `bitx link --as bit`: a `bit` command that runs bitx, next to the bitx that ran; an existing `bit` that isn't
//! bitx's is left alone unless `--force`, which moves it aside as `bit-legacy`; `--remove` undoes both. Each case
//! uses a bin directory of its own (a `bitx` link to the binary under test in the case's directory, or `--dir`):
//! never the user's PATH or npm prefix.

mod common;

use common::*;
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(h: &Helper, exe: &Path, args: &[&str], env: &[(&str, &str)]) -> (bool, String) {
    let out = Command::new(exe)
        .args(args)
        .current_dir(&h.ws)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env("CI", "1")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    (out.status.success(), strip_ansi(&format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))))
}

/// The case's bin directory with `bitx` in it, linked to the binary under test (as `~/bin/bitx` would be).
#[cfg(unix)]
fn bin_dir(h: &Helper) -> PathBuf {
    let dir = h.root.join("bin");
    std::fs::create_dir_all(&dir).unwrap();
    symlink(bin(), dir.join("bitx")).unwrap();
    dir
}

#[cfg(unix)]
#[test]
fn bit_is_linked_next_to_the_bitx_that_ran_and_behaves_exactly_as_bitx() {
    let h = Helper::new();
    let dir = bin_dir(&h);
    let (ok, out) = run(&h, &dir.join("bitx"), &["link", "--as", "bit"], &[]);
    assert!(ok, "{out}");
    assert_eq!(std::fs::read_link(dir.join("bit")).unwrap(), Path::new("bitx"));
    // the same program under another name: the same output, byte for byte
    for args in [&["--help"][..], &["help", "--all"], &["clone", "--help"], &["status"], &["--version"]] {
        // timings (`8 ms`) differ run to run
        let timeless = |(ok, out): (bool, String)| {
            let w: Vec<&str> = out.split_whitespace().collect();
            let timing = |i: usize| w[i].chars().all(|c| c.is_ascii_digit() || c == '.') && matches!(w.get(i + 1), Some(&"ms") | Some(&"s"));
            (ok, (0..w.len()).map(|i| if timing(i) { "<t>" } else { w[i] }).collect::<Vec<_>>().join(" "))
        };
        let as_bit = timeless(run(&h, &dir.join("bit"), args, &[]));
        let as_bitx = timeless(run(&h, &dir.join("bitx"), args, &[]));
        assert_eq!(as_bit, as_bitx, "{args:?}");
    }
    // again: nothing to do
    let (ok, out) = run(&h, &dir.join("bitx"), &["link", "--as", "bit"], &[]);
    assert!(ok && out.contains("already"), "{out}");
    // removed, through the link itself too
    let (ok, out) = run(&h, &dir.join("bit"), &["link", "--as", "bit", "--remove"], &[]);
    assert!(ok, "{out}");
    assert!(std::fs::symlink_metadata(dir.join("bit")).is_err());
    assert!(dir.join("bitx").exists());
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
    let (ok, out) = run(&h, &dir.join("bitx"), &["link", "--as", "bit", "--force"], &[]);
    assert!(ok && out.contains("bit-legacy"), "{out}");
    assert_eq!(std::fs::read_to_string(dir.join("bit-legacy")).unwrap(), legacy);
    assert_eq!(std::fs::read_link(dir.join("bit")).unwrap(), Path::new("bitx"));
    // --remove takes bitx's bit away and puts the classic one back
    let (ok, out) = run(&h, &dir.join("bitx"), &["link", "--as", "bit", "--remove"], &[]);
    assert!(ok && out.contains("restored"), "{out}");
    assert_eq!(std::fs::read_to_string(dir.join("bit")).unwrap(), legacy);
    assert!(!dir.join("bit-legacy").exists());
    // a bit that isn't bitx's isn't removed
    let (ok, out) = run(&h, &dir.join("bitx"), &["link", "--as", "bit", "--remove"], &[]);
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
    if cfg!(windows) {
        let shim = std::fs::read_to_string(dir.join("bit.cmd")).unwrap();
        assert!(!shim.contains("BITX_INVOKED_AS"), "{shim}");
    } else {
        assert_eq!(std::fs::canonicalize(dir.join("bit")).unwrap(), std::fs::canonicalize(bin()).unwrap());
        assert_eq!(run(&h, &dir.join("bit"), &["--help"], &[]), run(&h, &bin(), &["--help"], &[]));
    }
    let r = h.run(&format!("link --as bit --remove --dir {}", dir.display()));
    assert!(r.ok, "{}", r.out);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
}
