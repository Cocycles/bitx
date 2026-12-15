//! `bitx update`: the outdated dependencies, a picker for which to update (legacy's enquirer multiselect),
//! the new ranges written, then an install.

use bit_core::program::BIT;
use std::io::{IsTerminal, Read, Write};

use anyhow::Result;
use bit_core::update::{Bump, Outdated};
use bit_core::workspace::Workspace;

use crate::pretty::Style;

pub fn update(patterns: &[String], yes: bool, bump: Bump) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    anyhow::ensure!(!ws.is_manifest_mode(), "{BIT} update works in a .bitmap workspace; in a manifest workspace, change the ranges in package.json and run {BIT} install");
    let st = Style::detect();
    // "a,b c" → a, b, c (legacy splitPatterns)
    let patterns: Vec<String> = patterns
        .iter()
        .flat_map(|p| p.split([',', ' ']))
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();
    let prog = crate::progress_view::Progress::start("update");
    let found = bit_core::update::outdated(&ws, &patterns, bump);
    prog.finish();
    let found = found?;
    if found.is_empty() {
        println!(
            " {} {}",
            st.green("✓"),
            if patterns.is_empty() {
                "no outdated dependencies found"
            } else {
                "no outdated dependencies match the patterns"
            }
        );
        if bump == Bump::Semver {
            println!("   to find versions outside the current ranges, drop --semver");
        }
        return Ok(());
    }
    let picked: Vec<Outdated> = if yes {
        found
    } else if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        match pick(&found, &st)? {
            Some(p) => p,
            None => return Ok(()),
        }
    } else {
        // nothing to ask: the list, and how to apply it
        let rendered = rows(&found, &st);
        for (ctx, items) in groups(&found) {
            println!("  {}", st.cyan(&ctx));
            for i in items {
                println!("    {}", rendered[i]);
            }
        }
        println!("\n {} run with --yes to update them all, or name the packages: {BIT} update <pattern> --yes", st.dim("·"));
        return Ok(());
    };
    if picked.is_empty() {
        println!(" {} nothing picked", st.dim("·"));
        return Ok(());
    }
    let applied = bit_core::update::apply(&ws, &picked)?;
    let mut wrote = Vec::new();
    if applied.workspace_jsonc > 0 {
        wrote.push("workspace.jsonc".to_string());
    }
    if applied.env_jsonc > 0 {
        wrote.push(format!("{} in env.jsonc files", applied.env_jsonc));
    }
    if applied.components > 0 {
        wrote.push(format!("the config of {} components", applied.components));
    }
    println!(
        " {} updated {} {} ({})",
        st.green("✓"),
        picked.len(),
        if picked.len() == 1 {
            "dependency"
        } else {
            "dependencies"
        },
        wrote.join(", ")
    );
    crate::remote_cmds::install(false, false, false, false, false, false)
}

/// The aligned rows: name, (type), current ❯ new, why.
fn rows(found: &[Outdated], st: &Style) -> Vec<String> {
    let kind = |f: &str| match f {
        "devDependencies" => "(dev)",
        "peerDependencies" => "(peer)",
        _ => "(runtime)",
    };
    let cur = |o: &Outdated| {
        if o.different_ranges {
            "*".to_string()
        } else {
            o.current.clone()
        }
    };
    let w_name = found.iter().map(|o| o.name.len()).max().unwrap_or(0);
    let w_kind = found.iter().map(|o| kind(o.field).len()).max().unwrap_or(0);
    let w_cur = found.iter().map(|o| cur(o).len()).max().unwrap_or(0);
    let w_new = found.iter().map(|o| o.latest.len()).max().unwrap_or(0);
    found
        .iter()
        .map(|o| {
            let latest = format!("{:<w_new$}", o.latest);
            let latest = if o.safe() {
                st.green(&latest)
            } else {
                st.red(&latest)
            };
            let why = match o.dependents.as_slice() {
                [] => String::new(),
                [one] => format!("  because of {one}"),
                [one, other] => format!("  because of {one} and {other}"),
                [one, rest @ ..] => {
                    format!("  because of {one} and {} other components", rest.len())
                }
            };
            format!(
                "{:<w_name$} {} {:<w_cur$} ❯ {latest}{}",
                o.name,
                st.dim(&format!("{:<w_kind$}", kind(o.field))),
                cur(o),
                st.dim(&why)
            )
        })
        .collect()
}

/// The rows grouped by where they're set (legacy's picker groups), in first-seen order.
fn groups(found: &[Outdated]) -> Vec<(String, Vec<usize>)> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, o) in found.iter().enumerate() {
        let ctx = o.context();
        match groups.iter_mut().find(|(c, _)| *c == ctx) {
            Some((_, v)) => v.push(i),
            None => groups.push((ctx, vec![i])),
        }
    }
    groups
}

/// The terminal in raw mode while it lives.
#[cfg(unix)]
struct Raw(libc::termios);

/// No raw mode on Windows: the interactive picker isn't offered (`on` is None)
#[cfg(not(unix))]
struct Raw;

