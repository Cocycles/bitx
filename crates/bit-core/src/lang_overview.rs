//! The overview of a Python, Java or Rust component on Bit Cloud: its README as docs, the way a JS component's docs
//! show there. Bit Cloud's Overview tab is an iframe of the component's preview, served from its build's artifacts
//! (legacy's `teambit.preview/preview` `GeneratePreview` task) - a language env has no preview bundler, so the build
//! (`tag --build`, `sign`) writes the page itself: one self-contained `index.html`, the README rendered at build time
//! (GitHub-flavored Markdown, its code highlighted, its images from the component's files inlined), no request made
//! when it's viewed.
//!
//! What Bit Cloud needs to load it, with no change on its side:
//! - the Version's `teambit.preview/preview` data with `strategyName: "env"` (legacy's env strategy: the preview
//!   bundle is the component's own, not an env template): the overview's iframe then loads
//!   `<preview host>/api/<id>/~aspect/preview/`, which the scope serves as the `index.html` of the component's
//!   `GeneratePreview` artifacts; `doesScaling: true` sizes the iframe by the height the page reports;
//! - the page reports its size as legacy's preview runtime does: a penpal (v6) child handshake with the overview, then
//!   `pub("teambit.preview/preview", { type: "preview-size", data: { width, height } })`, and `_DOM_LOADED_` once
//!   loaded. That handshake is the page's only script: a README's own HTML is sanitized (no scripts, event handlers
//!   or `javascript:` URLs).
//!
//! The page looks like a JS component's docs on Bit Cloud (legacy's docs app and documenter styles: Bit's CircularXX
//! font, its inset, heading sizes, tables, code blocks) and follows Bit Cloud's theme (`theme=dark` in the iframe's
//! URL hash); the overview shows the component's
//! name, description and package above it, so the README's own leading title is left out, as for JS docs.

use std::collections::HashMap;

use pulldown_cmark::{CodeBlockKind, CowStr, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde_json::{json, Value};

use crate::highlight::{escape, highlight};

pub const PREVIEW_ASPECT: &str = crate::env_aspects::PREVIEW_ASPECT;
/// legacy's preview task, whose artifacts the scope serves as the preview
pub const PREVIEW_TASK: &str = "GeneratePreview";
/// legacy's env strategy artifact name (`ENV_STRATEGY_ARTIFACT_NAME`)
pub const ARTIFACT_NAME: &str = "preview";
/// the page, in the artifact (the scope serves the file whose path ends with `index.html`)
pub const INDEX_PATH: &str = "artifacts/preview/index.html";
/// an image a README shows from the component's files is inlined up to this size; a larger one is left out
const MAX_IMAGE: usize = 2 * 1024 * 1024;
/// the data a page inlines in all (its images' data URIs); an image past it is left out
const MAX_PAGE_IMAGES: usize = 8 * 1024 * 1024;
/// a README larger than this isn't rendered
const MAX_README: usize = 4 * 1024 * 1024;

/// The component's `teambit.preview/preview` data for its overview: legacy's env strategy, scaling to the page.
pub fn preview_data() -> Value {
    json!({ "doesScaling": true, "onlyOverview": false, "useNameParam": false, "strategyName": "env", "splitComponentBundle": false })
}

/// Records `preview_data` on a Version (`v`: its JSON): its `teambit.preview/preview` extension's data, the
/// extension added - before the compositions, docs and builder ones, legacy's order - when it has none.
pub fn set_preview_data(v: &mut Value) {
    if !v["extensions"].is_array() {
        v["extensions"] = json!([]);
    }
    let exts = v["extensions"].as_array_mut().expect("extensions");
    if let Some(e) = exts.iter_mut().find(|e| crate::models::ext_id(e).as_deref() == Some(PREVIEW_ASPECT)) {
        if !e["config"].is_object() {
            e["config"] = json!({});
        }
        e["data"] = preview_data();
        return;
    }
    let after = ["teambit.compositions/compositions", "teambit.docs/docs", "teambit.pipelines/builder"];
    let at = exts.iter().position(|e| crate::models::ext_id(e).is_some_and(|id| after.contains(&id.as_str()))).unwrap_or(exts.len());
    exts.insert(at, json!({ "name": PREVIEW_ASPECT, "config": {}, "data": preview_data() }));
}

/// The artifact entry the builder data records for the page (`file`: its Source object's hash).
pub fn artifact(file: &str) -> Value {
    json!({ "name": ARTIFACT_NAME, "generatedBy": PREVIEW_ASPECT, "storage": "default", "task": { "id": PREVIEW_ASPECT, "name": PREVIEW_TASK }, "files": [{ "relativePath": INDEX_PATH, "file": file }] })
}

/// The README file of a component: its docs file when that's a Markdown one (the docs aspect's `doc.filePath`), else
/// a `README.md` at its root (any case), else none.
pub fn readme_path<'a>(docs_file: Option<&'a str>, files: impl Iterator<Item = &'a str>) -> Option<String> {
    if let Some(f) = docs_file.filter(|f| f.to_ascii_lowercase().ends_with(".md")) {
        return Some(f.to_string());
    }
    let files: Vec<&str> = files.collect();
    files.iter().find(|f| **f == crate::previews::README_DOCS).or_else(|| files.iter().find(|f| f.eq_ignore_ascii_case("readme.md"))).map(|f| f.to_string())
}

/// An image as the page shows it: its `src` (a web URL, or a data URI the first time a file of the component is
/// shown) and, for a file of the component, its key - the page's script gives a repeated image the `src` of its first
/// showing, so each file is inlined once.
#[derive(Clone, Debug, PartialEq)]
pub struct ImgSrc {
    pub src: Option<String>,
    pub key: Option<usize>,
}

impl ImgSrc {
    pub fn url(src: impl Into<String>) -> Self {
        ImgSrc { src: Some(src.into()), key: None }
    }

    /// its attributes on an `<img>`
    fn attrs(&self) -> String {
        let mut out = String::new();
        if let Some(s) = &self.src {
            out.push_str(&format!(" src=\"{}\"", escape(s)));
        }
        if let Some(k) = self.key {
            out.push_str(&format!(" data-img=\"{k}\""));
        }
        out
    }
}

/// How a page shows a README's images.
pub trait Images {
    /// an `<img src>`: how the page shows it, None: left out
    fn img(&self, src: &str) -> Option<ImgSrc>;
    /// a `srcset`'s candidates: their URLs as the page writes them, all or none
    fn srcset(&self, urls: &[&str]) -> Option<Vec<String>> {
        urls.iter().map(|u| self.img(u)?.src).collect()
    }
}

impl<F: Fn(&str) -> Option<ImgSrc>> Images for F {
    fn img(&self, src: &str) -> Option<ImgSrc> {
        self(src)
    }
}

/// The images a page inlines from the component's files: up to `MAX_PAGE_IMAGES` of data in all; a file shown with
/// a `src` once (its repeats get it from the page's script), a file that couldn't be shown not read again.
struct Inliner<'a> {
    base: &'a str,
    /// a file of the component (its path) → its bytes when it's at most that many (None: it may not be shown)
    read: &'a dyn Fn(&str, usize) -> Option<Vec<u8>>,
    /// the files written as an `<img src>`: their keys
    seen: std::cell::RefCell<HashMap<String, usize>>,
    /// the files that couldn't be shown: the largest size they were read for
    rejected: std::cell::RefCell<HashMap<String, usize>>,
    /// the data written so far
    total: std::cell::Cell<usize>,
}

/// An image as the page could show it, nothing registered or charged yet.
enum Resolved {
    Web(String),
    /// a file already written with a `src`: its key
    Seen(usize),
    /// a file of the component and its data URI
    Data(String, String),
}

impl Inliner<'_> {
    fn new<'a>(base: &'a str, read: &'a dyn Fn(&str, usize) -> Option<Vec<u8>>) -> Inliner<'a> {
        Inliner { base, read, seen: Default::default(), rejected: Default::default(), total: Default::default() }
    }

    /// `src`, with `pending` bytes of data to be written before it (a srcset's earlier candidates); `reuse`: a file
    /// already written with a `src` is referred to by its key
    fn resolve(&self, src: &str, pending: usize, reuse: bool) -> Option<Resolved> {
        let s = src.trim();
        let lower = s.to_ascii_lowercase();
        if lower.starts_with("https://") || lower.starts_with("http://") {
            return Some(Resolved::Web(s.to_string()));
        }
        let rel = component_image_path(self.base, s)?;
        if let Some(k) = self.seen.borrow().get(&rel).filter(|_| reuse) {
            return Some(Resolved::Seen(*k));
        }
        let mime = image_mime(&rel)?;
        let prefix = format!("data:{mime};base64,");
        // (the bytes whose data URI fits what's left of the page's budget: checked before reading)
        let room = MAX_PAGE_IMAGES.saturating_sub(self.total.get() + pending + prefix.len());
        let max = MAX_IMAGE.min(room / 4 * 3);
        if self.rejected.borrow().get(&rel).is_some_and(|tried| max <= *tried) {
            return None;
        }
        let Some(bytes) = (self.read)(&rel, max).filter(|b| b.len() <= max) else {
            self.rejected.borrow_mut().insert(rel, max);
            return None;
        };
        use base64::Engine;
        Some(Resolved::Data(rel, prefix + &base64::engine::general_purpose::STANDARD.encode(bytes)))
    }
}

