//! A YAML file read as text: its structure by indentation - a mapping key's or a sequence item's span and children -
//! enough for `bitx ci init` to find where its block goes, and what a legacy Bit job spans, without re-serialising
//! the file. Everything bitx doesn't edit stays byte-identical: comments, quoting, blank lines, line endings.
//!
//! A node is a mapping key (`name:`) or a sequence item (`- …`) at a column. An item whose content is a key
//! (`- step:`) holds that key as a node on the same line, at the content's column. A node spans the lines up to the
//! next structural line (not blank, not a comment) as indented or less - a key's zero-indented sequence (`steps:`
//! then `- x` at the key's column) included - minus the trailing blank lines and shallower comments, which belong
//! to what follows.

/// A node: the line it starts on and the column of its key or dash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    pub line: usize,
    pub col: usize,
}

pub struct Outline<'a> {
    /// the lines with their line endings
    pub raw: Vec<&'a str>,
}

impl<'a> Outline<'a> {
    pub fn new(text: &'a str) -> Self {
        Outline {
            raw: text.split_inclusive('\n').collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.raw.len()
    }

    /// The line without its line ending.
    pub fn text(&self, i: usize) -> &'a str {
        self.raw[i].trim_end_matches(['\n', '\r'])
    }

    pub fn indent(&self, i: usize) -> usize {
        self.text(i).len() - self.text(i).trim_start_matches(' ').len()
    }

    pub fn blank(&self, i: usize) -> bool {
        self.text(i).trim().is_empty()
    }

    pub fn comment(&self, i: usize) -> bool {
        self.text(i).trim_start().starts_with('#')
    }

    /// Neither blank nor a comment nor a document marker or directive.
    pub fn structural(&self, i: usize) -> bool {
        let t = self.text(i);
        !self.blank(i)
            && !self.comment(i)
            && !(self.indent(i) == 0
                && (t.starts_with("---") || t.starts_with("...") || t.starts_with('%')))
    }

    /// The text from a node's column.
    fn at(&self, n: Node) -> &'a str {
        self.text(n.line).get(n.col..).unwrap_or("")
    }

    pub fn is_item(&self, n: Node) -> bool {
        let t = self.at(n);
        t == "-" || t.starts_with("- ")
    }

    /// An item's content column (after the dash and its spaces).
    fn content_col(&self, n: Node) -> usize {
        let t = self.at(n);
        n.col + 1 + (t[1..].len() - t[1..].trim_start_matches(' ').len())
    }

    /// The key at a node, unquoted; None for an item or a scalar.
    pub fn key(&self, n: Node) -> Option<String> {
        if self.is_item(n) {
            return None;
        }
        split_key(self.at(n)).map(|(k, _)| k)
    }

    /// The value on a key's own line, without a trailing comment or an anchor (`key: &a` has none).
    pub fn inline_value(&self, n: Node) -> String {
        let Some((_, rest)) = split_key(self.at(n)) else {
            return String::new();
        };
        let rest = strip_comment(rest).trim();
        let rest = match rest.strip_prefix('&') {
            Some(a) => a.split_once(' ').map(|(_, v)| v.trim()).unwrap_or(""),
            None => rest,
        };
        rest.to_string()
    }

    /// An item's inline content as a scalar (`- foo`, `- 'foo'`), unquoted.
    pub fn item_scalar(&self, n: Node) -> String {
        unquote(strip_comment(self.text(n.line).get(self.content_col(n)..).unwrap_or("")).trim())
    }

    /// Whether line `i` holds an item's dash at column `col`.
    fn dash_at(&self, i: usize, col: usize) -> bool {
        self.indent(i) == col && self.is_item(Node { line: i, col })
    }

    fn next_structural(&self, from: usize) -> Option<usize> {
        (from..self.len()).find(|&j| self.structural(j))
    }

    /// The line after a node's span.
    pub fn end(&self, n: Node) -> usize {
        let item = self.is_item(n);
        let zero_seq = !item
            && self.inline_value(n).is_empty()
            && self
                .next_structural(n.line + 1)
                .is_some_and(|j| self.dash_at(j, n.col));
        let (mut last, mut stop) = (n.line, self.len());
        for j in n.line + 1..self.len() {
            if !self.structural(j) {
                continue;
            }
            let ind = self.indent(j);
            if ind < n.col || (ind == n.col && (item || !(zero_seq && self.dash_at(j, ind)))) {
                stop = j;
                break;
            }
            last = j;
        }
        while stop > last + 1
            && (self.blank(stop - 1) || (self.comment(stop - 1) && self.indent(stop - 1) <= n.col))
        {
            stop -= 1;
        }
        stop
    }

    /// A node's children (None: the top level): an item's inline key and the keys beside it, a key's entries.
    pub fn children(&self, n: Option<Node>) -> Vec<Node> {
        let Some(n) = n else {
            return (0..self.len())
                .filter(|&i| self.structural(i) && self.indent(i) == 0)
                .map(|line| Node { line, col: 0 })
                .collect();
        };
        let end = self.end(n);
        let mut out = Vec::new();
        let col = if self.is_item(n) {
            let c = self.content_col(n);
            if c < self.text(n.line).len() && !self.comment_from(n.line, c) {
                out.push(Node {
                    line: n.line,
                    col: c,
                });
            }
            Some(c)
        } else {
            (n.line + 1..end)
                .filter(|&j| self.structural(j))
                .map(|j| self.indent(j))
                .min()
        };
        if let Some(col) = col {
            out.extend(
                (n.line + 1..end)
                    .filter(|&j| self.structural(j) && self.indent(j) == col)
                    .map(|line| Node { line, col }),
            );
        }
        out
    }

    fn comment_from(&self, line: usize, col: usize) -> bool {
        self.text(line)[col..].starts_with('#')
    }

    /// A node's child by key.
    pub fn child(&self, n: Option<Node>, key: &str) -> Option<Node> {
        self.children(n)
            .into_iter()
            .find(|c| self.key(*c).as_deref() == Some(key))
    }

    /// The nodes from the top level down to the innermost one containing `line`.
    pub fn path_to(&self, line: usize) -> Vec<Node> {
        let mut path = Vec::new();
        let mut parent = None;
        loop {
            let Some(c) = self
                .children(parent)
                .into_iter()
                .find(|c| c.line <= line && line < self.end(*c).max(c.line + 1))
            else {
                break;
            };
            if path.last() == Some(&c) {
                break;
            }
            path.push(c);
            parent = Some(c);
        }
        path
    }

    /// The nodes from the top level down to `n` (empty when `n` isn't a node of the file).
    pub fn ancestors(&self, n: Node) -> Vec<Node> {
        let path = self.path_to(n.line);
        match path.iter().position(|p| *p == n) {
            Some(i) => path[..=i].to_vec(),
            None => Vec::new(),
        }
    }
}