#[cfg(not(unix))]
impl Raw {
    fn on() -> Option<Self> {
        None
    }
}

#[cfg(unix)]
impl Raw {
    fn on() -> Option<Self> {
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return None;
            }
            let saved = t;
            // ISIG off: ctrl-c arrives as a key, so the terminal is restored before leaving
            t.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
            t.c_cc[libc::VMIN] = 1;
            t.c_cc[libc::VTIME] = 0;
            (libc::tcsetattr(0, libc::TCSANOW, &t) == 0).then_some(Raw(saved))
        }
    }
}

#[cfg(unix)]
impl Drop for Raw {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &self.0);
        }
        print!("\x1b[?25h");
        let _ = std::io::stdout().flush();
    }
}

enum Line {
    Group(String),
    Item(usize),
}

/// Which to update: ↑↓ (or j/k) to move, space to select, a all, i invert, enter to update, q / ctrl-c
/// to cancel. None: cancelled.
fn pick(found: &[Outdated], st: &Style) -> Result<Option<Vec<Outdated>>> {
    let rendered = rows(found, st);
    let lines: Vec<Line> = groups(found)
        .iter()
        .flat_map(|(c, v)| {
            std::iter::once(Line::Group(c.clone())).chain(v.iter().map(|i| Line::Item(*i)))
        })
        .collect();
    let items: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| matches!(l, Line::Item(_)))
        .map(|(n, _)| n)
        .collect();
    let mut selected = vec![false; found.len()];
    let mut cursor = 0usize; // into `items`
    let Some(_raw) = Raw::on() else {
        anyhow::bail!("can't read the terminal: run with --yes, or name the packages to update");
    };
    let height = terminal_size::terminal_size()
        .map(|(_, h)| h.0 as usize)
        .unwrap_or(24)
        .saturating_sub(7)
        .max(5);
    let mut out = std::io::stdout();
    let mut drawn = 0usize;
    let mut message = String::new();
    loop {
        let at = items[cursor];
        let top = at
            .saturating_sub(height / 2)
            .min(lines.len().saturating_sub(height));
        let mut frame = String::new();
        if drawn > 0 {
            frame.push_str(&format!("\x1b[{drawn}A"));
        }
        frame.push_str("\x1b[?25l\x1b[J");
        let mut n = 0;
        let mut push = |s: String, frame: &mut String| {
            frame.push_str(&s);
            frame.push_str("\r\n");
            n += 1;
        };
        push(
            format!(
                "{} Choose which packages to update ({} to select, {} to toggle all, {} to invert)",
                st.green("?"),
                st.cyan("<space>"),
                st.cyan("<a>"),
                st.cyan("<i>")
            ),
            &mut frame,
        );
        push(
            format!(
                "  {} - a semantically safe update   {} - a breaking change",
                st.green("Green"),
                st.red("Red")
            ),
            &mut frame,
        );
        for (ln, l) in lines.iter().enumerate().skip(top).take(height) {
            match l {
                Line::Group(c) => push(format!("  {}", st.cyan(c)), &mut frame),
                Line::Item(i) => {
                    let pointer = if ln == at { "❯" } else { " " };
                    let mark = if selected[*i] {
                        st.green("●")
                    } else {
                        "○".to_string()
                    };
                    push(format!("{pointer}   {mark} {}", rendered[*i]), &mut frame);
                }
            }
        }
        let count = selected.iter().filter(|s| **s).count();
        push(
            st.dim(&format!(
                "\n  {count} of {} selected · enter to start updating · ctrl-c to cancel {message}",
                found.len()
            )),
            &mut frame,
        );
        n += 1;
        out.write_all(frame.as_bytes())?;
        out.flush()?;
        drawn = n;
        message.clear();

        let mut b = [0u8; 1];
        if std::io::stdin().read(&mut b)? == 0 {
            return Ok(None);
        }
        match b[0] {
            b' ' => {
                if let Line::Item(i) = lines[at] {
                    selected[i] = !selected[i];
                }
            }
            b'a' => {
                let all = selected.iter().all(|s| *s);
                selected.iter_mut().for_each(|s| *s = !all);
            }
            b'i' => selected.iter_mut().for_each(|s| *s = !*s),
            b'j' => cursor = (cursor + 1) % items.len(),
            b'k' => cursor = (cursor + items.len() - 1) % items.len(),
            b'\r' | b'\n' => {
                if selected.iter().any(|s| *s) {
                    break;
                }
                message = "- choose at least one package".into();
            }
            b'q' | 3 => {
                out.write_all(b"\r\n")?;
                return Ok(None);
            }
            0x1b => {
                let mut seq = [0u8; 2];
                if std::io::stdin().read_exact(&mut seq).is_ok() && seq[0] == b'[' {
                    match seq[1] {
                        b'A' => cursor = (cursor + items.len() - 1) % items.len(),
                        b'B' => cursor = (cursor + 1) % items.len(),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out.write_all(b"\r\n")?;
    Ok(Some(
        found
            .iter()
            .zip(&selected)
            .filter(|(_, s)| **s)
            .map(|(o, _)| o.clone())
            .collect(),
    ))
}