impl Images for Inliner<'_> {
    fn img(&self, src: &str) -> Option<ImgSrc> {
        Some(match self.resolve(src, 0, true)? {
            Resolved::Web(url) => ImgSrc::url(url),
            Resolved::Seen(k) => ImgSrc { src: None, key: Some(k) },
            Resolved::Data(rel, uri) => {
                self.total.set(self.total.get() + uri.len());
                let key = self.seen.borrow().len();
                self.seen.borrow_mut().insert(rel, key);
                ImgSrc { src: Some(uri), key: Some(key) }
            }
        })
    }

    /// every candidate resolved before any is charged; a file in a srcset isn't registered (no `<img>` there for its
    /// repeats to copy)
    fn srcset(&self, urls: &[&str]) -> Option<Vec<String>> {
        let mut pending = 0;
        let mut out = Vec::with_capacity(urls.len());
        for url in urls {
            match self.resolve(url, pending, false)? {
                Resolved::Web(u) => out.push(u),
                Resolved::Data(_, uri) => {
                    pending += uri.len();
                    out.push(uri);
                }
                Resolved::Seen(_) => return None,
            }
        }
        self.total.set(self.total.get() + pending);
        Some(out)
    }
}

/// The overview page: `readme` (its path in the component, and its text) rendered, its relative images read with
/// `read` (a path in the component and a size → its bytes when it's at most that size, None for a file it may not
/// show).
pub fn page(readme: Option<(&str, &str)>, read: &dyn Fn(&str, usize) -> Option<Vec<u8>>) -> String {
    let body = match readme {
        Some((path, md)) => {
            let md = crate::previews::without_title(md).unwrap_or_else(|| md.to_string());
            let base = path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            let html = render_markdown(&md, &Inliner::new(base, read));
            if html.trim().is_empty() { empty_note() } else { html }
        }
        None => empty_note(),
    };
    let csp = csp();
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>Overview</title>\n<style>{STYLE}</style>\n<script>{SCRIPT}</script>\n</head>\n<body>\n<main id=\"docs\" class=\"docs\">\n{body}\n</main>\n</body>\n</html>\n"
    )
}

/// The page's Content-Security-Policy: no request but its images (data URIs, the web ones a README shows) and Bit's
/// font (static.bit.dev, as JS docs load it), no script but its own (by its hash: a README's HTML gets past the
/// sanitizer or not, nothing it adds runs), its own styles.
fn csp() -> &'static str {
    static CSP: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CSP.get_or_init(|| format!("default-src 'none'; script-src '{}'; style-src 'unsafe-inline'; img-src data: https: http:; font-src https://static.bit.dev; base-uri 'none'; form-action 'none'", script_hash(SCRIPT)))
}

/// A CSP source for an inline script's text: `sha256-<base64>`
fn script_hash(script: &str) -> String {
    use base64::Engine;
    use sha2::Digest;
    format!("sha256-{}", base64::engine::general_purpose::STANDARD.encode(sha2::Sha256::digest(script.as_bytes())))
}

/// The overview page of a component built from `dir` (its files on disk) at Version `v` (its JSON): its README - the
/// docs file it records, else a README.md among its files - with its images read from `dir`: only files the Version
/// has, regular files inside `dir` (not through a symlink out of it), up to `MAX_IMAGE` each.
pub fn page_for(dir: &std::path::Path, v: &Value) -> String {
    let docs_file = v["extensions"].as_array().into_iter().flatten().find(|e| crate::models::ext_id(e).as_deref() == Some(crate::env_aspects::DOCS_ASPECT)).and_then(|e| e["data"]["doc"]["filePath"].as_str());
    let files: std::collections::HashSet<&str> = v["files"].as_array().into_iter().flatten().filter_map(|f| f["relativePath"].as_str()).collect();
    let readme = readme_path(docs_file, files.iter().copied()).and_then(|p| read_component_file(dir, &p, MAX_README).and_then(|b| String::from_utf8(b).ok()).map(|md| (p, md)));
    let read = |rel: &str, max: usize| if files.contains(rel) { read_component_file(dir, rel, max.min(MAX_IMAGE)) } else { None };
    page(readme.as_ref().map(|(p, md)| (p.as_str(), md.as_str())), &read)
}

/// A file of the component at `dir` (`rel`), when it's a regular file inside it - a symlink resolving outside it, a
/// FIFO or a device isn't read - of at most `max` bytes. Its path resolved and checked to be inside `dir`, then
/// opened without following a symlink or blocking, and what's checked and read is that open file - not a path a
/// file could be swapped in at in between.
fn read_component_file(dir: &std::path::Path, rel: &str, max: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let root = dir.canonicalize().ok()?;
    let p = dir.join(rel).canonicalize().ok()?;
    if !p.starts_with(&root) {
        return None;
    }
    let f = open_no_follow(&p).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > max as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    f.take(max as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= max).then_some(bytes)
}

/// `p` opened to read - not when it's a symlink, and not waiting on a FIFO's writer
#[cfg(unix)]
fn open_no_follow(p: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(p)
}

/// `p` opened to read - a symlink (a reparse point) as itself, which then isn't a regular file
#[cfg(windows)]
fn open_no_follow(p: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(p)
}

#[cfg(not(any(unix, windows)))]
fn open_no_follow(p: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(p)
}

fn empty_note() -> String {
    "<p class=\"empty\">This component has no README.md yet. Add one at its root: the overview shows it as its docs.</p>".to_string()
}

/// What rendering a README keeps track of across its events.
#[derive(Default)]
struct Render {
    slugs: HashMap<String, usize>,
    /// what each open link became: an `<a>` or nothing (a link to a file of the component, or an unsafe URL)
    links: Vec<bool>,
    /// the tags the README's inline HTML opened in the current block (closed at its end)
    inline_open: Vec<String>,
    /// the tags its HTML blocks opened (a `<details>` around Markdown spans blocks; closed at the end)
    block_open: Vec<String>,
}

/// GitHub-flavored Markdown as sanitized HTML: tables, task lists, strikethrough, footnotes, alerts; headings with
/// anchors; code highlighted; links to the web open outside the page; images through `image` (a README's `src` →
/// how the page shows it, None: left out).
pub fn render_markdown(md: &str, image: &dyn Images) -> String {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_FOOTNOTES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_GFM;
    let events: Vec<Event> = Parser::new_ext(md, opts).collect();
    let mut out: Vec<Event> = Vec::with_capacity(events.len());
    let mut r = Render::default();
    let mut i = 0;
    while i < events.len() {
        match &events[i] {
            Event::Start(Tag::Heading { level, .. }) => {
                let end = (i + 1..events.len()).find(|j| matches!(events[*j], Event::End(TagEnd::Heading(_)))).unwrap_or(events.len());
                let text: String = events[i + 1..end].iter().filter_map(|e| match e { Event::Text(t) | Event::Code(t) => Some(t.as_ref()), _ => None }).collect();
                let slug = unique_slug(&mut r.slugs, &slugify(&text));
                let n = heading_number(*level);
                out.push(Event::Html(CowStr::from(format!("<h{n} id=\"{slug}\"><a class=\"anchor\" href=\"#{slug}\" aria-hidden=\"true\">#</a>", slug = escape(&slug)))));
                // (its content as any other: links, code, HTML)
                out.extend(render_markdown_events(&events[i + 1..end], image, &mut r));
                close_all(&mut out, &mut r.inline_open);
                out.push(Event::Html(CowStr::from(format!("</h{n}>\n"))));
                i = end + 1;
            }
            _ => {
                // up to the next heading
                let end = (i..events.len()).find(|j| matches!(events[*j], Event::Start(Tag::Heading { .. }))).unwrap_or(events.len());
                out.extend(render_markdown_events(&events[i..end], image, &mut r));
                i = end;
            }
        }
    }
    close_all(&mut out, &mut r.inline_open);
    close_all(&mut out, &mut r.block_open);
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, out.into_iter());
    html
}

/// Closes the tags in `open`, innermost first.
fn close_all(out: &mut Vec<Event>, open: &mut Vec<String>) {
    while let Some(t) = open.pop() {
        out.push(Event::Html(CowStr::from(format!("</{t}>"))));
    }
}

