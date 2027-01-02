//! Dependency detection: extract imports per file, then classify them.

pub mod core_aspects;
pub mod detect;
pub mod scan_js;

/// The imports `scan_file` found in each file, kept between runs (`<scope>/cache/nbit/scan-cache.json`) by what
/// decides them: the file's content (its hash and size) and its extension - so an unchanged file isn't read or parsed
/// again. Stamped with the bitx that scanned them (`build_stamp`): another build scans afresh. Off under
/// `BITX_NO_CACHE=1`.
pub struct ScanCache {
    path: std::path::PathBuf,
    entries: std::collections::HashMap<String, Option<Vec<String>>>,
    /// the files among them the detector can't parse ([`parse_error`]), by the same key: rare, kept apart
    errors: std::collections::HashMap<String, String>,
    /// what this run read or scanned: what's saved (an entry no file has any more goes)
    used: std::sync::Mutex<Used>,
}

#[derive(Default)]
struct Used {
    entries: std::collections::HashMap<String, Option<Vec<String>>>,
    errors: std::collections::HashMap<String, String>,
}

/// What [`scan_file_checked`] found in a file: its imports, and why legacy's detector couldn't parse it (its
/// ParseErrors issue - the file then has no imports, as legacy's).
pub type Scanned = (Vec<String>, Option<String>);

impl ScanCache {
    pub fn load(path: std::path::PathBuf) -> Option<Self> {
        if crate::workspace::stat_cache::no_cache() {
            return None;
        }
        let v: serde_json::Value = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let (entries, errors) = if v["stamp"].as_str() == Some(crate::workspace::stat_cache::build_stamp()) {
            (serde_json::from_value(v["entries"].clone()).unwrap_or_default(), serde_json::from_value(v["errors"].clone()).unwrap_or_default())
        } else {
            Default::default()
        };
        Some(Self { path, entries, errors, used: Default::default() })
    }

    /// [`scan_file_checked`] of the file at `abs` (`path` relative to its component), whose content hash is `hash`:
    /// from the cache when a file with that content and extension was scanned before. None: not read (unreadable as
    /// text, or no scanner for its kind).
    pub fn scan(&self, path: &str, abs: &std::path::Path, hash: &str) -> Option<Scanned> {
        let ext = path.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
        let size = std::fs::metadata(abs).map(|m| m.len()).unwrap_or(u64::MAX);
        let key = format!("{hash}:{size}:{ext}");
        let found = match self.entries.get(&key) {
            Some(hit) => hit.clone().map(|specs| (specs, self.errors.get(&key).cloned())),
            None => std::fs::read_to_string(abs).ok().and_then(|src| scan_file_checked(path, &src)),
        };
        let mut used = self.used.lock().unwrap();
        if let Some(e) = found.as_ref().and_then(|(_, e)| e.clone()) {
            used.errors.insert(key.clone(), e);
        }
        used.entries.insert(key, found.as_ref().map(|(specs, _)| specs.clone()));
        found
    }

