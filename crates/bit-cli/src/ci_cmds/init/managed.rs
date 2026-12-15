//! bitx's managed blocks: what `bitx ci init` writes into a CI file, between `# >>> bitx ci (managed, template vN)
//! sha1:<hash>` and `# <<< bitx ci`. The hash is of the block's content as bitx wrote it (unindented), so a rerun
//! tells a block bitx may upgrade (it still hashes the same) from one edited by hand (kept unless `--force`). The
//! rest of the file is never rewritten: blocks are cut out, the file planned without them, and the new blocks put
//! back where the old ones were.

use std::ops::RangeInclusive;

use anyhow::{bail, Result};

/// The templates' version, in the marker: bump it when a template changes, so `--check` calls older blocks outdated.
pub const TEMPLATE_VERSION: u32 = 7;
const START: &str = "# >>> bitx ci (managed, template v";
const END: &str = "# <<< bitx ci";

/// A managed block found in a file.
#[derive(Clone, Debug)]
pub struct Block {
    /// the start marker's line (0-based)
    pub start: usize,
    /// the line after the end marker
    pub end: usize,
    pub indent: usize,
    /// the template version its marker names
    pub version: u32,
    /// its content no longer hashes to its marker's hash
    pub edited: bool,
}

pub fn is_start(line: &str) -> bool {
    line.trim_start().starts_with("# >>> bitx ci")
}

fn is_end(line: &str) -> bool {
    line.trim_start().starts_with(END)
}

/// The short content hash a marker carries.
fn hash(content: &str) -> String {
    bit_core::hash::sha1_hex(content.replace("\r\n", "\n").as_bytes())[..12].to_string()
}

/// The managed blocks of a file; an error for a start marker without its end.
pub fn blocks(text: &str) -> Result<Vec<Block>> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !is_start(lines[i]) {
            i += 1;
            continue;
        }
        let Some(close) = (i + 1..lines.len())
            .find(|&j| is_end(lines[j]) || is_start(lines[j]))
            .filter(|&j| is_end(lines[j]))
        else {
            bail!("line {}: a `# >>> bitx ci` marker without its `# <<< bitx ci`: restore the end marker (or delete the block) and rerun", i + 1)
        };
        let indent = lines[i].len() - lines[i].trim_start().len();
        let marker = lines[i].trim();
        let (version, recorded) = match marker.strip_prefix(START) {
            Some(rest) => {
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                (
                    digits.parse().unwrap_or(0),
                    rest.split_once(" sha1:").map(|(_, h)| h.trim().to_string()),
                )
            }
            None => (0, None),
        };
        let body: String = lines[i + 1..close]
            .iter()
            .map(|l| format!("{}\n", dedent(l, indent)))
            .collect();
        out.push(Block {
            start: i,
            end: close + 1,
            indent,
            version,
            edited: recorded.as_deref() != Some(hash(&body).as_str()),
        });
        i = close + 1;
    }
    Ok(out)
}

/// A line without `indent` leading spaces (a shallower line: without its spaces).
fn dedent(line: &str, indent: usize) -> &str {
    match line.get(..indent) {
        Some(pad) if pad.bytes().all(|b| b == b' ') => &line[indent..],
        _ => line.trim_start(),
    }
}

/// A block's lines: `content` (unindented, newline-terminated) between the markers, at `indent`.
pub fn render(content: &str, indent: usize, nl: &str) -> String {
    let pad = " ".repeat(indent);
    let mut out = format!("{pad}{START}{TEMPLATE_VERSION}) sha1:{}{nl}", hash(content));
    for line in content.lines() {
        if line.is_empty() {
            out.push_str(nl);
        } else {
            out.push_str(&format!("{pad}{line}{nl}"));
        }
    }
    out.push_str(&format!("{pad}{END}{nl}"));
    out
}

/// Where a block goes: before line `at` of the file without its blocks, at `indent`. A block of the old file whose
/// position is `within` (its parent's lines) and has the same indent is replaced where it is instead.
pub struct Insert {
    pub at: usize,
    pub indent: usize,
    pub within: RangeInclusive<usize>,
    pub content: String,
}