fn heading_number(level: HeadingLevel) -> usize {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// Whether an end event closes an inline element (the README's inline HTML stays open across it).
fn inline_end(e: &TagEnd) -> bool {
    matches!(e, TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Superscript | TagEnd::Subscript | TagEnd::Link | TagEnd::Image)
}

/// Events with links, images, code blocks and raw HTML made safe (as `Html` events); the rest as they are.
fn render_markdown_events<'a>(events: &[Event<'a>], image: &dyn Images, r: &mut Render) -> Vec<Event<'a>> {
    let mut out = Vec::with_capacity(events.len());
    // the dropped-with-content tags found unclosed in the current block (none closes later in it either)
    let mut unclosed: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut i = 0;
    while i < events.len() {
        match &events[i] {
            Event::Start(Tag::Link { link_type, dest_url, title, .. }) => {
                let url = if *link_type == pulldown_cmark::LinkType::Email && !dest_url.to_ascii_lowercase().starts_with("mailto:") { format!("mailto:{dest_url}") } else { dest_url.to_string() };
                match link_href(&url) {
                    Some((href, external)) => {
                        let title = if title.is_empty() { String::new() } else { format!(" title=\"{}\"", escape(title)) };
                        let target = if external { " target=\"_blank\" rel=\"noopener noreferrer\"" } else { "" };
                        out.push(Event::Html(CowStr::from(format!("<a href=\"{}\"{title}{target}>", escape(&href)))));
                        r.links.push(true);
                    }
                    None => r.links.push(false),
                }
            }
            Event::End(TagEnd::Link) => {
                if r.links.pop().unwrap_or(false) {
                    out.push(Event::Html(CowStr::from("</a>")));
                }
            }
            Event::Start(Tag::Image { dest_url, title, .. }) => {
                let end = (i + 1..events.len()).find(|j| matches!(events[*j], Event::End(TagEnd::Image))).unwrap_or(events.len());
                let alt: String = events[i + 1..end].iter().filter_map(|e| match e { Event::Text(t) | Event::Code(t) => Some(t.as_ref()), _ => None }).collect();
                match image.img(dest_url) {
                    Some(img) => {
                        let title = if title.is_empty() { String::new() } else { format!(" title=\"{}\"", escape(title)) };
                        out.push(Event::Html(CowStr::from(format!("<img{} alt=\"{}\"{title}>", img.attrs(), escape(&alt)))));
                    }
                    None if !alt.is_empty() => out.push(Event::Html(CowStr::from(format!("<span class=\"missing-image\">{}</span>", escape(&alt))))),
                    None => {}
                }
                i = end + 1;
                continue;
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let end = (i + 1..events.len()).find(|j| matches!(events[*j], Event::End(TagEnd::CodeBlock))).unwrap_or(events.len());
                let code: String = events[i + 1..end].iter().filter_map(|e| match e { Event::Text(t) => Some(t.as_ref()), _ => None }).collect();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info.split(|c: char| c.is_whitespace() || c == ',' || c == '{').next().unwrap_or("").to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                let class = if lang.is_empty() { String::new() } else { format!(" class=\"language-{}\"", escape(&lang)) };
                let label = if lang.is_empty() { String::new() } else { format!("<span class=\"code-lang\">{}</span>", escape(&lang)) };
                out.push(Event::Html(CowStr::from(format!(
                    "<div class=\"code-block\">{label}<button class=\"copy\" type=\"button\" aria-label=\"Copy\">Copy</button><pre><code{class}>{}</code></pre></div>\n",
                    highlight(&lang, code.strip_suffix('\n').unwrap_or(&code))
                ))));
                i = end + 1;
                continue;
            }
            Event::Html(_) => {
                // an HTML block: its lines together (a tag may span them)
                let mut raw = String::new();
                while let Some(Event::Html(h)) = events.get(i) {
                    raw.push_str(h);
                    i += 1;
                }
                out.push(Event::Html(CowStr::from(sanitize_html(&raw, image, &mut r.block_open))));
                continue;
            }
            Event::InlineHtml(h) => {
                // an inline `<script>` (`<style>`, …): dropped with what's up to its closing tag in the same block -
                // never past an element's start or end; unclosed there, only the tag itself is dropped
                if let TagParse::Tag(tag) = parse_tag(h) {
                    if !tag.closing && !tag.self_closing && DROPPED_WITH_CONTENT.contains(&tag.name.as_str()) {
                        let close = format!("</{}", tag.name);
                        let found = if unclosed.contains(&tag.name) {
                            None
                        } else {
                            (i + 1..events.len())
                                .take_while(|j| !matches!(events[*j], Event::Start(_) | Event::End(_)))
                                .find(|j| matches!(&events[*j], Event::InlineHtml(c) if c.to_ascii_lowercase().starts_with(&close)))
                        };
                        match found {
                            Some(j) => i = j + 1,
                            None => {
                                unclosed.insert(tag.name);
                                i += 1;
                            }
                        }
                        continue;
                    }
                }
                out.push(Event::InlineHtml(CowStr::from(sanitize_html(h, image, &mut r.inline_open))));
            }
            Event::Start(_) => {
                unclosed.clear();
                out.push(events[i].clone());
            }
            Event::End(e) => {
                unclosed.clear();
                // (the inline HTML a block opened ends with it)
                if !inline_end(e) {
                    close_all(&mut out, &mut r.inline_open);
                }
                out.push(events[i].clone());
            }
            e => out.push(e.clone()),
        }
        i += 1;
    }
    out
}

/// A link's `href` and whether it's to the web (opened outside the page): the web, mail and the page's own anchors;
/// None for anything else (a file of the component the page can't open, another scheme).
fn link_href(url: &str) -> Option<(String, bool)> {
    let u = url.trim();
    if u.starts_with('#') {
        return Some((u.to_string(), false));
    }
    let lower = u.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:") {
        return Some((u.to_string(), true));
    }
    None
}

/// The path in the component of an image a README shows from its files (relative to the README's folder, `base`);
/// None for a URL with a scheme (data:, javascript:, file:), a protocol-relative one, or one leaving the component.
fn component_image_path(base: &str, src: &str) -> Option<String> {
    let s = src.trim();
    if s.starts_with("//") || has_scheme(s) {
        return None;
    }
    let path = s.split(['?', '#']).next().unwrap_or("");
    let path = percent_decode(path);
    let joined = if path.starts_with('/') { path.trim_start_matches('/').to_string() } else if base.is_empty() { path } else { format!("{base}/{path}") };
    normalize(&joined)
}

/// Whether a URL starts with a scheme (`name:` before any `/`, `?` or `#`).
fn has_scheme(s: &str) -> bool {
    match s.find([':', '/', '?', '#']) {
        Some(at) => s.as_bytes()[at] == b':',
        None => false,
    }
}

/// `a/./b/../c` → `a/c`; None when it leaves the component's root.
fn normalize(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn image_mime(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        _ => return None,
    })
}

/// the tags a README's HTML keeps (GitHub's own list, roughly); any other tag is dropped, its text kept
const ALLOWED_TAGS: &[&str] = &[
    "a", "abbr", "b", "bdi", "bdo", "blockquote", "br", "caption", "center", "cite", "code", "col", "colgroup", "dd", "del", "details", "dfn", "div", "dl", "dt", "em", "figcaption", "figure", "h1", "h2", "h3", "h4", "h5", "h6", "hr", "i", "img", "ins", "kbd", "li", "mark", "ol", "p", "picture", "pre", "q", "rp", "rt", "ruby", "s", "samp", "small", "source", "span", "strike", "strong", "sub", "summary", "sup", "table", "tbody", "td", "tfoot", "th", "thead", "time", "tr", "tt", "u", "ul", "var", "wbr",
];
/// tags dropped with everything inside them
const DROPPED_WITH_CONTENT: &[&str] = &["script", "style", "iframe", "object", "embed", "template", "noscript", "textarea", "svg", "math", "frame", "frameset", "noembed", "xmp", "title", "head", "select", "applet"];

fn allowed_attr(tag: &str, attr: &str) -> bool {
    matches!(attr, "align" | "title" | "lang" | "dir")
        || match tag {
            "a" => attr == "href",
            "img" => matches!(attr, "src" | "alt" | "width" | "height"),
            "source" => matches!(attr, "srcset" | "media" | "type" | "width" | "height"),
            "td" | "th" => matches!(attr, "colspan" | "rowspan" | "valign"),
            "ol" => matches!(attr, "start" | "type"),
            "details" => attr == "open",
            "col" | "colgroup" => attr == "span",
            "time" => attr == "datetime",
            _ => false,
        }
}