    pub fn save(&self) {
        if crate::read_only::on() {
            return;
        }
        let used = self.used.lock().unwrap();
        if used.entries.len() == self.entries.len() && used.entries.keys().all(|k| self.entries.contains_key(k)) && used.errors.len() == self.errors.len() {
            return;
        }
        let out = serde_json::json!({ "stamp": crate::workspace::stat_cache::build_stamp(), "entries": &used.entries, "errors": &used.errors });
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension(format!("tmp{}", std::process::id()));
        if std::fs::write(&tmp, out.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

/// [`scan_file`], and whether legacy's detector fails to parse the file ([`parse_error`]): then the file has no
/// imports, as legacy's (its dependency tree drops a file it can't parse).
pub fn scan_file_checked(path: &str, src: &str) -> Option<Scanned> {
    match parse_error(path, src) {
        Some(e) => Some((Vec::new(), Some(e))),
        None => scan_file(path, src).map(|specs| (specs, None)),
    }
}

/// Why legacy's dependency detector can't parse the file, as its ParseErrors issue records it (a snap/tag blocker):
/// a merge conflict marker left in its code (`bit merge --manual`, a lane merge with conflicts). Legacy parses only
/// JS/TS sources (Babel, typescript-estree), and throws on a marker; its MDX detector is a regex and its CSS-family
/// ones are tolerant, so markdown (a setext `=======` underline) and stylesheets never raise it, nor does a file
/// with no detector or one opting out with `@bit-no-check`.
///
/// Only a file with a line that looks like a marker ([`scan_js::may_have_conflict_marker`], a cheap pass over its
/// lines) is parsed, with swc (the syntax by extension, JSX in JS files as Babel's): a marker in a string, a template
/// literal, a comment or JSX text parses fine, one in code is swc's TS1185 (TypeScript's "Merge conflict marker
/// encountered."), the message, with legacy's ` (line: N, column: M)`. Only that, or another parse error on a marker
/// line itself (a marker in JSX children, where swc's lexer reads JSX text): no other parse failure raises it.
/// A panic in the parser is caught and logged (`diag::caught`) and counts as no error: one file must not crash every
/// command (its result is cached by content).
pub fn parse_error(path: &str, src: &str) -> Option<String> {
    let ext = path.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    if !matches!(ext.as_str(), "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts") || src.starts_with("// @bit-no-check") || src.starts_with("/* @bit-no-check") {
        return None;
    }
    if !scan_js::may_have_conflict_marker(src) {
        return None;
    }
    crate::diag::caught(|| conflict_marker_error(path, &ext, src)).unwrap_or(None)
}

#[cfg(test)]
std::thread_local! {
    /// A panic in [`conflict_marker_error`], for the test of its catching.
    static PANIC_IN_PARSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`parse_error`]'s parse, of a JS/TS source with a line that looks like a marker.
fn conflict_marker_error(path: &str, ext: &str, src: &str) -> Option<String> {
    use swc_common::{sync::Lrc, FileName, SourceMap, Spanned};
    use swc_ecma_parser::{EsSyntax, Parser, StringInput, Syntax, TsSyntax};
    #[cfg(test)]
    if PANIC_IN_PARSE.with(|p| p.get()) {
        panic!("injected parser panic");
    }
    let syntax = match ext {
        "ts" | "mts" | "cts" => Syntax::Typescript(TsSyntax { decorators: true, dts: path.ends_with(".d.ts") || path.ends_with(".d.mts") || path.ends_with(".d.cts"), ..Default::default() }),
        "tsx" => Syntax::Typescript(TsSyntax { tsx: true, decorators: true, ..Default::default() }),
        _ => Syntax::Es(EsSyntax { jsx: true, decorators: true, decorators_before_export: true, export_default_from: true, import_attributes: true, explicit_resource_management: true, allow_return_outside_function: true, ..Default::default() }),
    };
    let cm: Lrc<SourceMap> = Default::default();
    let fm = cm.new_source_file(Lrc::new(FileName::Custom(path.to_string())), src.to_string());
    let mut parser = Parser::new(syntax, StringInput::from(&*fm), None);
    // only a marker (TS1185) counts: a recoverable error to swc (it skips the line, as TypeScript does) or the fatal
    // one (`|||||||`). Any other failure is syntax swc may not support (Flow in a .js file, a new proposal) in a file
    // whose marker-looking line sits in a string or a comment: never a block. (The lexer stops at a fatal error, so a
    // marker after another syntax error goes unreported - missed rather than a false block.) Or else an error
    // (recoverable or fatal) on a line that is a marker itself: in JSX children swc reads JSX text, so a marker there
    // is an unexpected `<` (and a bare `<<<<<<<`, without the space TS1185 wants, is too). A marker-looking line in a
    // string, a template literal, a comment or JSX text never holds an error.
    let is_marker = |e: &swc_ecma_parser::error::Error| matches!(e.kind(), swc_ecma_parser::error::SyntaxError::TS1185);
    let on_marker_line = |e: &swc_ecma_parser::error::Error| {
        let line = cm.lookup_char_pos(e.span().lo).line;
        src.split('\n').nth(line.saturating_sub(1)).is_some_and(scan_js::looks_like_conflict_marker)
    };
    let fatal = parser.parse_program().err();
    let mut errors = parser.take_errors();
    errors.extend(fatal);
    let error = match errors.iter().position(is_marker) {
        Some(i) => errors.swap_remove(i),
        None => errors.into_iter().find(on_marker_line)?,
    };
    let pos = cm.lookup_char_pos(error.span().lo);
    Some(format!("{} (line: {}, column: {})", error.kind().msg(), pos.line, pos.col.0))
}

/// Which scanner handles a file, by extension.
pub fn scan_file(path: &str, src: &str) -> Option<Vec<String>> {
    // a file opting out of dependency detection (legacy precinct: the content starts with the comment)
    if src.starts_with("// @bit-no-check") || src.starts_with("/* @bit-no-check") {
        return Some(Vec::new());
    }
    let ext = path.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" => Some(scan_js::scan_js(&without_bit_ignored(src))),
        // the detectors the frameworks' envs register (detectors()): a file's code blocks, not its template
        "vue" => Some(vue_deps(src)),
        "svelte" => Some(svelte_deps(src)),
        "astro" => Some(astro_deps(src)),
        // legacy's MDX detector (registered for .md and .mdx) takes the document's ESM statements only
        "mdx" | "md" => Some(scan_js::scan_js(&mdx_esm(src))),
        "css" | "scss" | "sass" | "less" | "styl" => Some(scan_js::scan_css(src)),
        _ => None,
    }
}

/// The source with each statement a `@bit-ignore` comment precedes blanked out (legacy's detectives skip the
/// dependency it names): as legacy's TypeScript detective reads it, a comment starting on the line right above the
/// statement whose text has `@bit-ignore` anywhere (`// @ts-ignore @bit-ignore`, `/* @bit-ignore */`, a comment after
/// code); the statement's continuation lines go with it, until it ends.
fn without_bit_ignored(src: &str) -> std::borrow::Cow<'_, str> {
    if !src.contains("@bit-ignore") {
        return std::borrow::Cow::Borrowed(src);
    }
    // a comment on `line` holding @bit-ignore: the marker preceded on the line by a comment opener
    let ignores_next = |line: &str| line.match_indices("@bit-ignore").any(|(k, _)| line[..k].contains("//") || line[..k].contains("/*"));
    let mut out = String::with_capacity(src.len());
    let mut skipping = false;
    let mut armed = false;
    for line in src.split_inclusive('\n') {
        let t = line.trim();
        if armed && !t.is_empty() && !skipping {
            skipping = true;
        }
        armed = false;
        if skipping {
            // the statement ends with a semicolon, or with its module specifier's closing quote / paren
            let end = t.trim_end_matches(';');
            if t.ends_with(';') || end.ends_with('\'') || end.ends_with('"') || end.ends_with(')') {
                skipping = false;
            }
            out.push_str(if line.ends_with('\n') { "\n" } else { "" });
            continue;
        }
        armed = ignores_next(line);
        out.push_str(line);
    }
    std::borrow::Cow::Owned(out)
}

/// The top-level `import`/`export` statements of an MDX/markdown document (MDX's ESM blocks, which legacy's MDX
/// detector takes): lines starting with them outside code fences and outside JSX expressions (`{…}`, which may hold
/// a template literal of code over many lines), with their continuation lines (multi-line imports).
fn mdx_esm(src: &str) -> String {
    let mut out = String::new();
    // an open fence: its character and length (CommonMark: closed by a line of only that character, at least
    // as many - a ```` fence can hold ``` examples)
    let mut fence: Option<(char, usize)> = None;
    let mut in_stmt = false;
    let mut expr = MdxExpr::default();
    for line in src.lines() {
        let t = line.trim_start();
        let run = |c: char| t.chars().take_while(|x| *x == c).count();
        if let Some((c, n)) = fence {
            if run(c) >= n && t.trim_end().chars().all(|x| x == c) {
                fence = None;
            }
            continue;
        }
        if !expr.open() && !in_stmt {
            if let Some(c) = ['`', '~'].into_iter().find(|c| run(*c) >= 3) {
                fence = Some((c, run(c)));
                continue;
            }
        }
        if !in_stmt && !expr.open() && (line.starts_with("import ") || line.starts_with("import{") || line.starts_with("export ")) {
            in_stmt = true;
        }
        if !in_stmt {
            // (a blank line outside a template literal or comment ends what's open: JSX text in an expression - `Don't`
            // - may look like an unclosed string, and imports after it must still be found)
            if t.is_empty() && !expr.in_template && !expr.in_comment {
                expr.stack.clear();
            }
            expr.feed(line);
            continue;
        }
        if in_stmt {
            out.push_str(line);
            out.push('\n');
            // a statement ends with its module specifier (or a semicolon)
            let end = line.trim_end();
            if end.ends_with(';') || end.ends_with('\'') || end.ends_with('"') || end.is_empty() {
                in_stmt = false;
            }
        }
    }
    out
}

/// Where an MDX document's text stands in its JSX expressions (`{…}`, JavaScript): their depth, and an open string,
/// template literal or comment in one, carried from line to line.
#[derive(Default)]
struct MdxExpr {
    /// `{` depths, each a JSX expression or a `${` in a template literal (`true`)
    stack: Vec<bool>,
    in_template: bool,
    in_comment: bool,
}

impl MdxExpr {
    fn open(&self) -> bool {
        !self.stack.is_empty() || self.in_template || self.in_comment
    }