/// A file with its managed blocks cut out, and where each was (a line of the stripped text).
pub struct Stripped {
    pub text: String,
    pub removed: Vec<(usize, Block)>,
}

pub fn strip(text: &str, blocks: &[Block]) -> Stripped {
    let raw: Vec<&str> = text.split_inclusive('\n').collect();
    let (mut out, mut removed, mut next) = (String::new(), Vec::new(), 0);
    let mut kept = 0;
    for b in blocks {
        for line in &raw[next..b.start] {
            out.push_str(line);
            kept += 1;
        }
        removed.push((kept, b.clone()));
        next = b.end.min(raw.len());
    }
    for line in &raw[next..] {
        out.push_str(line);
    }
    Stripped { text: out, removed }
}

/// The line ending a file uses.
pub fn newline(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// The stripped file with the blocks put in: each where an old block of its parent was, else at its planned line.
pub fn apply(stripped: &Stripped, inserts: &[Insert], nl: &str) -> String {
    let raw: Vec<&str> = stripped.text.split_inclusive('\n').collect();
    let mut used = vec![false; stripped.removed.len()];
    let mut placed: Vec<(usize, usize)> = Vec::new();
    for (k, ins) in inserts.iter().enumerate() {
        let old =
            stripped.removed.iter().enumerate().find(|(i, (at, b))| {
                !used[*i] && b.indent == ins.indent && ins.within.contains(at)
            });
        let at = match old {
            Some((i, (at, _))) => {
                used[i] = true;
                *at
            }
            None => ins.at,
        };
        placed.push((at, k));
    }
    let mut out = String::new();
    for i in 0..=raw.len() {
        for (_, k) in placed.iter().filter(|(at, _)| *at == i) {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str(nl);
            }
            out.push_str(&render(&inserts[*k].content, inserts[*k].indent, nl));
        }
        if let Some(line) = raw.get(i) {
            out.push_str(line);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_round_trips_and_tells_edits() {
        let block = render("job:\n  script: x\n\n  more: y\n", 2, "\n");
        assert!(
            block.starts_with("  # >>> bitx ci (managed, template v7) sha1:")
                && block.ends_with("  # <<< bitx ci\n"),
            "{block}"
        );
        assert!(
            block.contains("\n\n    more: y\n"),
            "blank lines stay blank: {block}"
        );
        let text = format!("a:\n{block}b: 1\n");
        let found = blocks(&text).unwrap();
        assert_eq!(found.len(), 1);
        assert!(
            !found[0].edited
                && found[0].version == TEMPLATE_VERSION
                && found[0].indent == 2
                && found[0].start == 1,
            "{found:?}"
        );
        let s = strip(&text, &found);
        assert_eq!(s.text, "a:\nb: 1\n");
        assert_eq!(s.removed[0].0, 1);
        // put back where it was, even though planned elsewhere
        let ins = Insert {
            at: 2,
            indent: 2,
            within: 1..=1,
            content: "job:\n  script: x\n\n  more: y\n".into(),
        };
        assert_eq!(apply(&s, &[ins], "\n"), text);
        let edited = text.replace("script: x", "script: z");
        assert!(blocks(&edited).unwrap()[0].edited);
        assert!(blocks("# >>> bitx ci (managed, template v1)\nx: 1\n")
            .unwrap_err()
            .to_string()
            .contains("without its"));
    }

    #[test]
    fn crlf_files_keep_their_line_endings() {
        let s = Stripped {
            text: "a: 1\r\nb: 2".into(),
            removed: vec![],
        };
        let out = apply(
            &s,
            &[Insert {
                at: 2,
                indent: 0,
                within: 0..=2,
                content: "c: 3\n".into(),
            }],
            "\r\n",
        );
        assert!(
            out.starts_with("a: 1\r\nb: 2\r\n# >>> bitx ci")
                && out.ends_with("c: 3\r\n# <<< bitx ci\r\n"),
            "{out:?}"
        );
        assert!(!blocks(&out).unwrap()[0].edited);
    }
}