/// A README's raw HTML, made safe for the page: only `ALLOWED_TAGS` with their allowed attributes; scripts, styles
/// and frames dropped with their content (unclosed: the tag alone); links and images through the same rules as
/// Markdown's; comments dropped. `open`: the tags opened and not closed yet - a closing tag nothing opened is dropped.
/// One pass over `raw`: an unterminated tag at its end drops the rest, as a browser does.
pub fn sanitize_html(raw: &str, image: &dyn Images, open: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let lower = raw.to_ascii_lowercase();
    // the dropped-with-content tags with no closing tag after where they were last looked for
    let mut unclosed: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut i = 0;
    while i < raw.len() {
        let rest = &raw[i..];
        if rest.starts_with("<!--") {
            i += rest.find("-->").map(|e| e + 3).unwrap_or(rest.len());
            continue;
        }
        if rest.starts_with('<') {
            match parse_tag(rest) {
                TagParse::Unterminated => break,
                TagParse::NotATag => {}
                TagParse::Tag(tag) => {
                    i += tag.len;
                    if DROPPED_WITH_CONTENT.contains(&tag.name.as_str()) {
                        if !tag.closing && !tag.self_closing && !unclosed.contains(&tag.name) {
                            let close = format!("</{}", tag.name);
                            match lower[i..].find(&close) {
                                Some(e) => i += e + raw[i + e..].find('>').map(|g| g + 1).unwrap_or(raw.len() - i - e),
                                None => {
                                    unclosed.insert(tag.name);
                                }
                            }
                        }
                        continue;
                    }
                    if !ALLOWED_TAGS.contains(&tag.name.as_str()) {
                        continue;
                    }
                    if tag.closing {
                        // (closing what's open - and whatever it holds that's still open; nothing open: dropped)
                        if let Some(at) = open.iter().rposition(|t| *t == tag.name) {
                            while open.len() > at {
                                out.push_str(&format!("</{}>", open.pop().unwrap()));
                            }
                        }
                        continue;
                    }
                    out.push('<');
                    out.push_str(&tag.name);
                    let mut external = false;
                    for (name, value) in &tag.attrs {
                        if !allowed_attr(&tag.name, name) {
                            continue;
                        }
                        let value = match name.as_str() {
                            "href" => match link_href(&decode_entities(value)) {
                                Some((h, ext)) => {
                                    external = ext;
                                    h
                                }
                                None => continue,
                            },
                            "src" => {
                                if let Some(img) = image.img(&decode_entities(value)) {
                                    out.push_str(&img.attrs());
                                }
                                continue;
                            }
                            "srcset" => match srcset(&decode_entities(value), image) {
                                Some(s) => s,
                                None => continue,
                            },
                            _ => decode_entities(value),
                        };
                        out.push_str(&format!(" {name}=\"{}\"", escape(&value)));
                    }
                    if tag.name == "a" && external {
                        out.push_str(" target=\"_blank\" rel=\"noopener noreferrer\"");
                    }
                    out.push('>');
                    if !tag.self_closing && !VOID_TAGS.contains(&tag.name.as_str()) {
                        open.push(tag.name);
                    }
                    continue;
                }
            }
        }
        // text: entities kept, markup characters escaped
        let c = rest.chars().next().unwrap();
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
        i += c.len_utf8();
    }
    out
}

/// the allowed tags that have no closing tag
const VOID_TAGS: &[&str] = &["br", "col", "hr", "img", "source", "wbr"];

/// An `<img srcset>` / `<source srcset>`: its candidates' URLs through `image`, all or none (None: the attribute is
/// left out).
fn srcset(value: &str, image: &dyn Images) -> Option<String> {
    let candidates: Vec<(&str, Option<&str>)> =
        value.split(", ").map(str::trim).filter(|c| !c.is_empty()).map(|c| c.split_once(char::is_whitespace).map(|(u, s)| (u, Some(s.trim()))).unwrap_or((c, None))).collect();
    if candidates.is_empty() {
        return None;
    }
    let urls: Vec<&str> = candidates.iter().map(|(u, _)| *u).collect();
    let resolved = image.srcset(&urls)?;
    let out: Vec<String> = resolved
        .into_iter()
        .zip(&candidates)
        .map(|(url, (_, size))| match size {
            Some(s) if s.chars().all(|c| c.is_ascii_alphanumeric() || c == '.') => format!("{url} {s}"),
            _ => url,
        })
        .collect();
    Some(out.join(", "))
}

/// The few entities a URL in a README's HTML is written with (`&amp;`, numeric ones), decoded - so the URL rules see
/// what the browser would.
fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let end = after.find(';').filter(|e| *e <= 10);
        let decoded = end.and_then(|e| {
            let name = &after[..e];
            let ch = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "colon" => Some(':'),
                "sol" => Some('/'),
                n if n.starts_with("#x") || n.starts_with("#X") => u32::from_str_radix(&n[2..], 16).ok().and_then(char::from_u32),
                n if n.starts_with('#') => n[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            }?;
            Some((ch, e))
        });
        match decoded {
            Some((ch, e)) => {
                out.push(ch);
                rest = &after[e + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    // (control characters and whitespace a browser drops from a URL: `java\tscript:`)
    out.chars().filter(|c| !c.is_control()).collect()
}

struct ParsedTag {
    name: String,
    closing: bool,
    self_closing: bool,
    attrs: Vec<(String, String)>,
    /// its length in the source
    len: usize,
}

enum TagParse {
    Tag(ParsedTag),
    /// a `<` that doesn't start a tag (`a < b`, `<3`): text
    NotATag,
    /// a tag the input ends inside (no `>`, an open quote)
    Unterminated,
}

/// The tag at the start of `s` (`<name attr="v">`, `</name>`). One forward scan, never past its end.
fn parse_tag(s: &str) -> TagParse {
    let b = s.as_bytes();
    let mut i = 1;
    let closing = b.get(i) == Some(&b'/');
    if closing {
        i += 1;
    }
    let start = i;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'-') {
        i += 1;
    }
    if i == start || !b[start].is_ascii_alphabetic() {
        return TagParse::NotATag;
    }
    let name = s[start..i].to_ascii_lowercase();
    let mut attrs = Vec::new();
    let mut self_closing = false;
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let Some(c) = b.get(i) else { return TagParse::Unterminated };
        match c {
            b'>' => {
                i += 1;
                break;
            }
            b'/' => {
                self_closing = true;
                i += 1;
                continue;
            }
            _ => {}
        }
        let an = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        let attr = s[an..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if b.get(i) == Some(&b'=') {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            match b.get(i) {
                None => return TagParse::Unterminated,
                Some(q @ (b'"' | b'\'')) => {
                    let q = *q;
                    let vs = i + 1;
                    let Some(len) = s[vs..].find(q as char) else { return TagParse::Unterminated };
                    value = s[vs..vs + len].to_string();
                    i = vs + len + 1;
                }
                Some(_) => {
                    let vs = i;
                    while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                        i += 1;
                    }
                    value = s[vs..i].to_string();
                }
            }
        }
        if attr.is_empty() {
            if i == an {
                i += 1;
            }
            continue;
        }
        attrs.push((attr, value));
    }
    TagParse::Tag(ParsedTag { name, closing, self_closing, attrs, len: i })
}

/// GitHub's heading anchors: lower-cased, punctuation dropped, spaces as `-`.
fn slugify(text: &str) -> String {
    let s: String = text.trim().to_lowercase().chars().filter_map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { Some(c) } else if c == ' ' { Some('-') } else { None }).collect();
    if s.is_empty() { "section".to_string() } else { s }
}

fn unique_slug(seen: &mut HashMap<String, usize>, slug: &str) -> String {
    let n = seen.entry(slug.to_string()).or_insert(0);
    let out = if *n == 0 { slug.to_string() } else { format!("{slug}-{n}") };
    *n += 1;
    out
}