    fn feed(&mut self, line: &str) {
        let b = line.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            if self.in_comment {
                if c == b'*' && b.get(i + 1) == Some(&b'/') {
                    self.in_comment = false;
                    i += 1;
                }
            } else if self.in_template {
                match c {
                    b'\\' => i += 1,
                    b'`' => self.in_template = false,
                    b'$' if b.get(i + 1) == Some(&b'{') => {
                        self.in_template = false;
                        self.stack.push(true);
                        i += 1;
                    }
                    _ => {}
                }
            } else if self.stack.is_empty() {
                // markdown: an inline code span is text, `{` opens an expression
                match c {
                    b'`' => i = b[i + 1..].iter().position(|x| *x == b'`').map(|p| i + 1 + p).unwrap_or(i),
                    b'\\' => i += 1,
                    b'{' => self.stack.push(false),
                    _ => {}
                }
            } else {
                match c {
                    b'\'' | b'"' => {
                        // a string ends on its line
                        let mut j = i + 1;
                        while j < b.len() && b[j] != c {
                            j += if b[j] == b'\\' { 2 } else { 1 };
                        }
                        i = j;
                    }
                    b'`' => self.in_template = true,
                    b'/' if b.get(i + 1) == Some(&b'*') => {
                        self.in_comment = true;
                        i += 1;
                    }
                    b'/' if b.get(i + 1) == Some(&b'/') => break,
                    b'{' => self.stack.push(false),
                    b'}' => {
                        if self.stack.pop() == Some(true) {
                            self.in_template = true;
                        }
                    }
                    _ => {}
                }
            }
            i += 1;
        }
    }
}