/// `key: rest` → (key unquoted, rest); None when the text isn't a mapping key.
fn split_key(t: &str) -> Option<(String, &str)> {
    let (key_end, after) = match t.chars().next()? {
        q @ ('\'' | '"') => {
            let close = t[1..].find(q)? + 1;
            (close + 1, &t[close + 1..])
        }
        _ => {
            let i = t
                .match_indices(':')
                .map(|(i, _)| i)
                .find(|&i| t[i + 1..].is_empty() || t[i + 1..].starts_with([' ', '\t']))?;
            if t[..i].contains(" #") || t.starts_with(['#', '[', '{', '|', '>']) {
                return None;
            }
            (i, &t[i..])
        }
    };
    let rest = after.trim_start_matches(' ').strip_prefix(':')?;
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    Some((unquote(t[..key_end].trim()), rest))
}

/// The text before a ` #` comment (quotes respected roughly: a `#` inside quotes is kept).
pub fn strip_comment(t: &str) -> &str {
    let (mut single, mut double) = (false, false);
    let bytes = t.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !double => single = !single,
            b'"' if !single => double = !double,
            b'#' if !single
                && !double
                && (i == 0 || bytes[i - 1] == b' ' || bytes[i - 1] == b'\t') =>
            {
                return &t[..i]
            }
            _ => {}
        }
    }
    t
}

pub fn unquote(t: &str) -> String {
    let t = t.trim();
    if t.len() >= 2
        && ((t.starts_with('\'') && t.ends_with('\'')) || (t.starts_with('"') && t.ends_with('"')))
    {
        t[1..t.len() - 1].replace("''", "'")
    } else {
        t.to_string()
    }
}

/// The scalars of a flow sequence on one line (`[a, 'b']`), else the value itself as one scalar.
pub fn flow_scalars(v: &str) -> Vec<String> {
    let v = v.trim();
    match v.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        Some(inner) => inner
            .split(',')
            .map(unquote)
            .filter(|s| !s.is_empty())
            .collect(),
        None if v.is_empty() => Vec::new(),
        None => vec![unquote(v)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = "\
# top comment
stages: [build, test]
build:
  script:
  - make
  - |
    echo a
    # still the scalar

    echo b
  # about test
test:
  stage: test
  steps:
    - checkout: self
      fetchDepth: 0
    - script: x
";

    #[test]
    fn spans_and_children_follow_indentation() {
        let o = Outline::new(DOC);
        let top = o.children(None);
        let keys: Vec<_> = top.iter().map(|n| o.key(*n).unwrap()).collect();
        assert_eq!(keys, ["stages", "build", "test"]);
        assert_eq!(flow_scalars(&o.inline_value(top[0])), ["build", "test"]);
        // build's span keeps the scalar's comment-looking and blank lines; its last item leaves the shallower comment
        assert_eq!(o.end(top[1]), 11);
        let script = o.child(Some(top[1]), "script").unwrap();
        let items = o.children(Some(script));
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| o.is_item(*i)));
        assert_eq!(o.item_scalar(items[0]), "make");
        assert_eq!(o.end(items[1]), 10);
        let steps = o.child(Some(top[2]), "steps").unwrap();
        let steps = o.children(Some(steps));
        assert_eq!(steps.len(), 2);
        let first = o.children(Some(steps[0]));
        assert_eq!(
            first.iter().map(|n| o.key(*n).unwrap()).collect::<Vec<_>>(),
            ["checkout", "fetchDepth"]
        );
        assert_eq!(o.inline_value(first[0]), "self");
        assert_eq!(o.end(top[2]), o.len());
        let path = o.path_to(15);
        assert_eq!(
            path.iter().map(|n| (n.line, n.col)).collect::<Vec<_>>(),
            [(11, 0), (13, 2), (14, 4), (15, 6)]
        );
    }

    #[test]
    fn keys_values_and_comments() {
        assert_eq!(split_key("'**':").map(|(k, _)| k), Some("**".into()));
        assert_eq!(
            split_key("a: b # c").map(|(k, r)| (k, r.to_string())),
            Some(("a".into(), " b # c".into()))
        );
        assert_eq!(split_key("http://x"), None);
        assert_eq!(split_key("- x"), None);
        let o = Outline::new("step: &bit\n  name: x\nkey: v # c\n");
        assert_eq!(o.inline_value(Node { line: 0, col: 0 }), "");
        assert_eq!(o.inline_value(Node { line: 2, col: 0 }), "v");
        assert_eq!(strip_comment("a '#b' # c"), "a '#b' ");
    }
}