/// The page's look: Bit Cloud's docs (its light and dark themes' colors), with no web font to fetch.
const STYLE: &str = r#"
@font-face{font-family:"CircularXX";src:url("https://static.bit.dev/circular-xx/CircularXXWeb-Regular.woff2") format("woff2");font-display:swap}
@font-face{font-family:"CircularXX";src:url("https://static.bit.dev/circular-xx/CircularXXWeb-Medium.woff2") format("woff2");font-weight:500;font-display:swap}
@font-face{font-family:"CircularXX";src:url("https://static.bit.dev/circular-xx/CircularXXWeb-Bold.woff2") format("woff2");font-weight:700;font-display:swap}
@font-face{font-family:"CircularXX";src:url("https://static.bit.dev/circular-xx/CircularXXWeb-Italic.woff2") format("woff2");font-style:italic;font-display:swap}
:root{--fg:#2b2b2b;--fg-low:#707279;--border:#ededed;--surface:#f6f6f6;--code-bg:#f6f6f6;--inline-code:#a6a6a633;--link:#6c5ce7;--quote-bg:rgba(202,200,200,.2);--quote-bar:#897dec;
--tok-k:#cf222e;--tok-s:#0a3069;--tok-c:#6e7781;--tok-n:#0550ae;--tok-l:#0550ae;--tok-f:#8250df;--tok-t:#953800;--tok-m:#116329;--tok-p:#0550ae}
:root[data-theme=dark]{--fg:#ededed;--fg-low:#a3a3a2;--border:#3d3d3c;--surface:#1c1b1f;--code-bg:#100f14;--inline-code:#a6a6a633;--link:#a9a0ff;--quote-bg:rgba(202,200,200,.1);--quote-bar:#6a57fd;
--tok-k:#ff7b72;--tok-s:#a5d6ff;--tok-c:#8b949e;--tok-n:#79c0ff;--tok-l:#79c0ff;--tok-f:#d2a8ff;--tok-t:#ffa657;--tok-m:#7ee787;--tok-p:#79c0ff}
/* (no color scheme of its own: one unlike the overview's would paint the frame opaque) */
html,body{margin:0;padding:0;background:transparent;height:auto}
body{color:var(--fg);font-family:"CircularXX",-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,"Helvetica Neue",Arial,sans-serif;font-size:16px;line-height:1.5;-webkit-font-smoothing:antialiased}
.docs{box-sizing:border-box;width:100%;max-width:1440px;padding:20px 40px 10px 40px;overflow-wrap:break-word}
.docs>:first-child{margin-top:0}
.docs::after{content:"";display:table;clear:both}
h1,h2,h3,h4,h5,h6{position:relative;font-weight:700;line-height:1.3;margin:40px 0 16px}
h1{font-size:36px}h2{font-size:26px}h3{font-size:24px}h4{font-size:18px}h5,h6{font-size:16px}h6{color:var(--fg-low)}
h1,h2{padding-bottom:8px;border-bottom:1px solid var(--border)}
.anchor{position:absolute;left:-20px;padding-right:6px;color:var(--fg-low);text-decoration:none;opacity:0;font-weight:400}
h1:hover .anchor,h2:hover .anchor,h3:hover .anchor,h4:hover .anchor,h5:hover .anchor,h6:hover .anchor{opacity:1}
p{margin:0 0 1em}
blockquote,details,table,.code-block{margin:0 0 16px}
[align=center]{text-align:center}[align=right]{text-align:right}[align=left]{text-align:left}
a{color:var(--link);text-decoration:none}a:hover{text-decoration:underline}
ul,ol{margin:0 0 16px;padding-left:32px}li>ul,li>ol{padding-left:18px;margin-bottom:0}li+li{margin-top:4px}li>p{margin-bottom:0}
li:has(>input[type=checkbox]){list-style:none;margin-left:-22px}input[type=checkbox]{margin:0 6px 0 0;vertical-align:middle}
img{max-width:100%;box-sizing:content-box;border-style:none}
img:not([height]){height:auto}
img[align=right]{float:right;padding-left:20px}img[align=left]{float:left;padding-right:20px}
hr{height:0;border:0;border-top:1px solid var(--border);margin:30px 0 40px}
blockquote{padding:1em 10px 1em 18px;color:inherit;background:var(--quote-bg);border-left:5px solid var(--quote-bar);border-radius:5px}
blockquote>:last-child{margin-bottom:0}
.markdown-alert-note{border-left-color:#2174c6}.markdown-alert-tip{border-left-color:#378751}.markdown-alert-important{border-left-color:#6a57fd}.markdown-alert-warning{border-left-color:#bb8c25}.markdown-alert-caution{border-left-color:#b6344f}
blockquote[class*=markdown-alert]::before{display:block;margin-bottom:4px;font-weight:700}
.markdown-alert-note::before{content:"Note";color:#2174c6}.markdown-alert-tip::before{content:"Tip";color:#378751}.markdown-alert-important::before{content:"Important";color:#6a57fd}.markdown-alert-warning::before{content:"Warning";color:#bb8c25}.markdown-alert-caution::before{content:"Caution";color:#b6344f}
table{display:block;width:fit-content;max-width:100%;overflow:auto;border-collapse:collapse;border-spacing:0;border:1px solid var(--border);border-radius:8px}
thead{border-bottom:1px solid var(--border)}tr:not(:last-child){border-bottom:1px solid var(--border)}tbody tr:nth-child(even){background:var(--surface)}
th,td{padding:12px 20px;text-align:start}th{font-weight:700;font-size:14px}
th[align=center],td[align=center]{text-align:center}th[align=right],td[align=right]{text-align:right}
code,kbd,pre,samp{font-family:"Roboto Mono",SFMono-Regular,Menlo,Consolas,"Liberation Mono",monospace;font-size:14px}
:not(pre)>code{padding:.2em .4em;border-radius:.25em;background:var(--inline-code);font-size:.85em}
kbd{padding:2px 6px;border:1px solid var(--border);border-bottom-width:2px;border-radius:4px;font-size:12px}
.code-block{position:relative;border:1px solid var(--border);border-radius:10px;background:var(--code-bg)}
.code-block pre{margin:0;padding:16px;overflow-x:auto;line-height:1.5}
.code-lang{position:absolute;top:6px;right:64px;font-size:12px;color:var(--fg-low);font-family:inherit;user-select:none}
.copy{position:absolute;top:4px;right:6px;padding:2px 8px;font-size:12px;color:var(--fg-low);background:transparent;border:1px solid var(--border);border-radius:4px;cursor:pointer;opacity:0;transition:opacity .15s}
.code-block:hover .copy,.copy:focus{opacity:1}
.tok-k{color:var(--tok-k)}.tok-s{color:var(--tok-s)}.tok-c{color:var(--tok-c);font-style:italic}.tok-n{color:var(--tok-n)}.tok-l{color:var(--tok-l)}.tok-f{color:var(--tok-f)}.tok-t{color:var(--tok-t)}.tok-m{color:var(--tok-m)}.tok-p{color:var(--tok-p)}
details{padding:8px 12px;border:1px solid var(--border);border-radius:8px}summary{cursor:pointer;font-weight:500}details[open]>summary{margin-bottom:8px}
.footnote-definition{font-size:14px;color:var(--fg-low)}
.empty,.missing-image{color:var(--fg-low)}
"#;

/// The page's only script: the theme from the iframe's URL, the size reports to the overview (legacy's preview
/// runtime's contract: a penpal v6 child, `pub("teambit.preview/preview", preview-size)`, `_DOM_LOADED_`), and the
/// code blocks' copy buttons, and a repeated image's `src` from its first showing (each file is inlined once).
const SCRIPT: &str = r#"
(function(){
var h=location.hash||'';
if(/[?&#]theme=dark(&|$)/.test(h))document.documentElement.setAttribute('data-theme','dark');
var P=window.parent,framed=P&&P!==window,origin=null,ids=0,last='';
function post(m,o){try{P.postMessage(m,o||origin||'*')}catch(e){}}
function report(){if(origin===null)return;var m=document.getElementById('docs');if(!m)return;var r=m.getBoundingClientRect();var s={width:Math.ceil(r.width),height:Math.ceil(r.height)};var k=s.width+'x'+s.height;if(k===last)return;last=k;
post({penpal:'call',id:'overview-'+(++ids),methodName:'pub',args:['teambit.preview/preview',{type:'preview-size',version:'0.0.1',timestamp:Date.now(),data:s}]})}
if(framed){
window.addEventListener('message',function(e){if(e.source!==P||!e.data)return;var d=e.data;
if(d.penpal==='synAck'&&origin===null){origin=e.origin==='null'?'*':e.origin;post({penpal:'ack',methodNames:['pub']});report()}
else if(d.penpal==='call'&&d.methodName==='pub'&&origin!==null){post({penpal:'reply',id:d.id,resolution:'fulfilled'})}});
var tries=0;(function syn(){if(origin!==null||tries++>40)return;post({penpal:'syn'},'*');setTimeout(syn,250)})();}
document.addEventListener('DOMContentLoaded',function(){
if(framed)post({event:'_DOM_LOADED_'},'*');
var m=document.getElementById('docs');
if(window.ResizeObserver&&m)new ResizeObserver(function(){requestAnimationFrame(report)}).observe(m);
window.addEventListener('load',report);
Array.prototype.forEach.call(document.querySelectorAll('img[data-img]:not([src])'),function(i){var f=document.querySelector('img[data-img="'+i.getAttribute('data-img')+'"][src]');if(f)i.src=f.src});
Array.prototype.forEach.call(document.querySelectorAll('.code-block .copy'),function(b){b.addEventListener('click',function(){
var c=b.parentNode.querySelector('code');if(!c||!navigator.clipboard)return;navigator.clipboard.writeText(c.textContent).then(function(){b.textContent='Copied';setTimeout(function(){b.textContent='Copy'},1200)},function(){})})});
});
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn no_images(_: &str) -> Option<ImgSrc> {
        None
    }

    #[test]
    fn preview_data_is_the_env_strategy_scaling_to_the_page() {
        let d = preview_data();
        assert_eq!(d["strategyName"], "env");
        assert_eq!(d["doesScaling"], true);
        let a = artifact("abc");
        assert_eq!(a["name"], "preview");
        assert_eq!(a["task"], json!({ "id": "teambit.preview/preview", "name": "GeneratePreview" }));
        assert_eq!(a["files"][0], json!({ "relativePath": "artifacts/preview/index.html", "file": "abc" }));
    }

    #[test]
    fn set_preview_data_inserts_before_compositions_or_replaces_the_data() {
        let mut v = json!({ "extensions": [{ "name": "teambit.envs/envs", "data": {} }, { "name": "teambit.compositions/compositions", "data": {} }, { "name": "teambit.docs/docs", "data": {} }] });
        set_preview_data(&mut v);
        let names: Vec<&str> = v["extensions"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["teambit.envs/envs", PREVIEW_ASPECT, "teambit.compositions/compositions", "teambit.docs/docs"]);
        // again: replaced, not added, its config kept
        v["extensions"][1]["config"] = json!({ "a": 1 });
        v["extensions"][1]["data"] = json!({ "strategyName": "component" });
        set_preview_data(&mut v);
        assert_eq!(v["extensions"].as_array().unwrap().len(), 4);
        assert_eq!(v["extensions"][1]["data"], preview_data());
        assert_eq!(v["extensions"][1]["config"], json!({ "a": 1 }));
        let mut empty = json!({});
        set_preview_data(&mut empty);
        assert_eq!(empty["extensions"][0]["name"], PREVIEW_ASPECT);
    }

    #[test]
    fn readme_path_prefers_a_markdown_docs_file_then_readme_md() {
        assert_eq!(readme_path(Some("README.md"), ["a.py"].into_iter()).as_deref(), Some("README.md"));
        assert_eq!(readme_path(Some("x.docs.mdx"), ["readme.md", "a.py"].into_iter()).as_deref(), Some("readme.md"));
        assert_eq!(readme_path(None, ["README.md", "readme.md"].into_iter()).as_deref(), Some("README.md"));
        assert_eq!(readme_path(None, ["docs/README.md"].into_iter()), None);
    }

    #[test]
    fn gfm_tables_task_lists_strikethrough_alerts_and_anchored_headings() {
        let html = render_markdown("## Usage\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n- [x] done\n- [ ] todo\n\n~~old~~\n\n> [!NOTE]\n> careful\n\n## Usage\n", &no_images);
        assert!(html.contains("<h2 id=\"usage\"><a class=\"anchor\" href=\"#usage\""), "{html}");
        assert!(html.contains("<h2 id=\"usage-1\">"), "duplicate headings get unique anchors: {html}");
        assert!(html.contains("<table>") && html.contains("<td>1</td>"), "{html}");
        assert!(html.contains("type=\"checkbox\"") && html.contains("checked"), "{html}");
        assert!(html.contains("<del>old</del>"), "{html}");
        assert!(html.contains("markdown-alert-note"), "{html}");
        assert!(STYLE.contains(".markdown-alert-note::before{content:\"Note\""), "an alert shows its kind, as on GitHub");
    }

    #[test]
    fn code_blocks_are_highlighted_with_their_language() {
        let html = render_markdown("```python\ndef f():\n    return 1\n```\n\n```\nplain <b>\n```\n", &no_images);
        assert!(html.contains("class=\"language-python\"") && html.contains("<span class=\"tok-k\">def</span>"), "{html}");
        assert!(html.contains("plain &lt;b&gt;"), "{html}");
        assert!(html.contains("<span class=\"code-lang\">python</span>"), "{html}");
    }

    #[test]
    fn links_to_the_web_open_outside_files_and_unsafe_urls_are_text() {
        let html = render_markdown("[web](https://example.com) [mail](mailto:a@b.c) [top](#usage) [file](CONTRIBUTING.md) [js](javascript:alert(1)) [data](data:text/html,x)", &no_images);
        assert!(html.contains("<a href=\"https://example.com\" target=\"_blank\" rel=\"noopener noreferrer\">web</a>"), "{html}");
        assert!(html.contains("<a href=\"mailto:a@b.c\""), "{html}");
        assert!(html.contains("<a href=\"#usage\">top</a>"), "{html}");
        assert!(!html.contains("CONTRIBUTING.md\"") && html.contains("file"), "{html}");
        assert!(!html.contains("javascript:") && !html.contains("data:text"), "{html}");
    }

    #[test]
    fn raw_html_keeps_layout_tags_and_drops_scripts_handlers_and_unsafe_urls() {
        let html = render_markdown(
            "<p align=\"center\"><img src=\"logo.png\" width=\"32\" onerror=\"alert(1)\"></p>\n\n<script>alert('x')</script>\n\n<div onclick=\"x()\" style=\"color:red\">hi <a href=\"javascript:alert(1)\">x</a> <a href=\"jav&#x61;script:alert(1)\">y</a> <a href=\"https://ok.dev\">z</a></div>\n\n<iframe src=\"https://evil\"></iframe>\n\n<details open><summary>More</summary>text</details>\n\ninline <img src=x onerror=alert(1)> <svg><script>alert(1)</script></svg> done <!-- c -->\n",
            &|src: &str| (src == "logo.png").then(|| ImgSrc::url("data:image/png;base64,AA")),
        );
        assert!(html.contains("<p align=\"center\"><img src=\"data:image/png;base64,AA\" width=\"32\"></p>"), "{html}");
        for bad in ["<script", "alert(", "onerror", "onclick", "style=", "javascript", "<iframe", "<svg", "<!--"] {
            assert!(!html.to_ascii_lowercase().contains(bad), "{bad} in {html}");
        }
        assert!(html.contains("<a href=\"https://ok.dev\" target=\"_blank\" rel=\"noopener noreferrer\">z</a>"), "{html}");
        assert!(html.contains("<details open=\"\"><summary>More</summary>"), "{html}");
        assert!(html.contains("done"), "{html}");
    }

    #[test]
    fn inline_script_text_is_escaped_not_run() {
        let html = render_markdown("a <script>alert(1)</script> b", &no_images);
        assert!(!html.contains("<script"), "{html}");
    }

    #[test]
    fn images_from_the_component_are_inlined_web_ones_kept_others_left_out() {
        let read = |p: &str, max: usize| match p {
            "docs/logo.png" => Some(vec![1, 2, 3]),
            "big.png" => Some(vec![0; MAX_IMAGE + 1]),
            _ => None,
        }
        .filter(|b| b.len() <= max);
        let src = |base: &str, s: &str| Inliner::new(base, &read).img(s).and_then(|i| i.src);
        let img = |s: &str| src("", s);
        assert_eq!(img("docs/logo.png").as_deref(), Some("data:image/png;base64,AQID"));
        assert_eq!(img("./docs/logo.png?raw=true").as_deref(), Some("data:image/png;base64,AQID"));
        assert_eq!(img("/docs/logo.png").as_deref(), Some("data:image/png;base64,AQID"));
        assert_eq!(img("https://img.shields.io/badge/x.svg").as_deref(), Some("https://img.shields.io/badge/x.svg"));
        assert_eq!(img("../outside.png"), None);
        assert_eq!(img("big.png"), None);
        assert_eq!(img("missing.png"), None);
        assert_eq!(img("docs/logo.txt"), None);
        assert_eq!(img("javascript:alert(1)"), None);
        assert_eq!(img("data:image/svg+xml,<svg onload=alert(1)>"), None);
        assert_eq!(img("//evil.dev/x.png"), None);
        // relative to the README's folder
        assert_eq!(src("docs", "logo.png").as_deref(), Some("data:image/png;base64,AQID"));
        assert_eq!(src("docs", "%6Cogo.png").as_deref(), Some("data:image/png;base64,AQID"));
    }

    #[test]
    fn each_image_is_inlined_once_and_the_page_has_a_budget() {
        // (files of 1.9 MB each: their data URIs are 2.5 MB, three fit the 8 MB budget)
        let big = vec![7u8; 1900 * 1024];
        let read = |p: &str, max: usize| matches!(p, "a.png" | "b.png" | "c.png" | "d.png").then(|| big.clone()).filter(|b| b.len() <= max);
        let md = "![a](a.png) ![again](a.png) ![b](b.png) ![c](c.png) ![d](d.png)";
        let html = page(Some(("README.md", md)), &read);
        assert_eq!(html.matches("data:image/png;base64,").count(), 3, "a once, b, c; d past the budget");
        assert!(html.contains("<img data-img=\"0\" alt=\"again\">"), "the repeat refers to the first");
        assert!(html.contains("<span class=\"missing-image\">d</span>"), "past the budget: its alt text");
        assert!(html.contains("img[data-img]"), "the script fills in repeats");
    }

    /// A file a `<source srcset>` shows first isn't registered as shown: a later `<img>` of it is inlined, not left
    /// to copy a `src` no `<img>` has. A srcset with a candidate left out is dropped whole, nothing of it charged.
    #[test]
    fn a_srcset_registers_nothing_and_is_all_or_nothing() {
        let reads = std::cell::RefCell::new(Vec::new());
        let read = |p: &str, _: usize| {
            reads.borrow_mut().push(p.to_string());
            (p == "a.png").then(|| vec![1, 2, 3])
        };
        let md = "<picture><source srcset=\"a.png\"><img src=\"https://x.dev/y.png\"></picture>\n\n![again](a.png)\n";
        let html = page(Some(("README.md", md)), &read);
        assert!(html.contains("<source srcset=\"data:image/png;base64,AQID\">"), "{html}");
        assert!(html.contains("<img src=\"data:image/png;base64,AQID\" data-img=\"0\" alt=\"again\">"), "the <img> has its own src: {html}");
        assert!(!html.contains("<img data-img"), "{html}");

        let inliner = Inliner::new("", &read);
        let mut open = Vec::new();
        let html = sanitize_html("<picture><source srcset=\"a.png 1x, missing.png 2x\"><img src=\"https://x.dev/y.png\"></picture>", &inliner, &mut open);
        assert!(html.contains("<source>") && !html.contains("srcset"), "a candidate left out drops the srcset: {html}");
        assert_eq!(inliner.total.get(), 0, "nothing of it charged");
        assert!(inliner.seen.borrow().is_empty(), "nothing of it registered");
        let img = inliner.img("a.png").unwrap();
        assert_eq!((img.src.as_deref(), img.key), (Some("data:image/png;base64,AQID"), Some(0)));
        // (the same srcset again: its missing candidate isn't read again)
        reads.borrow_mut().clear();
        let _ = sanitize_html("<source srcset=\"missing.png 1x\">", &inliner, &mut open);
        assert!(reads.borrow().is_empty(), "{:?}", reads.borrow());
        // a srcset whose candidates all resolve: charged once, all of them
        let before = inliner.total.get();
        let html = sanitize_html("<source srcset=\"a.png 1x, https://x.dev/z.png 2x\">", &inliner, &mut open);
        assert!(html.contains("srcset=\"data:image/png;base64,AQID 1x, https://x.dev/z.png 2x\""), "{html}");
        assert_eq!(inliner.total.get(), before + "data:image/png;base64,AQID".len());
    }

    /// An image that can't be shown (past the budget, too large, missing) is read once, however often it's repeated;
    /// one past what's left of the budget isn't read at all (the reader is asked for no more than fits).
    #[test]
    fn an_image_left_out_is_not_read_again() {
        let reads = std::cell::Cell::new(0);
        let big = vec![7u8; 1900 * 1024];
        let read = |p: &str, max: usize| {
            reads.set(reads.get() + 1);
            matches!(p, "a.png" | "b.png" | "c.png" | "d.png").then(|| big.clone()).filter(|b| b.len() <= max)
        };
        let md = format!("![a](a.png) ![b](b.png) ![c](c.png) {}", "![d](d.png) ![m](missing.png) ".repeat(2000));
        let html = page(Some(("README.md", &md)), &read);
        assert_eq!(html.matches("data:image/png;base64,").count(), 3, "a, b, c; d past the budget");
        assert_eq!(html.matches("<span class=\"missing-image\">d</span>").count(), 2000);
        assert_eq!(reads.get(), 5, "a, b, c, then d and missing.png once each");
        // past what's left: the reader is asked for at most what fits, so a file's size is checked before reading
        let asked = std::cell::Cell::new(usize::MAX);
        let read = |_: &str, max: usize| {
            asked.set(max);
            None
        };
        let inliner = Inliner::new("", &read);
        inliner.total.set(MAX_PAGE_IMAGES - 1000);
        assert_eq!(inliner.img("x.png"), None);
        assert!(asked.get() * 4 / 3 + "data:image/png;base64,".len() <= 1000, "asked for {}", asked.get());
    }

    /// A README's image sizes and alignment as GitHub shows them: `width`/`height` kept (the style scales an image
    /// down to the page keeping its ratio only where no `height` is given), `align` on blocks and images kept (the
    /// style centers blocks, floats images), badge rows inline.
    #[test]
    fn image_sizes_alignment_and_badge_rows_are_kept() {
        let web = |s: &str| Some(ImgSrc::url(s));
        let html = render_markdown(
            "<div align=\"center\"><img src=\"https://x.dev/logo.svg\" height=\"150\"></div>\n\n<p align=\"center\"><img src=\"https://x.dev/w.png\" width=\"200\"> <img src=\"https://x.dev/wh.png\" width=\"20\" height=\"10\"> <img src=\"https://x.dev/n.png\"></p>\n\n<h1 align=\"center\">Title</h1>\n\n<img align=\"right\" src=\"https://x.dev/r.png\" width=\"80\">\n\n<img align=\"left\" src=\"https://x.dev/l.png\">\n\n<p align=\"center\"><a href=\"https://ci.dev\"><img src=\"https://x.dev/ci.svg\" alt=\"ci\"></a> <a href=\"https://pypi.dev\"><img src=\"https://x.dev/pypi.svg\" alt=\"pypi\"></a></p>\n\n[![ci](https://x.dev/ci.svg)](https://ci.dev) [![pypi](https://x.dev/pypi.svg)](https://pypi.dev)\n",
            &web,
        );
        for kept in [
            "<div align=\"center\"><img src=\"https://x.dev/logo.svg\" height=\"150\"></div>",
            "<img src=\"https://x.dev/w.png\" width=\"200\">",
            "<img src=\"https://x.dev/wh.png\" width=\"20\" height=\"10\">",
            "<img src=\"https://x.dev/n.png\">",
            "<h1 align=\"center\">Title</h1>",
            "<img align=\"right\" src=\"https://x.dev/r.png\" width=\"80\">",
            "<img align=\"left\" src=\"https://x.dev/l.png\">",
            // a badge row: links around images, one paragraph, nothing between them but a space
            "<p align=\"center\"><a href=\"https://ci.dev\" target=\"_blank\" rel=\"noopener noreferrer\"><img src=\"https://x.dev/ci.svg\" alt=\"ci\"></a> <a href=\"https://pypi.dev\"",
            "<p><a href=\"https://ci.dev\" target=\"_blank\" rel=\"noopener noreferrer\"><img src=\"https://x.dev/ci.svg\" alt=\"ci\"></a> <a href=\"https://pypi.dev\"",
        ] {
            assert!(html.contains(kept), "{kept} not in {html}");
        }
        // the style: an image's attributes win (no `height:auto` on one that has a height, no block display or
        // rounded corners on badges); `align` centers blocks and floats images, and the page holds its floats
        let rules: Vec<&str> = STYLE.split('}').map(|r| r.trim()).collect();
        let rule = |sel: &str| rules.iter().find(|r| r.starts_with(&format!("{sel}{{"))).map(|r| r[sel.len() + 1..].to_string());
        let img = rule("img").expect("an img rule");
        assert!(img.contains("max-width:100%") && !img.contains("height") && !img.contains("width:auto") && !img.contains("display") && !img.contains("radius"), "{img}");
        assert_eq!(rule("img:not([height])").as_deref(), Some("height:auto"));
        assert!(!STYLE.contains("img{display") && !STYLE.contains("a img{display"), "badges stay inline");
        assert!(STYLE.contains("[align=center]{text-align:center}") && STYLE.contains("[align=right]{text-align:right}"));
        assert!(STYLE.contains("img[align=right]{float:right") && STYLE.contains("img[align=left]{float:left"));
        assert!(STYLE.contains(".docs::after{content:\"\";display:table;clear:both}"), "floats inside the reported height");
    }

    /// The page looks like a JS component's docs on Bit Cloud: their inset, Bit's font (and the CSP lets it load),
    /// no color-scheme of its own (one unlike the overview's paints the frame opaque).
    #[test]
    fn the_page_is_inset_and_in_bits_font_like_js_docs() {
        assert!(STYLE.contains(".docs{box-sizing:border-box;width:100%;max-width:1440px;padding:20px 40px 10px 40px;"), "legacy's docsMainBlock inset");
        for variant in ["Regular", "Medium", "Bold", "Italic"] {
            assert!(STYLE.contains(&format!("url(\"https://static.bit.dev/circular-xx/CircularXXWeb-{variant}.woff2\")")), "{variant}");
        }
        assert_eq!(STYLE.matches("font-display:swap").count(), 4);
        assert!(STYLE.contains("font-family:\"CircularXX\",-apple-system,"), "Bit's font, then the system's");
        assert!(csp().contains("font-src https://static.bit.dev;"), "{}", csp());
        assert!(!STYLE.contains("color-scheme:"), "no color-scheme");
    }

    /// Prose naming a tag that's dropped with its content (`the <select> element`) loses only the tag: the rest of the
    /// README stays, and the HTML stays balanced.
    #[test]
    fn an_unclosed_dropped_tag_drops_only_itself() {
        for name in DROPPED_WITH_CONTENT {
            let md = format!("Use the <{name}> element here.\n\nNext paragraph stays.\n\n- an [item](https://x.dev)\n\n<div>\nblock <{name}> mention\n</div>\n\nLast words.\n");
            let html = render_markdown(&md, &no_images);
            for kept in ["Use the", "element here.", "Next paragraph stays.", "<a href=\"https://x.dev\"", "block", "mention", "Last words."] {
                assert!(html.contains(kept), "<{name}>: {kept} lost in {html}");
            }
            assert!(!html.to_ascii_lowercase().contains(&format!("<{name}")), "<{name}> kept: {html}");
            assert_eq!(html.matches("<p>").count(), html.matches("</p>").count(), "<{name}>: unbalanced {html}");
            assert_eq!(html.matches("<a ").count(), html.matches("</a>").count(), "<{name}>: unbalanced {html}");
            assert_eq!(html.matches("<div>").count(), html.matches("</div>").count(), "<{name}>: unbalanced {html}");
        }
        // closed in the same paragraph: dropped with what's inside
        let html = render_markdown("a <select>secret</select> b", &no_images);
        assert!(html.contains("a ") && html.contains(" b") && !html.contains("secret"), "{html}");
    }

    #[test]
    fn the_readmes_html_is_balanced() {
        let html = render_markdown("text <b>bold <i>both\n\nnext</b> </span>\n\n<details>\n\n**inside**\n\n", &no_images);
        for t in ["b", "i", "details"] {
            assert_eq!(html.matches(&format!("<{t}>")).count(), html.matches(&format!("</{t}>")).count(), "<{t}>: {html}");
        }
        assert!(!html.contains("</span>"), "a closing tag nothing opened is dropped: {html}");
        assert!(html.contains("<strong>inside</strong>"), "{html}");
    }

    #[test]
    fn email_autolinks_are_mailto_links() {
        let html = render_markdown("write to <dev@example.com>", &no_images);
        assert!(html.contains("<a href=\"mailto:dev@example.com\""), "{html}");
    }

    /// Malformed HTML costs one pass: 1 MB of unterminated tags and quotes.
    #[test]
    fn malformed_html_is_sanitized_in_linear_time() {
        let mut open = Vec::new();
        for unit in ["<a b='", "<div <a b=\"x\" ", "<script>", "<p <!--", "< a <3 "] {
            let raw = format!("<div{}", unit.repeat(1024 * 1024 / unit.len()));
            let t = std::time::Instant::now();
            let _ = sanitize_html(&raw, &no_images, &mut open);
            let _ = render_markdown(&raw, &no_images);
            // (a debug build; a release one is far faster)
            assert!(t.elapsed() < std::time::Duration::from_secs(5), "{unit:?}: {:?}", t.elapsed());
        }
    }

    #[cfg(unix)]
    #[test]
    fn page_for_reads_only_the_versions_regular_files_inside_the_component() {
        let tmp = std::env::temp_dir().join(format!("bitx-lang-overview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let dir = tmp.join("comp");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(tmp.join("secret.png"), b"SECRET").unwrap();
        std::fs::write(dir.join("ok.png"), b"OK").unwrap();
        std::fs::write(dir.join("untracked.png"), b"UNTRACKED").unwrap();
        std::fs::write(dir.join("big.png"), vec![0u8; MAX_IMAGE + 1]).unwrap();
        std::os::unix::fs::symlink(tmp.join("secret.png"), dir.join("link.png")).unwrap();
        let fifo = std::ffi::CString::new(dir.join("fifo.png").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
        std::fs::write(dir.join("README.md"), "![ok](ok.png) ![link](link.png) ![fifo](fifo.png) ![big](big.png) ![untracked](untracked.png)\n").unwrap();
        let files: Vec<Value> = ["README.md", "ok.png", "link.png", "fifo.png", "big.png"].iter().map(|f| json!({ "relativePath": f })).collect();
        let v = json!({ "files": files, "extensions": [] });
        // (a FIFO read would block: done in a thread, so a regression fails instead of hanging)
        let (tx, rx) = std::sync::mpsc::channel();
        let d = dir.clone();
        std::thread::spawn(move || tx.send(page_for(&d, &v)).unwrap());
        let html = rx.recv_timeout(std::time::Duration::from_secs(20)).expect("page_for hung");
        use base64::Engine;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        assert!(html.contains(&b64(b"OK")), "{html}");
        assert!(!html.contains(&b64(b"SECRET")), "a symlink out of the component is never read");
        assert!(!html.contains(&b64(b"UNTRACKED")), "only the Version's files");
        for alt in ["link", "fifo", "big", "untracked"] {
            assert!(html.contains(&format!("<span class=\"missing-image\">{alt}</span>")), "{alt}: {html}");
        }
        // what's checked is the open file: a symlink isn't followed when opened, a FIFO opens without waiting
        assert!(open_no_follow(&dir.join("link.png")).is_err(), "a symlink isn't opened");
        let (tx, rx) = std::sync::mpsc::channel();
        let f = dir.join("fifo.png");
        std::thread::spawn(move || tx.send(open_no_follow(&f).map(|f| f.metadata().map(|m| m.is_file()))).unwrap());
        let opened = rx.recv_timeout(std::time::Duration::from_secs(20)).expect("opening a FIFO waited for a writer");
        assert!(matches!(opened, Ok(Ok(false))), "{opened:?}");
        assert_eq!(read_component_file(&dir, "ok.png", 2).as_deref(), Some(&b"OK"[..]));
        assert_eq!(read_component_file(&dir, "ok.png", 1), None, "larger than asked");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn the_page_leaves_the_title_out_and_reports_its_size_to_the_overview() {
        let html = page(Some(("README.md", "# lo-greeter\n\nHello **there**.\n")), &|_, _| None);
        assert!(html.starts_with("<!doctype html>"));
        assert!(!html.contains("lo-greeter"), "the overview shows the name: {html}");
        assert!(html.contains("Hello <strong>there</strong>."), "{html}");
        // the iframe contract: penpal's handshake, the size event, the load event, the theme
        for s in ["penpal:'syn'", "penpal:'ack'", "methodName:'pub'", "'teambit.preview/preview'", "type:'preview-size'", "_DOM_LOADED_", "theme=dark"] {
            assert!(html.contains(s), "{s} missing");
        }
        assert_eq!(html.matches("<script>").count(), 1, "the page's own script only");
        // its CSP: no request but images, its scripts only by their hashes (each inline script's)
        let csp_at = html.find("<meta http-equiv=\"Content-Security-Policy\" content=\"").expect("a CSP");
        assert!(csp_at < html.find("<script>").unwrap() && csp_at < html.find("<style>").unwrap(), "before what it governs");
        let csp = &html[csp_at..];
        let csp = &csp[csp.find("content=\"").unwrap() + 9..];
        let csp = &csp[..csp.find('"').unwrap()];
        assert!(csp.starts_with("default-src 'none'; script-src 'sha256-"), "{csp}");
        assert!(csp.contains("style-src 'unsafe-inline'") && csp.contains("img-src data: https: http:"), "{csp}");
        assert!(!csp.contains("unsafe-eval") && !csp.contains("script-src 'unsafe-inline'"), "{csp}");
        let mut rest = html.as_str();
        while let Some(at) = rest.find("<script>") {
            let script = &rest[at + 8..];
            let end = script.find("</script>").unwrap();
            assert!(csp.contains(&format!("'{}'", script_hash(&script[..end]))), "an inline script the CSP doesn't allow");
            rest = &script[end..];
        }
        // (the hash is the standard one: sha256 of the text, base64)
        assert_eq!(script_hash("alert(1)"), "sha256-bhHHL3z2vDgxUt0W3dWQOrprscmda2Y5pLsLg4GF+pI=");
        let none = page(None, &|_, _| None);
        assert!(none.contains("has no README.md"), "{none}");
    }

    #[test]
    fn slugs_follow_github() {
        assert_eq!(slugify("Hello, World! v2.0"), "hello-world-v20");
        assert_eq!(slugify("`greet()` API"), "greet-api");
        assert_eq!(slugify("!!!"), "section");
    }
}