/// The contents of a document's `<tag …>…</tag>` elements (HTML comments skipped), with each opening tag's
/// attributes.
fn tag_blocks<'a>(src: &'a str, tag: &str) -> Vec<(&'a str, &'a str)> {
    let lower = src.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}");
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(p) = lower[i..].find(['<']) {
        let at = i + p;
        if lower[at..].starts_with("<!--") {
            i = lower[at..].find("-->").map(|e| at + e + 3).unwrap_or(src.len());
            continue;
        }
        i = at + 1;
        if !lower[at..].starts_with(&open) || !lower[at + open.len()..].starts_with(|c: char| c == '>' || c == '/' || c.is_whitespace()) {
            continue;
        }
        // the opening tag's end, past quoted attribute values
        let mut j = at + open.len();
        let b = src.as_bytes();
        let mut quote = None;
        while j < b.len() {
            match (quote, b[j]) {
                (None, b'"' | b'\'') => quote = Some(b[j]),
                (Some(q), c) if c == q => quote = None,
                (None, b'>') => break,
                _ => {}
            }
            j += 1;
        }
        if j >= b.len() {
            break;
        }
        let attrs = &src[at + open.len()..j];
        if attrs.trim_end().ends_with('/') {
            i = j + 1;
            continue;
        }
        let Some(end) = lower[j + 1..].find(&close).map(|e| j + 1 + e) else { break };
        out.push((attrs, &src[j + 1..end]));
        i = end + close.len();
    }
    out
}

fn push_new(out: &mut Vec<String>, found: Vec<String>) {
    for d in found {
        if !out.contains(&d) {
            out.push(d);
        }
    }
}

/// A Vue single-file component as its env's vue-detector reads it: the `<script>` and `<script setup>` blocks, and
/// the `<style>` blocks' imports.
fn vue_deps(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (_, code) in tag_blocks(src, "script") {
        push_new(&mut out, scan_js::scan_js(&without_bit_ignored(code)));
    }
    for (_, css) in tag_blocks(src, "style") {
        push_new(&mut out, scan_js::scan_css(css));
    }
    out
}

/// A Svelte component as its env's svelte-detector reads it: its `<script>` tags and, when it has one, its `<style>`
/// tags' imports.
fn svelte_deps(src: &str) -> Vec<String> {
    let scripts = tag_blocks(src, "script");
    let mut out = Vec::new();
    if scripts.is_empty() {
        return out;
    }
    for (_, code) in scripts {
        push_new(&mut out, scan_js::scan_js(&without_bit_ignored(code)));
    }
    for (_, css) in tag_blocks(src, "style") {
        push_new(&mut out, scan_js::scan_css(css));
    }
    out
}

/// An Astro component as the astro env's detective-astro reads it: the frontmatter (the code between the `---`
/// fences that open the file) and the `<script>` tags; Astro's virtual modules (`astro:content`) aren't packages.
fn astro_deps(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut body = src;
    let rest = src.trim_start();
    if let Some(after) = rest.strip_prefix("---") {
        // the closing fence: the next line that is `---`
        let mut offset = 0;
        let mut end = None;
        for line in after.split_inclusive('\n') {
            if offset > 0 && line.trim_end() == "---" {
                end = Some(offset);
                break;
            }
            offset += line.len();
        }
        if let Some(e) = end {
            push_new(&mut out, scan_js::scan_js(&without_bit_ignored(&after[..e])));
            body = &after[e..];
            body = body.split_once('\n').map(|(_, b)| b).unwrap_or("");
        }
    }
    for (_, code) in tag_blocks(body, "script") {
        push_new(&mut out, scan_js::scan_js(&without_bit_ignored(code)));
    }
    out.retain(|d| !d.starts_with("astro:"));
    out
}

/// `@scope/name/sub/path` → `@scope/name`; `name/sub` → `name`; empty for what can't be a package name (a scope
/// alone, `@scope`).
pub fn package_name(spec: &str) -> &str {
    let mut parts = spec.splitn(3, '/');
    let first = parts.next().unwrap_or_default();
    if first.starts_with('@') {
        match parts.next().filter(|s| !s.is_empty()) {
            Some(second) => &spec[..first.len() + 1 + second.len()],
            None => "",
        }
    } else {
        first
    }
}

pub fn is_relative(spec: &str) -> bool {
    spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".."
}

/// A bare Sass / Less import that names a file, as legacy's filing-cabinet resolves it (sass-lookup, for `.scss`,
/// `.sass` and `.less` files): `@use 'extends.scss'` or `@import 'theme'` with that file next to the importing one is
/// relative, as the Sass compiler reads it, not a package. `file` is the importing file and `component_dir` the
/// component's root, both relative to `ws_root`. Tries `<dir>/<spec>` and the partial `<dir>/_<name>` (the importing
/// file's extension added when `spec` has none), in the file's directory and then in the component's root. The
/// found file's workspace-relative path, if any; `None` for a `~package` import, a `sass:` module, or another file.
pub fn style_file_lookup(ws_root: &std::path::Path, component_dir: &str, file: &str, spec: &str) -> Option<String> {
    let ext = file.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    if !matches!(ext.as_str(), "scss" | "sass" | "less") || spec.starts_with('~') || spec.contains(':') || spec.starts_with('/') {
        return None;
    }
    let file_dir = file.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let (dep_dir, dep_base) = spec.rsplit_once('/').unwrap_or(("", spec));
    let has_ext = dep_base.rsplit_once('.').is_some_and(|(stem, _)| !stem.is_empty());
    let name = if has_ext { dep_base.to_string() } else { format!("{dep_base}.{ext}") };
    let join = |parts: &[&str]| parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join("/");
    for dir in [file_dir, component_dir] {
        let search = join(&[dir, dep_dir]);
        for candidate in [name.clone(), format!("_{name}")] {
            let rel = normalize_path(&join(&[&search, &candidate]));
            if ws_root.join(&rel).is_file() {
                return Some(rel);
            }
        }
    }
    None
}

/// Resolve `.` and `..` segments in a `/`-separated path.
fn normalize_path(p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// Node built-ins never count as package dependencies.
pub fn is_builtin(spec: &str) -> bool {
    if spec.starts_with("node:") {
        return true;
    }
    const BUILTINS: &[&str] = &[
        "assert", "async_hooks", "buffer", "child_process", "cluster", "console", "constants", "crypto", "dgram",
        "diagnostics_channel", "dns", "domain", "events", "fs", "http", "http2", "https", "inspector", "module", "net",
        "os", "path", "perf_hooks", "process", "punycode", "querystring", "readline", "repl", "stream", "string_decoder",
        "sys", "timers", "tls", "trace_events", "tty", "url", "util", "v8", "vm", "wasi", "worker_threads", "zlib",
    ];
    // exact, like node's module.isBuiltin: `buffer/` and `process/browser` are the polyfill packages
    const SUBPATHS: &[&str] = &[
        "assert/strict", "dns/promises", "fs/promises", "inspector/promises", "path/posix", "path/win32",
        "readline/promises", "stream/consumers", "stream/promises", "stream/web", "timers/promises", "util/types",
    ];
    BUILTINS.contains(&spec) || SUBPATHS.contains(&spec)
}

#[cfg(test)]
mod tests {
    #[test]
    fn conflict_markers_in_code_are_parse_errors() {
        let conflicted = "import a from 'a';\n<<<<<<< ours\nexport const x = 1;\n=======\nexport const x = 2;\n>>>>>>> theirs\n";
        assert_eq!(super::parse_error("f.ts", conflicted).as_deref(), Some("Merge conflict marker encountered. (line: 2, column: 0)"));
        assert!(super::parse_error("f.jsx", conflicted).is_some());
        assert!(super::parse_error("f.tsx", conflicted).is_some());
        assert_eq!(super::scan_file_checked("f.js", conflicted).unwrap().0, Vec::<String>::new());
        // diff3's base marker, a lone separator, CRLF, an indented marker (TypeScript takes any after a line break)
        assert!(super::parse_error("f.mjs", "a;\r\n=======\r\nb;\r\n").is_some());
        assert!(super::parse_error("f.cts", "a;\n||||||| base\nb;\n").is_some());
        assert!(super::parse_error("f.ts", "a;\n  <<<<<<< ours\nb;\n").is_some());
        assert!(super::parse_error("f.ts", "a;\n=======x\nb;\n").is_some());
        // not markers: in a template literal, a string (a line continuation), a comment
        let fixture = "const file = `x\n<<<<<<< ours\na\n=======\nb\n>>>>>>> theirs\n`;\n/*\n=======\n*/\n// <<<<<<< ours\nconst s = '\\\n>>>>>>> theirs';\n";
        assert_eq!(super::parse_error("fixture.spec.ts", fixture), None);
        assert_eq!(super::scan_file_checked("fixture.spec.ts", fixture).unwrap().1, None);
        // files legacy's detector doesn't parse: markdown (a setext heading), stylesheets, others; @bit-no-check
        assert_eq!(super::parse_error("README.md", "Title\n=======\n"), None);
        assert_eq!(super::parse_error("x.docs.mdx", conflicted), None);
        assert_eq!(super::parse_error("x.scss", conflicted), None);
        assert_eq!(super::parse_error("x.json", conflicted), None);
        assert_eq!(super::parse_error("f.ts", &format!("// @bit-no-check\n{conflicted}")), None);
        // a marker after a template literal on the lines above is still found, on its line
        assert_eq!(super::parse_error("f.ts", "const t = `a\nb`;\n'x'\n>>>>>>> theirs\n").as_deref(), Some("Merge conflict marker encountered. (line: 4, column: 0)"));
        // no line that looks like a marker: no parse at all (a syntax error elsewhere isn't legacy's to raise here)
        assert_eq!(super::parse_error("f.ts", "const = ;\n"), None);
    }

    // the review's cases (PR #271)
    const FIX: &str = "`\n<<<<<<< ours\na\n=======\nb\n>>>>>>> theirs\n`;\n";

    /// REVIEW: a quote in a regex literal swallows a template's opening backtick on the same line
    #[test]
    fn review_regex_quote_then_template_fixture() {
        let src = format!("const q = /'/; export const t = {FIX}");
        assert_eq!(super::parse_error("fixture.spec.ts", &src), None);
    }

    /// REVIEW: a backtick in a regex literal (code escaping templates) inverts template parity
    #[test]
    fn review_regex_backtick_then_template_fixture() {
        let src = format!("export const esc = (s: string) => s.replace(/`/g, '\\\\u0060');\nexport const fixture = {FIX}");
        assert_eq!(super::parse_error("fixture.spec.ts", &src), None);
    }

    /// Only swc's TS1185 raises ParseErrors, never another parse failure: a Flow-annotated .js file (syntax swc's ES
    /// parser rejects) with a fixture's markers in a template literal doesn't block.
    #[test]
    fn unsupported_syntax_with_a_fixture_marker_is_not_a_parse_error() {
        let flow = "// @flow\ntype T = { a: number };\nexport function f(x: number): string {\n  return `\n<<<<<<< ours\na\n=======\nb\n>>>>>>> theirs\n`;\n}\n";
        assert_eq!(super::parse_error("a.js", flow), None);
        // (no marker-looking line: never parsed)
        assert_eq!(super::parse_error("a.js", "// @flow\ntype T = { a: number };\n"), None);
    }

    /// A conflict in JSX children: swc reads them as JSX text, so the marker is an unexpected `<` on the marker line
    /// itself (not TS1185, or TS1185 only on a later marker) - a parse error there counts. Legacy flags it too.
    #[test]
    fn a_marker_in_jsx_children_is_a_parse_error() {
        let srcs = [
            "export const A = () => (\n  <pre>\n<<<<<<< ours\n    a\n=======\n    b\n>>>>>>> theirs\n  </pre>\n);\n",
            "export const A = () => <pre>\n<<<<<<< ours\nours\n=======\ntheirs\n>>>>>>> theirs\n</pre>;\n",
            "export const A = () => (\n  <div>\n<<<<<<< HEAD\n    <span>a</span>\n=======\n    <span>b</span>\n>>>>>>> main\n  </div>\n);\n",
        ];
        for src in srcs {
            for f in ["a.tsx", "a.jsx"] {
                assert!(super::parse_error(f, src).is_some(), "{f}: {src}");
            }
        }
    }

    /// A panic in swc's parser is caught (and logged) and counts as no error: one file must not crash every command.
    #[test]
    fn a_parser_panic_is_no_error() {
        let conflicted = "a;\n<<<<<<< ours\nb;\n";
        super::PANIC_IN_PARSE.with(|p| p.set(true));
        let caught = super::parse_error("f.ts", conflicted);
        let scanned = super::scan_file_checked("f.ts", conflicted);
        super::PANIC_IN_PARSE.with(|p| p.set(false));
        assert_eq!(caught, None);
        assert_eq!(scanned.map(|(_, e)| e), Some(None));
        assert!(super::parse_error("f.ts", conflicted).is_some());
    }

    /// A real marker in a file with another syntax error: swc's lexer reports TS1185 as it reaches the marker, so one
    /// before the other error is found; the lexer stops at a fatal error, so one after it is missed (missed rather
    /// than a false block). And swc's marker rules, TypeScript's: `<<<<<<<` / `>>>>>>>` need a space after them
    /// (git's and `bit merge --manual`'s carry a label), `=======` takes anything after it, any indentation.
    #[test]
    fn a_marker_with_another_syntax_error() {
        let marker_then_error = "a;\n<<<<<<< ours\nconst x = 1;\n=======\nconst x = 2;\n>>>>>>> theirs\nconst = ;\n";
        assert_eq!(super::parse_error("f.ts", marker_then_error).as_deref(), Some("Merge conflict marker encountered. (line: 2, column: 0)"));
        let error_then_marker = "const = ;\n<<<<<<< ours\nconst x = 1;\n=======\nconst x = 2;\n>>>>>>> theirs\n";
        assert_eq!(super::parse_error("f.ts", error_then_marker), None);
        assert_eq!(super::parse_error("f.ts", "<<<<<<< ours\na;\n").as_deref(), Some("Merge conflict marker encountered. (line: 1, column: 0)"));
        assert_eq!(super::parse_error("f.ts", "a;\n  <<<<<<< ours\nb;\n").as_deref(), Some("Merge conflict marker encountered. (line: 2, column: 2)"));
        assert!(super::parse_error("f.ts", "a;\n||||||| base\nb;\n").is_some());
        // (a bare `<<<<<<<` isn't TS1185 to swc, but its parse error is on the marker line: it counts)
        assert!(super::parse_error("f.ts", "a;\n<<<<<<<\nb;\n").is_some());
    }

    /// REVIEW: an apostrophe in JSX text before a template on the same line
    #[test]
    fn review_jsx_apostrophe_then_template() {
        // (the template without FIX's trailing `;`: a statement in a JSX expression doesn't parse for legacy either)
        let src = format!("export const A = () => <p>Don't {{{}}}</p>;\n", FIX.trim_end_matches(";\n"));
        assert_eq!(super::parse_error("a.tsx", &src), None);
    }

    /// REVIEW: `=======` as JSX text (valid for Babel in .jsx)
    #[test]
    fn review_jsx_text_separator() {
        assert_eq!(super::parse_error("a.jsx", "export const A = () => <pre>\n=======\n</pre>;\n"), None);
    }

    /// REVIEW: BOM before @bit-no-check / before a marker
    #[test]
    fn review_bom() {
        assert_eq!(super::parse_error("f.ts", "\u{feff}// @bit-no-check\n<<<<<<< ours\n"), None, "BOM hides @bit-no-check");
    }

    #[test]
    fn review_bom_marker_line1() {
        assert!(super::parse_error("f.ts", "\u{feff}<<<<<<< ours\na;\n=======\n").is_some());
        assert!(super::parse_error("f.ts", "\u{feff}<<<<<<< ours\na;\n").is_some(), "marker on BOM line 1 missed");
    }

    /// REVIEW: TS treats `=======` followed by anything (e.g. `========`) as a marker
    #[test]
    fn review_eight_equals() {
        assert!(super::parse_error("f.ts", "a;\n========\nb;\n").is_some(), "8 '=' at col 0 not flagged (TS flags it)");
    }

    /// REVIEW: cache - fixed file must lose its error; new marker must be seen
    #[test]
    fn review_cache_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rv271-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.ts");
        let cache_path = dir.join("cache.json");
        std::fs::write(&f, "a;\n<<<<<<< ours\n").unwrap();
        let c = super::ScanCache::load(cache_path.clone()).unwrap();
        assert!(c.scan("a.ts", &f, "h1").unwrap().1.is_some());
        c.save();
        let c = super::ScanCache::load(cache_path.clone()).unwrap();
        assert!(c.scan("a.ts", &f, "h1").unwrap().1.is_some(), "cached error lost");
        std::fs::write(&f, "a;\n").unwrap();
        assert!(c.scan("a.ts", &f, "h2").unwrap().1.is_none(), "stale error after fix");
        c.save();
        let c = super::ScanCache::load(cache_path).unwrap();
        assert!(c.scan("a.ts", &f, "h2").unwrap().1.is_none());
    }

    #[test]
    fn mdx_export_inside_a_jsx_expression_is_not_esm() {
        let src = "import a from 'a';\n\n<code>\n  {\n`// ...\nexport class X extends Y {\n  mounter: require.resolve('./preview/mounter'),\n}\n  }`\n  }\n</code>\n\n<p>{`${b}`}</p>\nexport { c } from 'c';\n";
        assert_eq!(super::mdx_esm(src), "import a from 'a';\nexport { c } from 'c';\n");
        assert_eq!(super::scan_file("x.mdx", src).unwrap(), vec!["a".to_string(), "c".to_string()]);
        // an inline code span's brace isn't an expression
        let src = "Use `{` to open.\nimport d from 'd';\n";
        assert_eq!(super::mdx_esm(src), "import d from 'd';\n");
    }

    #[test]
    fn astro_frontmatter_and_scripts() {
        let src = "---\nimport Button from '@acme/ui.button';\nimport { getCollection } from 'astro:content';\nconst x = 1;\n---\n<html><body>import nope from 'nope';\n<Button />\n<!-- <script>import gone from 'gone';</script> -->\n<script>\n  import { track } from '@acme/analytics';\n</script>\n<script is:inline src=\"/x.js\"></script>\n</body></html>\n";
        assert_eq!(super::scan_file("Welcome.astro", src).unwrap(), vec!["@acme/ui.button".to_string(), "@acme/analytics".to_string()]);
        // no frontmatter
        assert_eq!(super::scan_file("a.astro", "<div/>\n<script>import 'side';</script>").unwrap(), vec!["side".to_string()]);
    }

    #[test]
    fn vue_and_svelte_blocks() {
        let vue = "<template><div>import fake from 'fake'</div></template>\n<script setup lang=\"ts\">\nimport { ref } from 'vue';\n</script>\n<script>\nexport default {};\nimport b from './b';\n</script>\n<style lang=\"scss\">\n@import './theme.scss';\n</style>\n";
        assert_eq!(super::scan_file("x.vue", vue).unwrap(), vec!["vue".to_string(), "./b".to_string(), "./theme.scss".to_string()]);
        let svelte = "<script lang=\"ts\">\nimport { onMount } from 'svelte';\n</script>\n<p>import x from 'x'</p>\n<style>@import './s.css';</style>\n";
        assert_eq!(super::scan_file("x.svelte", svelte).unwrap(), vec!["svelte".to_string(), "./s.css".to_string()]);
        // styles alone aren't read (the detector looks at a component with a script)
        assert!(super::scan_file("y.svelte", "<style>@import './s.css';</style>").unwrap().is_empty());
    }

    #[test]
    fn a_bare_sass_import_of_a_local_file_resolves_to_it() {
        let root = std::env::temp_dir().join(format!("bitx-style-lookup-{}", uuid::Uuid::new_v4().simple()));
        let w = |p: &str| {
            let abs = root.join(p);
            std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
            std::fs::write(abs, "").unwrap();
        };
        w("comp/styles/extends.scss");
        w("comp/styles/_theme.scss");
        w("comp/shared/_vars.scss");
        w("comp/root.less");
        let look = |file: &str, spec: &str| super::style_file_lookup(&root, "comp", file, spec);
        assert_eq!(look("comp/styles/demo.scss", "extends.scss").as_deref(), Some("comp/styles/extends.scss"));
        // the importing file's extension, and the partial
        assert_eq!(look("comp/styles/demo.scss", "theme").as_deref(), Some("comp/styles/_theme.scss"));
        assert_eq!(look("comp/styles/demo.scss", "../shared/vars").as_deref(), Some("comp/shared/_vars.scss"));
        // a path from the component's root
        assert_eq!(look("comp/styles/demo.scss", "shared/vars").as_deref(), Some("comp/shared/_vars.scss"));
        assert_eq!(look("comp/styles/x.less", "root").as_deref(), Some("comp/root.less"));
        // not a local file, a `~package`, a Sass module, a script
        assert_eq!(look("comp/styles/demo.scss", "bootstrap/scss/bootstrap"), None);
        assert_eq!(look("comp/styles/demo.scss", "~extends.scss"), None);
        assert_eq!(look("comp/styles/demo.scss", "sass:math"), None);
        assert_eq!(look("comp/styles/demo.ts", "extends.scss"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mdx_nested_fences() {
        let src = "import a from 'a';\n````md\n```vue\nimport b from 'b';\n```\nimport c from 'c';\n````\nimport d from 'd';\n";
        assert_eq!(super::mdx_esm(src), "import a from 'a';\nimport d from 'd';\n");
    }

    use super::*;
    #[test]
    fn package_names() {
        assert_eq!(package_name("@acme/ui/button"), "@acme/ui");
        assert_eq!(package_name("lodash/get"), "lodash");
        assert_eq!(package_name("react"), "react");
        assert!(is_builtin("fs/promises"));
        assert!(is_builtin("events"));
        assert!(!is_builtin("process/browser"));
        assert!(!is_builtin("buffer/"));
        assert!(is_builtin("node:path"));
        assert!(!is_builtin("react"));
        let md = "# Babel\nimport JSONFormatter from 'json-formatter-js';\nimport {\n  A,\n} from '@acme/a';\n\n```ts\nimport { Example } from '@acme/example';\n```\nyou can import x from 'y' in prose\n";
        assert!(scan_file("f.js", "// @bit-no-check\nvar c = require('filing-cabinet');").unwrap().is_empty());
        assert_eq!(scan_file("f.ts", "// @bit-ignore\nimport lodash from 'lodash';\nimport r from 'ramda';").unwrap(), vec!["ramda".to_string()]);
        // after another directive, in a block comment; only the line right below (legacy's TypeScript detective)
        assert_eq!(scan_file("f.tsx", "// @ts-ignore @bit-ignore\nimport { Button } from 'producer/button';\nimport r from 'ramda';").unwrap(), vec!["ramda".to_string()]);
        assert_eq!(scan_file("f.ts", "/* @bit-ignore */\nconst x = require('a');\nrequire('b');").unwrap(), vec!["b".to_string()]);
        assert_eq!(scan_file("f.ts", "// @bit-ignore\n\nimport a from 'a';").unwrap(), vec!["a".to_string()]);
        let deps = scan_file("x.docs.md", md).unwrap();
        assert!(deps.contains(&"json-formatter-js".to_string()) && deps.contains(&"@acme/a".to_string()));
        assert!(!deps.contains(&"@acme/example".to_string()) && !deps.contains(&"y".to_string()));
    }
}
