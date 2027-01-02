//! `bitx impact --repo <dir>`: what the workspace's API changes do to another repository that uses its packages.
//! The repo's code is read, never installed or built: every file importing a changed package, and in it each use of
//! what changed - a removed export imported, a call passing fewer arguments than the new signature requires, a
//! changed type used - with its file and line.

use crate::api::{ApiChange, BREAKING, INTERNAL, REVIEW};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use swc_common::{sync::Lrc, FileName, SourceMap, Span, Spanned};
use swc_ecma_ast::*;
use swc_ecma_parser::{EsSyntax, Parser, StringInput, Syntax, TsSyntax};
use swc_ecma_visit::{Visit, VisitWith};

/// One use of a changed export in the consumer
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Use {
    /// relative to the consumer's root, `/` separators
    pub file: String,
    pub line: usize,
    /// the package it comes from, and the export (`retryPayment`, or `Box.size` for a member)
    pub package: String,
    pub export: String,
    /// breaks, review (a changed type used: whether it breaks depends on how), or re-exports (passes a change on to
    /// what imports it from this file, which itself compiles)
    pub verdict: String,
    /// why, in this use's terms: "`PaymentError` was removed", "passes 1 argument, `attempts` is now required"
    pub note: String,
    /// what the verdict rests on: `type-checked` (TypeScript on typed code: .ts, .d.ts), `inferred-from-js`
    /// (TypeScript on plain JavaScript, its types inferred - type arguments erased) or `syntax-only` (no type check:
    /// never a "breaks")
    pub confidence: String,
}

/// TypeScript checked typed code (.ts, .tsx, .d.ts): the only confidence a public count of breaks rests on
pub const TYPE_CHECKED: &str = "type-checked";
/// TypeScript checked plain JavaScript, its types inferred: type arguments are erased (`new Observable<void>` is
/// `new Observable`), so only what doesn't depend on one is a "breaks"
pub const INFERRED_FROM_JS: &str = "inferred-from-js";
/// No type check: what syntax saw, never a "breaks" (it can't tell a call's receiver, nor a type argument)
pub const SYNTAX_ONLY: &str = "syntax-only";
/// A use's verdict where the code touches what changed and nothing there breaks: listed, so who uses a changed export
/// can be told (not a finding: `ConsumerReport::findings`)
pub const SAFE: &str = "safe";
/// A consumer's verdict where it imports what changed and nothing breaks or is left to review, but TypeScript checked
/// none of it (it didn't run, or reached none of the changed code from there): syntax finding nothing isn't "safe"
pub const NOT_CHECKED: &str = "not-checked";

/// What the changes do to one consumer
#[derive(Debug, Clone, Default, Serialize)]
pub struct ConsumerReport {
    /// as given: a path or a git URL, or `name@version` for a package
    pub target: String,
    /// `ConsumerReport::verdict` as it was settled: breaks, review, safe, not-checked or unknown (added to the JSON
    /// with not-checked; absent before)
    #[serde(rename = "verdict", skip_serializing_if = "String::is_empty")]
    pub settled: String,
    /// repo or package
    pub kind: String,
    pub uses: Vec<Use>,
    /// files that import a changed package without using anything that changed
    #[serde(rename = "filesSafe")]
    pub files_safe: usize,
    /// files importing a changed package
    #[serde(rename = "filesUsing")]
    pub files_using: usize,
    /// files that couldn't be read or parsed
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unreadable: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// the commit that was read, when the consumer is a git repository: its uses link to that exact revision
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// the repository's web page (`https://github.com/org/repo`), when its host has one bitx knows how to link into
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web: Option<String>,
    /// what TypeScript made of the consumer's code: the version, the files it checked - or why it didn't run (the uses
    /// are then syntax's)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typescript: Option<ConsumerTypes>,
    /// (a package) its source repository, from its package.json: `--repo` it for a verdict wholly type-checked
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// (a package without declarations of its own) the `@types/<name>@<version>` its declarations came from
    #[serde(rename = "typesFrom", skip_serializing_if = "Option::is_none")]
    pub types_from: Option<String>,
    /// how many changed packages it was checked for (0: not said)
    #[serde(skip)]
    pub packages: usize,
    /// no changed code to type-check against (no API change, and no source that differs): syntax's "safe" stands
    #[serde(skip)]
    pub nothing_to_check: bool,
    /// what the verdict rests on - the weakest of its uses' (`Use::confidence`), or for a safe one, the check it
    /// passed: a public count of breaks takes only `type-checked`
    #[serde(skip_serializing_if = "String::is_empty")]
    pub confidence: String,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// The TypeScript pass over a consumer's code
#[derive(Debug, Clone, Default, Serialize)]
pub struct ConsumerTypes {
    pub ran: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    /// files whose imports reach a change, type-checked (against the new code, and those with errors against the old)
    pub checked: usize,
    /// of those, plain JavaScript: checked as JavaScript, its types inferred
    #[serde(rename = "checkedJs", skip_serializing_if = "is_zero")]
    pub checked_js: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    /// changed packages whose code TypeScript couldn't reach from the consumer (its imports found another copy): their
    /// uses are syntax's
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unreached: Vec<String>,
    pub ms: u64,
}

impl ConsumerReport {
    /// A use's source line on the repository's web page, at the commit that was read: GitHub's and GitLab's blob
    /// URLs. None for other hosts, a package, or a directory that isn't a clone of a known host.
    pub fn line_url(&self, file: &str, line: usize) -> Option<String> {
        let (web, commit) = (self.web.as_deref()?, self.commit.as_deref()?);
        let path: String = file.split('/').map(url_segment).collect::<Vec<_>>().join("/");
        if web.starts_with("https://github.com/") || web.contains("github") {
            Some(format!("{web}/blob/{commit}/{path}#L{line}"))
        } else if web.contains("gitlab") {
            Some(format!("{web}/-/blob/{commit}/{path}#L{line}"))
        } else {
            None
        }
    }

    /// The changed packages its files use, in a sentence: `the package` for one, else `the packages`.
    pub fn the_packages(&self) -> &'static str {
        if self.packages == 1 {
            "the package"
        } else {
            "the packages"
        }
    }

    /// Whether none of the consumer's files imports a changed package: neither syntax nor TypeScript found one
    pub fn imports_nothing(&self) -> bool {
        self.files_using == 0 && self.typescript.as_ref().is_none_or(|t| t.checked == 0)
    }

    /// The uses to act on - what breaks, what to review, what re-exports a change - not those listed as safe
    pub fn findings(&self) -> impl Iterator<Item = &Use> {
        self.uses.iter().filter(|u| u.verdict != SAFE)
    }

    /// What the verdict rests on: the weakest confidence among the uses that make it, else (safe) the check the code
    /// passed - TypeScript's on typed code, on JavaScript, or none
    fn settle_confidence(&mut self) {
        let rank = |c: &str| match c {
            TYPE_CHECKED => 2,
            INFERRED_FROM_JS => 1,
            _ => 0,
        };
        let verdict = self.verdict();
        let making: Vec<&str> = self.uses.iter().filter(|u| u.verdict == verdict || (verdict == "review" && u.verdict == REEXPORTS)).map(|u| u.confidence.as_str()).collect();
        self.confidence = if self.error.is_some() {
            String::new()
        } else if let Some(weakest) = making.iter().min_by_key(|c| rank(c)) {
            weakest.to_string()
        } else {
            match &self.typescript {
                Some(t) if t.ran && t.unreached.is_empty() && t.checked_js == 0 => TYPE_CHECKED.into(),
                Some(t) if t.ran && t.unreached.is_empty() => INFERRED_FROM_JS.into(),
                _ => SYNTAX_ONLY.into(),
            }
        };
    }

    /// breaks, else review, else safe - or not-checked when TypeScript checked none of the files importing what
    /// changed (`NOT_CHECKED`), unknown when the consumer couldn't be read
    pub fn verdict(&self) -> &'static str {
        if self.error.is_some() {
            "unknown"
        } else if self.uses.iter().any(|u| u.verdict == "breaks") {
            "breaks"
        } else if self.uses.iter().any(|u| u.verdict == "review" || u.verdict == REEXPORTS) {
            "review"
        } else if self.unchecked() {
            NOT_CHECKED
        } else {
            "safe"
        }
    }

    /// Whether it imports what changed and TypeScript checked none of those files: it didn't run (no TypeScript, out
    /// of memory, turned off) or reached none of the changed code from there - unless there was nothing to check
    pub fn unchecked(&self) -> bool {
        !self.imports_nothing() && !self.nothing_to_check && !self.typescript.as_ref().is_some_and(|t| t.ran && t.checked > 0)
    }

    /// The verdict, settled into the report (its JSON's `verdict`)
    fn settle(mut self) -> Self {
        self.settled = self.verdict().to_string();
        self
    }
}

/// The changes a consumer could feel, by the module specifier that brings them in (`@acme/checkout-flow`, or
/// `@acme/checkout-flow/sub` for an `exports` subpath's): the export (or `Owner.member`) and its change - and what
/// TypeScript needs to judge the consumer's code: the workspace's packages and the changed components' old sources.
#[derive(Default)]
pub struct Targets {
    pub changes: HashMap<String, Vec<ApiChange>>,
    judge: Option<Judge>,
    /// why the changes couldn't be named for consumers (the workspace couldn't be read): every consumer is unknown
    error: Option<String>,
}

impl From<HashMap<String, Vec<ApiChange>>> for Targets {
    fn from(changes: HashMap<String, Vec<ApiChange>>) -> Self {
        Targets { changes, ..Default::default() }
    }
}

impl Targets {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.judge.as_ref().is_none_or(|j| j.overlays.is_empty())
    }
}

/// What TypeScript reads to judge a consumer: the workspace's packages and, for each changed component, its old code
/// files (relative path → text) - read in place of the new ones.
struct Judge {
    ws_root: PathBuf,
    packages: Vec<JudgePackage>,
    overlays: Vec<(PathBuf, BTreeMap<String, String>)>,
}

/// A workspace package as TypeScript resolves it from a consumer: its name, directory, main file, and each `exports`
/// subpath's source file (`./operators` → `src/operators/index.ts`) - an unbuilt repository's manifest names build
/// output that isn't there, and a consumer's import must reach the source, never another copy of the package
struct JudgePackage {
    name: String,
    dir: PathBuf,
    main: String,
    subpaths: Vec<(String, String)>,
}

/// `api_changes` (by component id) as `Targets`: each component's package name (its package.json `name` in a
/// manifest workspace, Bit's package name otherwise), only the changes that can break a consumer; each changed
/// component's old sources from its current version.
pub fn targets(ws: &crate::workspace::Workspace, api_changes: &BTreeMap<String, Vec<ApiChange>>) -> Targets {
    targets_for(ws, api_changes, &[], None)
}

/// `targets`, TypeScript also given the old sources of `seeds` (the components the impact is computed for, whether
/// or not syntax saw an API change in them) - read at the git revision `base` when there is one, else from each
/// component's current version.
pub fn targets_for(ws: &crate::workspace::Workspace, api_changes: &BTreeMap<String, Vec<ApiChange>>, seeds: &[String], base: Option<&str>) -> Targets {
    let bitmap = match ws.bitmap() {
        Ok(b) => b,
        Err(e) => return Targets { error: Some(format!("the workspace's .bitmap couldn't be read, so the changed packages' names aren't known: {e:#}")), ..Default::default() },
    };
    let mut out = Targets::default();
    let mut packages: Vec<JudgePackage> = Vec::new();
    let mut names: HashMap<String, String> = HashMap::new();
    // a wildcard subpath serving the file of the main entry or of an explicit subpath (`pkg/server/index.js` for
    // `pkg/server`): its specifier, and the one whose changes it has
    let mut aliases: Vec<(String, String)> = Vec::new();
    for e in &bitmap.entries {
        let id = e.id().to_string();
        match package_name(&ws.root, e) {
            Ok(n) => {
                if !e.is_workspace_root() {
                    let dir = ws.root.join(e.root_dir());
                    let pj: serde_json::Value = std::fs::read_to_string(dir.join("package.json")).ok().and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok()).unwrap_or_default();
                    let mut subpaths: Vec<(String, String)> = crate::workspace::manifest::npm_subpath_entries(&dir, &pj).into_iter().map(|(sub, file)| (sub.trim_start_matches("./").to_string(), file)).collect();
                    // (what a wildcard serves - `./types.js` from `"./*": "./dist/esm/*"` - reached at its source too)
                    for (sub, file) in crate::workspace::manifest::npm_wildcard_entries(&dir, &pj) {
                        let sub = sub.trim_start_matches("./").to_string();
                        let canonical = if file == e.main_file() { Some(n.clone()) } else { subpaths.iter().find(|(_, f)| *f == file).map(|(s, _)| format!("{n}/{s}")) };
                        if let Some(c) = canonical {
                            aliases.push((format!("{n}/{sub}"), c));
                        }
                        subpaths.push((sub, file));
                    }
                    packages.push(JudgePackage { name: n.clone(), main: e.main_file().to_string(), dir, subpaths });
                }
                names.insert(id, n);
            }
            // (a changed component's name unknown: no import of it would match, and every consumer would read as safe)
            Err(err) if api_changes.contains_key(&id) => return Targets { error: Some(err), ..Default::default() },
            Err(_) => {}
        }
    }
    // every changed component's package, whether or not its API changed: a file importing one uses the changes (it's
    // counted, and safe when it uses nothing that changed) - not a file that "doesn't import what changed"
    let package_of = |id: &str| names.get(id).cloned().unwrap_or_else(|| crate::deps::detect::component_package_name(&crate::models::ComponentId::parse_scoped(id).0));
    for id in seeds.iter().chain(api_changes.keys()) {
        out.changes.entry(package_of(id)).or_default();
    }
    for (id, changes) in api_changes {
        let pkg = package_of(id);
        for c in changes.iter().filter(|c| c.verdict == BREAKING || c.verdict == REVIEW || conventional_member(c)) {
            // `./sub:Name`: the subpath's own specifier
            let (spec, name) = match c.name.split_once(':').filter(|(s, _)| s.starts_with("./")) {
                Some((sub, n)) => (format!("{pkg}/{}", sub.trim_start_matches("./")), n.to_string()),
                None => (pkg.clone(), c.name.clone()),
            };
            // (a removal that may still be there where syntax can't read it - a const's type, a global base: breaking
            // for the bump, reviewed where it's used)
            let verdict = if c.verdict == BREAKING && c.reason.as_deref().is_some_and(|r| r.contains(crate::api::MAY_STILL_BE_THERE)) { REVIEW.to_string() } else { c.verdict.clone() };
            out.changes.entry(spec).or_default().push(ApiChange { name, verdict, ..c.clone() });
        }
    }
    // (an alias imports what the subpath it serves the file of exports: its changes too)
    for (alias, canonical) in aliases {
        if let Some(list) = out.changes.get(&canonical).filter(|l| !l.is_empty()).cloned() {
            out.changes.entry(alias).or_default().extend(list);
        }
    }
    if typescript_off() {
        return out;
    }
    // the old sources of what changed: what TypeScript reads in their place
    let repo = crate::repo::Repository::open(&ws.scope_path).ok();
    let mut overlays = Vec::new();
    let wanted: BTreeSet<&str> = seeds.iter().map(String::as_str).chain(api_changes.keys().map(String::as_str)).collect();
    for e in bitmap.entries.iter().filter(|e| !e.is_workspace_root() && wanted.contains(e.id().to_string().as_str())) {
        let dir = ws.root.join(e.root_dir());
        let old = match base {
            Some(rev) => old_sources_at(&dir, rev),
            None => repo.as_ref().and_then(|r| old_sources_of(r, e)),
        };
        if let Some(old) = old.filter(|o| sources_differ(&dir, o)) {
            overlays.push((dir, old));
        }
    }
    out.judge = Some(Judge { ws_root: ws.root.clone(), packages, overlays });
    out
}

/// A change to a member internal by convention only (`ZodString._def`, listed as internal API): code elsewhere reading
/// it is told, at review level - it isn't the package's API, but it's read (zod's `_def`)
fn conventional_member(c: &ApiChange) -> bool {
    c.verdict == INTERNAL && matches!(c.kind.as_str(), "property" | "getter") && c.name.split_once('.').is_some_and(|(_, m)| m.starts_with('_') && !m.contains('.'))
}

/// `BITX_IMPACT_TYPESCRIPT=off`: consumers judged by syntax alone
fn typescript_off() -> bool {
    std::env::var("BITX_IMPACT_TYPESCRIPT").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"))
}

/// A component's package name: its package.json's `name`, else (no package.json - Bit generates it) Bit's. A
/// package.json that's there but can't be read or parsed is an error, not a guess.
fn package_name(root: &Path, e: &crate::workspace::BitMapEntry) -> Result<String, String> {
    let generated = || crate::deps::detect::component_package_name(&crate::models::ComponentId::parse_scoped(&e.id().to_string()).0);
    let file = root.join(e.root_dir()).join("package.json");
    match std::fs::read_to_string(&file) {
        Ok(s) => {
            let pj: serde_json::Value = serde_json::from_str(s.trim_start_matches('\u{feff}')).map_err(|err| format!("{} couldn't be parsed, so its package's name isn't known: {err}", file.display()))?;
            Ok(pj["name"].as_str().map(String::from).unwrap_or_else(generated))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(generated()),
        Err(err) => Err(format!("{} couldn't be read, so its package's name isn't known: {err}", file.display())),
    }
}

fn is_code_file(rel: &str) -> bool {
    CODE.iter().any(|x| rel.ends_with(x))
}

/// A component's code files at its current version (from the scope's objects); None when it has none, or one of them
/// can't be read (old sources in part would be judged as files removed).
fn old_sources_of(repo: &crate::repo::Repository, e: &crate::workspace::BitMapEntry) -> Option<BTreeMap<String, String>> {
    if e.version().is_empty() {
        return None;
    }
    let v = crate::models::ModelComponent::load(repo, &e.id()).ok().flatten()?.resolve(e.version()).and_then(|h| crate::models::Version::load(repo, &h).ok().flatten())?;
    let mut out = BTreeMap::new();
    for f in v.value["files"].as_array().into_iter().flatten() {
        let (Some(rel), Some(hash)) = (f["relativePath"].as_str(), f["file"].as_str()) else { continue };
        if !is_code_file(rel) {
            continue;
        }
        let obj = repo.load(hash).ok().flatten()?;
        out.insert(rel.replace('\\', "/"), String::from_utf8_lossy(&obj.body).into_owned());
    }
    Some(out)
}

/// The code files under `dir` at the git revision `rev`; None outside git or when `rev` doesn't have the directory.
fn old_sources_at(dir: &Path, rev: &str) -> Option<BTreeMap<String, String>> {
    let git = |args: &[&str]| -> Option<Vec<u8>> {
        let o = std::process::Command::new("git").arg("-C").arg(dir).args(args).stderr(std::process::Stdio::null()).output().ok()?;
        o.status.success().then_some(o.stdout)
    };
    // each blob's id and path, then every blob read by one `git cat-file --batch` (not a `git show` a file: a library
    // repository's thousands of files took half a minute)
    let list = git(&["ls-tree", "-r", "-z", rev, "--", "."])?;
    let mut wanted: Vec<(String, String)> = Vec::new();
    for entry in list.split(|b| *b == 0).filter(|r| !r.is_empty()).map(|r| String::from_utf8_lossy(r).into_owned()) {
        // `<mode> blob <id>\t<path>`
        let Some((meta, rel)) = entry.split_once('\t') else { continue };
        let mut parts = meta.split(' ');
        let (_, kind, id) = (parts.next(), parts.next(), parts.next());
        if kind != Some("blob") || !is_code_file(rel) || rel.split('/').any(|s| s == "node_modules") {
            continue;
        }
        if let Some(id) = id {
            wanted.push((id.to_string(), rel.to_string()));
        }
    }
    if wanted.is_empty() {
        return None;
    }
    let bodies = cat_blobs(dir, wanted.iter().map(|(id, _)| id.as_str())).filter(|b| b.len() == wanted.len())?;
    Some(wanted.into_iter().map(|(_, rel)| rel).zip(bodies).collect())
}

/// The text of each git blob `ids` names, in order, read by one `git cat-file --batch`; None when one can't be read
fn cat_blobs<'a>(dir: &Path, ids: impl Iterator<Item = &'a str>) -> Option<Vec<String>> {
    use std::io::{BufRead, Read, Write};
    let input: String = ids.map(|id| format!("{id}\n")).collect();
    let mut child = std::process::Command::new("git").arg("-C").arg(dir).args(["cat-file", "--batch"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    // (written from another thread: git answers as it reads, and a full pipe both ways would stall)
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let mut reader = std::io::BufReader::new(child.stdout.take()?);
    let mut out = Vec::new();
    let mut header = String::new();
    loop {
        header.clear();
        if reader.read_line(&mut header).ok()? == 0 {
            break;
        }
        // `<id> blob <size>`, the body, then a newline - or `<id> missing`
        let size: usize = header.trim_end().rsplit(' ').next()?.parse().ok()?;
        let mut body = vec![0u8; size + 1];
        reader.read_exact(&mut body).ok()?;
        body.pop();
        out.push(String::from_utf8_lossy(&body).into_owned());
    }
    let _ = writer.join();
    child.wait().ok()?.success().then_some(out)
}

/// Whether a component's code files now differ from `old` (one edited, added or removed).
fn sources_differ(dir: &Path, old: &BTreeMap<String, String>) -> bool {
    if old.iter().any(|(rel, text)| std::fs::read_to_string(dir.join(rel)).map_or(true, |now| now != *text)) {
        return true;
    }
    let mut files = Vec::new();
    // (a directory that can't be read adds no files: what's known differs or it doesn't)
    collect(dir, &mut files, false, &mut Vec::new());
    files.iter().any(|f| !old.contains_key(&rel(dir, f)))
}

const SKIP_DIRS: &[&str] = &["node_modules", ".git", "dist", "build", "out", "target", "coverage", ".next", ".turbo", ".cache", ".bit"];
const CODE: &[&str] = &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];

/// What `targets` do to the code under `dir` (a repository: its build output skipped)
pub fn check_dir(dir: &Path, label: &str, targets: &Targets) -> ConsumerReport {
    check_tree(dir, label, targets, false)
}

/// A path segment of a URL: what isn't a URL's own character percent-encoded (a space, `#`, `?`).
fn url_segment(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~@+".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// A git remote's web page: `https://github.com/org/repo` for `https://github.com/org/repo.git`,
/// `git@github.com:org/repo.git`, `ssh://git@github.com/org/repo` or `github.com/org/repo` (GitHub and GitLab, hosted
/// or on their own domain when it names them). None for other hosts and local paths.
pub fn web_url(remote: &str) -> Option<String> {
    let r = remote.trim().trim_end_matches('/').trim_end_matches(".git");
    let (host, path) = if let Some(rest) = r.strip_prefix("git@") {
        rest.split_once(':')?
    } else {
        let rest = r.split_once("://").map(|(_, x)| x).unwrap_or(r);
        // (credentials in an https URL are never kept in a link)
        let rest = rest.rsplit_once('@').map(|(_, x)| x).unwrap_or(rest);
        rest.split_once('/')?
    };
    let host = host.split(':').next().unwrap_or(host);
    let known = host.contains("github") || host.contains("gitlab");
    (known && path.contains('/') && !path.starts_with('/')).then(|| format!("https://{host}/{path}"))
}

/// The commit a checkout is at and its origin's web page, when it's a git repository.
fn git_identity(dir: &Path) -> (Option<String>, Option<String>) {
    let git = |args: &[&str]| -> Option<String> {
        let o = std::process::Command::new("git").arg("-C").arg(dir).args(args).stderr(std::process::Stdio::null()).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
    };
    // (a folder inside a repository: its files' paths aren't the repository's, so no links)
    if git(&["rev-parse", "--show-prefix"]).is_some() {
        return (None, None);
    }
    (git(&["rev-parse", "HEAD"]), git(&["remote", "get-url", "origin"]).and_then(|u| web_url(&u)))
}

/// A git URL rather than a path: `https://…`, `git@host:…`, `ssh://…`, `file://…`, or `github.com/org/repo`
pub fn is_git_url(spec: &str) -> bool {
    ["https://", "http://", "ssh://", "git://", "file://", "git@"].iter().any(|p| spec.starts_with(p))
        || ["github.com/", "gitlab.com/", "bitbucket.org/"].iter().any(|h| spec.starts_with(h))
}

/// `bitx impact --repo <path|url>`: a path is read in place; a git URL is cloned (shallow, into
/// `~/.bitx/cache/repos`, with the user's own git access) or, when cloned before, brought to its latest commit
pub fn check_repo(spec: &str, targets: &Targets) -> ConsumerReport {
    if !is_git_url(spec) {
        let (commit, web) = git_identity(Path::new(spec));
        return ConsumerReport { commit, web, ..check_dir(Path::new(spec), spec, targets) };
    }
    let fail = |e: String| ConsumerReport { target: spec.to_string(), kind: "repo".into(), error: Some(e), ..Default::default() }.settle();
    // `github.com/org/repo` is `https://github.com/org/repo`
    let url = if spec.contains("://") || spec.starts_with("git@") { spec.to_string() } else { format!("https://{spec}") };
    let dir = crate::platform::bitx_dir().join("cache").join("repos").join(crate::hash::sha1_hex(url.as_bytes()));
    let git = |args: &[&str], cwd: Option<&Path>| -> Result<(), String> {
        let mut c = std::process::Command::new("git");
        if let Some(d) = cwd {
            c.arg("-C").arg(d);
        }
        // never a credential prompt in the middle of an impact run: a private repo needs access already set up
        let out = c.args(args).env("GIT_TERMINAL_PROMPT", "0").output().map_err(|e| format!("git: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).lines().filter(|l| !l.trim().is_empty()).last().unwrap_or("git failed").to_string())
        }
    };
    let fresh = if dir.join(".git").is_dir() {
        git(&["fetch", "--quiet", "--depth", "1", "origin", "HEAD"], Some(&dir)).and_then(|_| git(&["reset", "--quiet", "--hard", "FETCH_HEAD"], Some(&dir)))
    } else {
        let _ = std::fs::remove_dir_all(&dir);
        if let Some(p) = dir.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        git(&["clone", "--quiet", "--depth", "1", &url, &dir.to_string_lossy()], None)
    };
    if let Err(e) = fresh {
        // (no such repo and a private one look the same to git over https)
        let hint = if ["Username", "Authentication", "not found", "Permission denied", "Repository not found"].iter().any(|k| e.contains(k)) {
            " - no such repository, or no access: a private one needs your git access set up (an SSH key, a credential helper)"
        } else {
            ""
        };
        return fail(format!("couldn't clone {url}{hint}"));
    }
    let (commit, _) = git_identity(&dir);
    ConsumerReport { commit, web: web_url(&url), ..check_tree(&dir, spec, targets, false) }
}

/// `bitx impact --package <name>[@version]`: what `targets` do to a published npm package - its tarball from the
/// registry (as the workspace resolves registries), read whole: a package's code is often its build output
///
/// Its types decide what a verdict rests on: its own declarations (.d.ts, a `types`/`typings` entry) are
/// type-checked, else a matching `@types/<name>`'s; its JavaScript is checked as JavaScript (`INFERRED_FROM_JS`).
/// Its `repository`, when the verdict isn't wholly type-checked, is named: `--repo` it for one that is.
pub fn check_package(ws_root: &Path, spec: &str, targets: &Targets) -> ConsumerReport {
    let fail = |e: String| ConsumerReport { target: spec.to_string(), kind: "package".into(), error: Some(e), ..Default::default() }.settle();
    // `name`, `name@version`, `@scope/name@version`
    let (name, wanted) = match spec.rsplit_once('@').filter(|(n, _)| !n.is_empty()) {
        Some((n, v)) => (n.to_string(), Some(v.to_string())),
        None => (spec.to_string(), None),
    };
    let (dir, version) = match fetch_package(ws_root, &name, wanted.as_deref()) {
        Ok(x) => x,
        Err(e) => return fail(e),
    };
    let mut report = ConsumerReport { kind: "package".into(), ..check_tree(&dir, &format!("{name}@{version}"), targets, true) };
    let pj: serde_json::Value = std::fs::read_to_string(dir.join("package.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    report.source = repository_url(&pj);
    // no declarations of its own: DefinitelyTyped's for its major version, type-checked the same way
    if !has_declarations(&dir, &pj) && !name.starts_with("@types/") {
        let types_name = format!("@types/{}", name.trim_start_matches('@').replacen('/', "__", 1));
        let major = version.split('.').next().unwrap_or("");
        if let Ok((types_dir, types_version)) = fetch_package(ws_root, &types_name, Some(&format!("^{major}"))).or_else(|_| fetch_package(ws_root, &types_name, None)) {
            let t = check_tree(&types_dir, &format!("{types_name}@{types_version}"), targets, true);
            report.uses.extend(t.uses.into_iter().map(|u| Use { file: format!("{types_name}/{}", u.file), ..u }));
            report.files_using += t.files_using;
            report.files_safe += t.files_safe;
            report.types_from = Some(format!("{types_name}@{types_version}"));
            report.settle_confidence();
        }
    }
    report.settle()
}

/// Whether a package has declarations of its own: a `types`/`typings` entry, or a .d.ts anywhere in it
fn has_declarations(dir: &Path, pj: &serde_json::Value) -> bool {
    if pj["types"].is_string() || pj["typings"].is_string() {
        return true;
    }
    let mut files = Vec::new();
    collect(dir, &mut files, true, &mut Vec::new());
    files.iter().any(|f| {
        let s = f.to_string_lossy();
        s.ends_with(".d.ts") || s.ends_with(".d.mts") || s.ends_with(".d.cts")
    })
}

/// A package.json's `repository` as a URL to clone (`git+https://github.com/o/r.git`, `github:o/r`, `o/r`, an
/// object's `url`)
fn repository_url(pj: &serde_json::Value) -> Option<String> {
    let raw = pj["repository"].as_str().or_else(|| pj["repository"]["url"].as_str())?.trim();
    let url = raw.trim_start_matches("git+").trim_end_matches(".git");
    let url = if let Some(r) = url.strip_prefix("github:") {
        format!("https://github.com/{r}")
    } else if !url.contains(':') && url.split('/').count() == 2 {
        format!("https://github.com/{url}")
    } else {
        url.replacen("git://", "https://", 1).replacen("ssh://git@", "https://", 1)
    };
    Some(url).filter(|u| u.starts_with("https://") || u.starts_with("http://"))
}

/// A published package's tarball in bitx's store (fetched once, as the workspace resolves registries): its directory
/// and version - `wanted` a version, a dist-tag, or a range (`^4`: its highest match), else `latest`
fn fetch_package(ws_root: &Path, name: &str, wanted: Option<&str>) -> Result<(PathBuf, String), String> {
    let regs = crate::install::registry::Registries::load(ws_root, crate::global_config::GlobalConfig::load().token());
    let dl = crate::install::registry::Downloader::new();
    let registry = regs.registry_for(name);
    let url = format!("{registry}/{}", name.replacen('/', "%2F", 1));
    let meta = dl.get_json(&regs, &registry, &url).map_err(|e| format!("{e:#}"))?;
    let version = match wanted {
        Some(v) if meta["versions"][v].is_object() => v.to_string(),
        Some(tag) => match meta["dist-tags"][tag].as_str() {
            Some(v) => v.to_string(),
            None => {
                let range = crate::install::range::Range::parse(tag).ok_or_else(|| format!("{name} has no version or tag {tag}"))?;
                range.max_satisfying(meta["versions"].as_object().into_iter().flat_map(|o| o.keys()).map(String::as_str)).map(String::from).ok_or_else(|| format!("{name} has no version or tag {tag}"))?
            }
        },
        None => meta["dist-tags"]["latest"].as_str().map(String::from).ok_or_else(|| format!("{name} has no latest version"))?,
    };
    let integrity = meta["versions"][version.as_str()]["dist"]["integrity"].as_str().map(String::from).ok_or_else(|| format!("{name}@{version} has no integrity in the registry"))?;
    let store = crate::install::registry::Store::open().map_err(|e| format!("{e:#}"))?;
    if !store.has(&integrity) {
        dl.fetch_into_store(&regs, &store, name, &version, &integrity, true).map_err(|e| format!("{e:#}"))?;
    }
    let dir = store.path_for(&integrity).map_err(|e| format!("{e:#}"))?;
    Ok((dir, version))
}

/// A use's verdict for a re-export: the file passes the change on (what imports it from there feels it) and itself
/// compiles
pub const REEXPORTS: &str = "re-exports";

fn check_tree(dir: &Path, label: &str, targets: &Targets, whole: bool) -> ConsumerReport {
    check_tree_unsettled(dir, label, targets, whole).settle()
}

fn check_tree_unsettled(dir: &Path, label: &str, targets: &Targets, whole: bool) -> ConsumerReport {
    let mut report = ConsumerReport { target: label.to_string(), kind: if whole { "package".into() } else { "repo".into() }, ..Default::default() };
    if let Some(e) = &targets.error {
        report.error = Some(e.clone());
        return report;
    }
    if !dir.is_dir() {
        report.error = Some(format!("{} isn't a directory", dir.display()));
        return report;
    }
    // (a package's subpaths - `pkg/sub`, `pkg/types.js` - are the package's, not packages of their own)
    report.packages = targets.changes.keys().filter(|k| !targets.changes.keys().any(|p| k.strip_prefix(p.as_str()).is_some_and(|r| r.starts_with('/')))).count();
    if targets.is_empty() {
        return report;
    }
    let mut files = Vec::new();
    let mut unreadable_dirs = Vec::new();
    collect(dir, &mut files, whole, &mut unreadable_dirs);
    files.sort();
    // (a repository's JavaScript beside its TypeScript source - `router.js` next to `router.ts` - is its build output:
    // the source is what's judged, not a second copy of each use)
    if !whole {
        let typed: std::collections::HashSet<PathBuf> = files.iter().filter(|f| is_typed_file(&f.to_string_lossy()) && !f.to_string_lossy().contains(".d.")).map(|f| f.with_extension("")).collect();
        files.retain(|f| {
            let s = f.to_string_lossy();
            let stem = if s.ends_with(".d.ts") { PathBuf::from(s.trim_end_matches(".d.ts")) } else { f.with_extension("") };
            !((!is_typed_file(&s) || s.ends_with(".d.ts")) && typed.contains(&stem))
        });
    }
    // (a directory that couldn't be read: "safe" would rest on part of the tree - listed as unreadable)
    report.unreadable.extend(unreadable_dirs.iter().map(|d| format!("{}/", rel(dir, d))));
    // each file importing a changed package, with syntax's uses (and whether each is a changed value's: TypeScript
    // can't see that one)
    let mut per_file: BTreeMap<String, Vec<(Use, bool)>> = BTreeMap::new();
    // where each file touches what changed (listed as safe uses where nothing there breaks)
    let mut touched: BTreeMap<String, Vec<Use>> = BTreeMap::new();
    for f in &files {
        let Ok(src) = std::fs::read_to_string(f) else {
            report.unreadable.push(rel(dir, f));
            continue;
        };
        // (a file that doesn't name a changed package can't import it)
        if !targets.changes.keys().any(|spec| src.contains(spec.as_str())) {
            continue;
        }
        match scan_file(f, &src, &targets.changes) {
            Some((imports, uses, touches)) => {
                if imports == 0 {
                    continue;
                }
                let file = rel(dir, f);
                per_file.insert(file.clone(), uses.into_iter().map(|(u, v)| (Use { file: file.clone(), ..u }, v)).collect());
                touched.insert(file.clone(), touches.into_iter().map(|u| Use { file: file.clone(), ..u }).collect());
            }
            None => report.unreadable.push(rel(dir, f)),
        }
    }
    // TypeScript: what of the code whose imports reach a change no longer compiles, use by use - the files it checked
    // take its verdicts (a change's value still read where syntax saw it, a re-export still passing a change on)
    // (a package too: its declarations type-checked, its JavaScript checked as JavaScript - `diag_use`)
    let mut typed: Vec<Use> = Vec::new();
    // the files TypeScript checked whole (none of their packages unreached): their safe uses are as sure as that check
    let mut checked_files: BTreeSet<String> = BTreeSet::new();
    // (no source differs and no API change: nothing for TypeScript to find, so syntax's "safe" stands)
    report.nothing_to_check = targets.judge.as_ref().is_some_and(|j| j.overlays.is_empty()) && targets.changes.values().all(Vec::is_empty);
    if let Some(j) = targets.judge.as_ref().filter(|j| !j.overlays.is_empty()) {
        let started = std::time::Instant::now();
        match run_judge(j, dir, &files) {
            Ok(out) => {
                let checked: BTreeSet<String> = out.checked.iter().cloned().collect();
                let unreached = |spec: &str| out.unreached.iter().any(|u| spec == u || spec.strip_prefix(u.as_str()).is_some_and(|r| r.starts_with('/')));
                // (what syntax judged breaking is TypeScript's to say; a change syntax left to review stays one - and a
                // package TypeScript couldn't reach the changed code of stays syntax's)
                for (file, uses) in per_file.iter_mut() {
                    if checked.contains(file) {
                        uses.retain(|(u, value)| *value || u.verdict == REEXPORTS || u.verdict == "review" || unreached(&u.package));
                    }
                }
                typed.extend(out.diags.iter().map(diag_use));
                let checked_js = checked.iter().filter(|f| !is_typed_file(f)).count();
                checked_files = checked.iter().filter(|f| !touched.get(*f).is_some_and(|t| t.iter().any(|u| unreached(&u.package)))).cloned().collect();
                report.typescript = Some(ConsumerTypes { ran: true, version: out.version, checked: checked.len(), checked_js, skipped: None, unreached: out.unreached, ms: started.elapsed().as_millis() as u64 });
            }
            Err(e) => {
                crate::progress::log(&format!("impact {label}: TypeScript didn't judge it: {e}"));
                report.typescript = Some(ConsumerTypes { skipped: Some(e), ms: started.elapsed().as_millis() as u64, ..Default::default() });
            }
        }
    }
    // what no type check confirmed can't be a "breaks": syntax can't tell a call's receiver (`.next()` on an iterator,
    // on a `Subject<void>`) nor a type argument - a review, saying why
    for uses in per_file.values_mut() {
        for (u, _) in uses.iter_mut().filter(|(u, _)| u.verdict == "breaks") {
            u.verdict = "review".into();
            u.note = format!("can't tell without a type check: {}", u.note);
        }
    }
    // TypeScript's errors: typed code's breaks, confirmed; plain JavaScript's by what they rest on
    for u in typed {
        let list = per_file.entry(u.file.clone()).or_default();
        if !list.iter().any(|(o, _)| o.line == u.line && o.note == u.note) {
            list.push((u, false));
        }
    }
    report.files_using = per_file.len();
    for (file, mut uses) in per_file {
        if uses.is_empty() {
            report.files_safe += 1;
        }
        // where the file touches what changed and nothing there breaks: a safe use, as sure as the check it passed
        let confidence = if !checked_files.contains(&file) {
            SYNTAX_ONLY
        } else if is_typed_file(&file) {
            TYPE_CHECKED
        } else {
            INFERRED_FROM_JS
        };
        for t in touched.remove(&file).unwrap_or_default() {
            if !uses.iter().any(|(u, _)| u.line == t.line && u.export == t.export) {
                uses.push((Use { confidence: confidence.into(), ..t }, false));
            }
        }
        uses.sort_by(|a, b| a.0.line.cmp(&b.0.line).then(a.0.export.cmp(&b.0.export)));
        report.uses.extend(uses.into_iter().map(|(u, _)| u));
    }
    report.settle_confidence();
    report
}

/// What the TypeScript worker found: the files it checked, and the errors the changes cause in them
#[derive(serde::Deserialize, Default)]
struct JudgeOut {
    #[serde(default)]
    version: String,
    #[serde(default)]
    checked: Vec<String>,
    #[serde(default)]
    diags: Vec<JudgeDiag>,
    /// the old sources' errors in the files with errors now (`new_errors` drops the errors now they had too)
    #[serde(default)]
    had: Vec<OldError>,
    #[serde(default)]
    unreached: Vec<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    ms: serde_json::Value,
}

#[derive(serde::Deserialize)]
struct JudgeDiag {
    file: String,
    line: usize,
    code: u32,
    msg: String,
    #[serde(default)]
    spec: String,
    #[serde(default)]
    export: String,
    /// (plain JavaScript) whether the error rests on a type JavaScript erased: a generic's type argument, a
    /// contextual type, an `unknown`/`any` inferred where typed code had a type
    #[serde(default)]
    erased: bool,
    /// where it starts in the file (its offset), its message on one line without `import("…")` paths, the statement
    /// holding it and the assignment holding it (a declaration, property, attribute, parameter or JSX element; both
    /// `start:end`): for matching it against the old sources' errors (`new_errors`)
    #[serde(default)]
    start: usize,
    #[serde(default)]
    norm: String,
    #[serde(default)]
    statement: String,
    #[serde(default)]
    node: String,
}

/// One of the old sources' errors in a consumer's file (the same text in both programs: its offsets compare)
#[derive(serde::Deserialize, Clone, Debug)]
struct OldError {
    file: String,
    start: usize,
    code: u32,
    #[serde(default)]
    norm: String,
    #[serde(default)]
    statement: String,
    #[serde(default)]
    node: String,
}

/// The codes TypeScript names one failed assignment by, by how it elaborates the two types: the same assignment
/// failing under one before and another after is the same failure (`new_errors`). Under `exactOptionalPropertyTypes`
/// TypeScript reports one on the property (2412) or on the declaration (2375).
const ONE_ASSIGNMENT_FAILURE: &[u32] = &[2322, 2375, 2412, 2719];

/// A call's wrong argument count: "Expected 1-2 arguments, but got 3." (2554), "Expected at least 1 arguments, but
/// got 0." (2555) - the worker's `node` for one is the call
const ARGUMENT_COUNT: &[u32] = &[2554, 2555];

/// The argument counts a wrong-count message says a call takes, as (fewest, most): "Expected 2 arguments" (2, 2),
/// "Expected 1-2 arguments" (1, 2), "Expected at least 1 arguments" (1, unbounded)
fn expected_arguments(norm: &str) -> Option<(u32, u32)> {
    let rest = norm.strip_prefix("Expected ")?;
    let (range, _) = rest.split_once(" argument")?;
    if let Some(n) = range.strip_prefix("at least ") {
        return Some((n.parse().ok()?, u32::MAX));
    }
    match range.split_once('-') {
        Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
        None => range.parse().ok().map(|n| (n, n)),
    }
}

/// Whether a wrong argument count now (`now`) expects every count the old one did (`before`) and maybe more - an
/// optional parameter added, not one made required: still the call's old error, not a new one
fn accepts_as_many(before: &str, now: &str) -> bool {
    matches!((expected_arguments(before), expected_arguments(now)), (Some((b0, b1)), Some((n0, n1))) if n0 <= b0 && n1 >= b1)
}

/// Whether two `start:end` spans overlap - one holding the other, as a declaration holds its properties
fn spans_overlap(a: &str, b: &str) -> bool {
    let span = |s: &str| s.split_once(':').and_then(|(x, y)| Some((x.parse::<usize>().ok()?, y.parse::<usize>().ok()?)));
    matches!((span(a), span(b)), (Some((a0, a1)), Some((b0, b1))) if a0 < b1 && b0 < a1)
}

/// The errors now (`now`) that the old sources (`had`) didn't give: the change's. Each old error accounts for at most
/// one error now, and when which one it is isn't clear the error now stays (a false break over a hidden one):
/// 1. the same file, position and code, whatever the message (it prints the library's types: a union widened, an
///    optional parameter added reword it);
///    or a wrong argument count (`ARGUMENT_COUNT`) on the same call passing as many arguments, now expecting every
///    count it did (`accepts_as_many`: an optional parameter added - TypeScript puts an excess on the first excess
///    argument, which that moves) - no more of them now than before;
/// 2. else the same code and message on another node of the same statement - only when the old sources have at least
///    as many of those left in it as there are now (a wrong argument count only by its call: rule 1);
/// 3. else a failed assignment named by another code (`ONE_ASSIGNMENT_FAILURE`: TS2412 on the property before, TS2375
///    on the declaration after) in the same statement, the two on one assignment (one's node holds the other's) -
///    only when it's the one such error left in the statement, now and before.
///
/// An error with another message (a member now missing) is never one an old error elsewhere in its file or statement
/// accounts for (`Cannot find name 'jest'`), nor is one at another place with the same message (another call's).
/// (The worker settles rule 1 itself, for the files' errors it always had: `consumers_types.js`.)
fn new_errors(now: Vec<JudgeDiag>, had: &[OldError]) -> Vec<JudgeDiag> {
    let mut taken = vec![false; had.len()];
    let mut old = vec![false; now.len()];
    let mut at: HashMap<(&str, usize, u32), Vec<usize>> = HashMap::new();
    for (j, h) in had.iter().enumerate().rev() {
        at.entry((&h.file, h.start, h.code)).or_default().push(j);
    }
    for (i, d) in now.iter().enumerate() {
        if let Some(j) = at.get_mut(&(d.file.as_str(), d.start, d.code)).and_then(Vec::pop) {
            taken[j] = true;
            old[i] = true;
        }
    }
    // (left over, by statement and what they say: the errors now and the old ones, by index)
    type Pairs = (Vec<usize>, Vec<usize>);
    // a wrong argument count on the same call, passing as many, now expecting what it did and more (TypeScript reports
    // an excess on the first excess argument: an optional parameter added moves it) - no more of them now than before
    let got = |code: u32, norm: &str| -> Option<String> { norm.rsplit_once("but got ").filter(|_| ARGUMENT_COUNT.contains(&code)).map(|(_, n)| n.to_string()) };
    let mut count: BTreeMap<(&str, u32, &str, String), Pairs> = BTreeMap::new();
    for (i, d) in now.iter().enumerate().filter(|(i, d)| !old[*i] && !d.node.is_empty()) {
        if let Some(n) = got(d.code, &d.norm) {
            count.entry((&d.file, d.code, &d.node, n)).or_default().0.push(i);
        }
    }
    for (j, h) in had.iter().enumerate().filter(|(j, _)| !taken[*j]) {
        if let Some(g) = got(h.code, &h.norm).and_then(|n| count.get_mut(&(h.file.as_str(), h.code, h.node.as_str(), n))) {
            g.1.push(j);
        }
    }
    for (is, js) in count.values() {
        if is.len() <= js.len() && is.iter().zip(js).all(|(&i, &j)| accepts_as_many(&had[j].norm, &now[i].norm)) {
            for (&i, &j) in is.iter().zip(js) {
                old[i] = true;
                taken[j] = true;
            }
        }
    }
    // (not a wrong argument count: which call it's about is known - in `h(f(1))` f's isn't h's, said alike)
    let mut same: BTreeMap<(&str, &str, u32, &str), Pairs> = BTreeMap::new();
    for (i, d) in now.iter().enumerate().filter(|(i, d)| !old[*i] && !d.statement.is_empty() && !ARGUMENT_COUNT.contains(&d.code)) {
        same.entry((&d.file, &d.statement, d.code, &d.norm)).or_default().0.push(i);
    }
    for (j, h) in had.iter().enumerate().filter(|(j, _)| !taken[*j]) {
        if let Some(g) = same.get_mut(&(h.file.as_str(), h.statement.as_str(), h.code, h.norm.as_str())) {
            g.1.push(j);
        }
    }
    for (is, js) in same.values() {
        if is.len() <= js.len() {
            for (&i, &j) in is.iter().zip(js) {
                old[i] = true;
                taken[j] = true;
            }
        }
    }
    let mut renamed: BTreeMap<(&str, &str), Pairs> = BTreeMap::new();
    for (i, d) in now.iter().enumerate().filter(|(i, d)| !old[*i] && !d.statement.is_empty() && ONE_ASSIGNMENT_FAILURE.contains(&d.code)) {
        renamed.entry((&d.file, &d.statement)).or_default().0.push(i);
    }
    for (j, h) in had.iter().enumerate().filter(|(j, h)| !taken[*j] && ONE_ASSIGNMENT_FAILURE.contains(&h.code)) {
        if let Some(g) = renamed.get_mut(&(h.file.as_str(), h.statement.as_str())) {
            g.1.push(j);
        }
    }
    for (is, js) in renamed.values() {
        if let ([i], [j]) = (is.as_slice(), js.as_slice()) {
            if now[*i].code != had[*j].code && spans_overlap(&now[*i].node, &had[*j].node) {
                old[*i] = true;
                taken[*j] = true;
            }
        }
    }
    now.into_iter().zip(old).filter(|(_, o)| !o).map(|(d, _)| d).collect()
}

/// TypeScript's errors in plain JavaScript that don't depend on a type argument: an export or module that's gone
/// (2305, 2307, 2614, 2724), a member gone from a known class or module (2339, 2551), a call to a non-generic
/// function passing fewer arguments than it now requires (2554, 2555) - the worker says when the type involved was
/// erased (`JudgeDiag::erased`)
const JS_ROBUST: &[u32] = &[2305, 2307, 2614, 2724, 2339, 2551, 2554, 2555];

/// A TypeScript error in a consumer's file, as a use: typed code's is a type-checked "breaks"; plain JavaScript's only
/// when it doesn't rest on an erased type (else a review: likely, not confirmed)
fn diag_use(d: &JudgeDiag) -> Use {
    let what = if d.export.is_empty() || d.export == "*" { String::new() } else { format!("`{}`: ", d.export) };
    let (verdict, confidence, note) = if is_typed_file(&d.file) {
        ("breaks", TYPE_CHECKED, format!("{what}{} (TS{})", d.msg, d.code))
    } else if JS_ROBUST.contains(&d.code) && !d.erased {
        ("breaks", INFERRED_FROM_JS, format!("{what}{} (TS{}, plain JavaScript)", d.msg, d.code))
    } else {
        ("review", INFERRED_FROM_JS, format!("likely, not confirmed (no types: plain JavaScript erases type arguments): {what}{} (TS{})", d.msg, d.code))
    };
    Use { file: d.file.clone(), line: d.line, package: d.spec.clone(), export: if d.export.is_empty() { d.spec.clone() } else { d.export.clone() }, verdict: verdict.into(), note, confidence: confidence.into() }
}

const CONSUMER_TYPES_SCRIPT: &str = include_str!("consumers_types.js");

/// Type-checks the TypeScript among `files` (the consumer at `dir`) with the consumer's compiler options, against the
/// workspace now and with the changed components' old sources (`consumers_types.js`).
fn run_judge(j: &Judge, dir: &Path, files: &[PathBuf]) -> Result<JudgeOut, String> {
    use std::io::Write;
    // (typed code type-checked; plain JavaScript checked as JavaScript, its verdicts by confidence: `diag_use`)
    let ts_files: Vec<&PathBuf> = files.iter().filter(|f| is_code_file(&f.to_string_lossy())).collect();
    if ts_files.is_empty() {
        return Ok(JudgeOut::default());
    }
    let node = crate::env_host::node_binary().ok_or("node isn't installed")?;
    // (without Windows' verbatim prefix: Node can't take one)
    let abs = |p: &Path| crate::platform::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let root = abs(dir);
    let ws_root = abs(&j.ws_root);
    let input = serde_json::json!({
        "root": root,
        "wsRoot": ws_root,
        "outside": !root.starts_with(&ws_root),
        "files": ts_files.iter().map(|f| abs(f)).collect::<Vec<_>>(),
        "packages": j.packages.iter().map(|p| serde_json::json!([p.name, p.dir, p.main, p.subpaths.iter().cloned().collect::<BTreeMap<_, _>>()])).collect::<Vec<_>>(),
        "overlays": j.overlays.iter().map(|(d, files)| serde_json::json!({ "dir": abs(d), "files": files })).collect::<Vec<_>>(),
    });
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let script = std::env::temp_dir().join(format!("bitx-consumer-types-{}-{nanos}.js", std::process::id()));
    std::fs::write(&script, CONSUMER_TYPES_SCRIPT).map_err(|e| format!("{}: {e}", script.display()))?;
    let mut cmd = crate::env_host::node_command(&node);
    // (a large repository's program needs more than node's default heap: scaled to its files, the machine's memory
    // permitting - `BITX_IMPACT_TS_HEAP_MB` sets it, else a `--max-old-space-size` in NODE_OPTIONS stands)
    let set = std::env::var(HEAP_ENV).ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|mb| *mb > 0);
    let heap = set.or_else(|| (!std::env::var("NODE_OPTIONS").is_ok_and(|o| o.contains("max-old-space-size"))).then(|| judge_heap_mb(ts_files.len(), total_memory_mb())));
    if let Some(mb) = heap {
        cmd.arg(format!("--max-old-space-size={mb}"));
        crate::progress::log(&format!("impact --repo: the TypeScript worker's heap: {mb} MB for {} files", ts_files.len()));
    }
    let mut child = cmd.arg(&script).current_dir(&root).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().map_err(|e| format!("node: {e}"))?;
    let feed = input.to_string();
    let mut stdin = child.stdin.take().expect("stdin");
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(feed.as_bytes());
    });
    let out = child.wait_with_output().map_err(|e| format!("node: {e}"))?;
    let _ = writer.join();
    let _ = std::fs::remove_file(&script);
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        crate::progress::log(&format!("impact --repo: the TypeScript worker exited with {}: {err}", out.status));
        let why = worker_failure(&err, out.status.code());
        // (out of memory: at what heap, and how to give it more)
        return Err(match heap {
            Some(mb) if why.contains("ran out of memory") => format!("{why} at a {mb} MB heap · {HEAP_ENV}=<MB> raises it"),
            _ => why,
        });
    }
    let mut r: JudgeOut = serde_json::from_slice(&out.stdout).map_err(|e| format!("TypeScript's answer couldn't be read: {e}"))?;
    if let Some(e) = &r.error {
        return Err(e.lines().next().unwrap_or(e).to_string());
    }
    // (an error the consumer had with the old sources too isn't the change's)
    r.diags = new_errors(std::mem::take(&mut r.diags), &std::mem::take(&mut r.had));
    // (the worker's paths are the files' real ones: relative to the consumer's root here)
    let local = |p: &str| rel(&root, Path::new(p));
    r.checked = r.checked.iter().map(|p| local(p)).collect();
    for d in &mut r.diags {
        d.file = local(&d.file);
    }
    crate::progress::log(&format!("impact --repo: TypeScript {} checked {} of {} files ({} errors from the changes): {}", r.version, r.checked.len(), ts_files.len(), r.diags.len(), r.ms));
    Ok(r)
}

/// The TypeScript worker's heap in MB, when set: `BITX_IMPACT_TS_HEAP_MB=16384`
const HEAP_ENV: &str = "BITX_IMPACT_TS_HEAP_MB";

/// The TypeScript worker's heap for a consumer of `files` code files: 2 GB and 3 MB a file (a 4,760-file repository
/// needed 16 GB), never below the 8 GB it always had, nor above three quarters of the machine's memory (`total_mb`;
/// 16 GB when it isn't known) unless that's below 8 GB.
fn judge_heap_mb(files: usize, total_mb: Option<u64>) -> u64 {
    const FLOOR: u64 = 8192;
    let cap = total_mb.map(|t| t / 4 * 3).unwrap_or(16384).max(FLOOR);
    (2048 + files as u64 * 3).clamp(FLOOR, cap)
}

/// The machine's physical memory in MB, when it can be read
fn total_memory_mb() -> Option<u64> {
    #[cfg(unix)]
    {
        // SAFETY: sysconf reads system configuration and has no preconditions
        let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
        (pages > 0 && size > 0).then(|| (pages as u64).saturating_mul(size as u64) / (1024 * 1024))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Why the TypeScript worker died, in a reader's terms: Node's own fatal line (`FATAL ERROR: … heap out of memory`,
/// `RangeError: Maximum call stack size exceeded`), not the last line of a native stack trace (`start [/usr/lib/dyld]`)
fn worker_failure(stderr: &str, code: Option<i32>) -> String {
    let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let fatal = lines.iter().find(|l| l.contains("FATAL ERROR") || l.contains("out of memory") || l.contains("Maximum call stack"));
    let error = lines.iter().find(|l| l.starts_with("Error") || l.starts_with("TypeError") || l.starts_with("RangeError") || l.contains("Error: "));
    match fatal.or(error) {
        Some(l) if l.contains("heap") || l.contains("out of memory") => format!("the TypeScript worker ran out of memory ({l})"),
        Some(l) => format!("the TypeScript worker crashed: {l}"),
        None => match code {
            Some(c) => format!("the TypeScript worker exited with code {c}"),
            None => "the TypeScript worker was killed by a signal".to_string(),
        },
    }
}

/// TypeScript source or declarations - typed code, as opposed to plain JavaScript
fn is_typed_file(f: &str) -> bool {
    [".ts", ".tsx", ".mts", ".cts"].iter().any(|x| f.ends_with(x))
}

fn rel(root: &Path, f: &Path) -> String {
    f.strip_prefix(root).unwrap_or(f).to_string_lossy().replace('\\', "/")
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>, whole: bool, unreadable: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        unreadable.push(dir.to_path_buf());
        return;
    };
    for e in rd {
        let Ok(e) = e else {
            unreadable.push(dir.to_path_buf());
            continue;
        };
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(ft) = e.file_type() else {
            unreadable.push(p);
            continue;
        };
        if ft.is_dir() {
            let skip = if whole { name == "node_modules" } else { SKIP_DIRS.contains(&name.as_str()) || name.starts_with('.') };
            if !skip {
                collect(&p, out, whole, unreadable);
            }
        } else if ft.is_file() && CODE.iter().any(|x| name.ends_with(x)) {
            out.push(p);
        }
    }
}

/// What one bound name stands for: the specifier it came from and the export (None: the whole module, a namespace)
#[derive(Clone)]
struct Binding {
    spec: String,
    export: Option<String>,
}

/// A JSX element whose tag is an imported binding: its attributes (name, line, a string literal's value)
struct JsxUse {
    tag: String,
    line: usize,
    attrs: Vec<(String, usize, Option<String>)>,
    spread: bool,
}

/// An object literal made for an imported binding (annotated with its type, `satisfies`/`as` it, or passed to it):
/// the bindings, its keys (name, line, a string literal's value)
struct ObjUse {
    ctx: Vec<String>,
    line: usize,
    keys: Vec<(String, usize, Option<String>)>,
    spread: bool,
}

struct Scan<'a> {
    targets: &'a HashMap<String, Vec<ApiChange>>,
    cm: Lrc<SourceMap>,
    bindings: HashMap<String, Binding>,
    /// (binding's local name or `ns.Export`, line, Some(argument count) for a call)
    refs: Vec<(String, usize, Option<usize>)>,
    /// (spec, export, line, a re-export): imported (or re-exported) by name
    imported: Vec<(String, String, usize, bool)>,
    imports: usize,
    /// spans of the import specifiers: not references
    decl_spans: BTreeSet<(u32, u32)>,
    jsx: Vec<JsxUse>,
    objects: Vec<ObjUse>,
    /// `Binding.member` (the binding's local name or `ns.Export`), line
    members: Vec<(String, String, usize)>,
    /// `.member` read on anything, and keys destructured: (member, line)
    reads: Vec<(String, usize)>,
    /// `.member(…)` called on anything: (member, line, argument count)
    member_calls: Vec<(String, usize, usize)>,
    /// a binding named as a type (`Box<A, B>`, `extends Box<A>`, `implements I<A>`, `new Box<A>()`): (binding's local
    /// name or `ns.Export`, line, type argument count)
    type_refs: Vec<(String, usize, usize)>,
    /// `super(…)` in a class extending a binding: (binding, line, argument count)
    super_calls: Vec<(String, usize, usize)>,
    /// a class extending a binding with no `super(…)` of its own (its implicit constructor): (binding, line)
    implicit_extends: Vec<(String, usize)>,
    /// the binding the class being read extends
    extending: Option<String>,
    /// the members internal by convention whose changes are targets (`_def`): what's read through one is its type's
    internal_members: std::collections::HashSet<String>,
    /// the fields the file's own classes declare (a class extending no binding): a field of theirs named as an
    /// internal member (`_def`) is theirs - what's read through it is read as ever
    own_fields: std::collections::HashSet<String>,
    /// inside a class of the file's own (extending no binding): `this._def` is its own field
    in_own_class: bool,
    /// reads and calls through an internal member, until it's known whether the file's own classes declare a field of
    /// its name: (field, member, line) and (field, member, line, argument count)
    deferred_reads: Vec<(String, String, usize)>,
    deferred_calls: Vec<(String, String, usize, usize)>,
    /// string literals: (value, line)
    literals: Vec<(String, usize)>,
}

impl Scan<'_> {
    fn line(&self, span: Span) -> usize {
        self.cm.lookup_char_pos(span.lo).line
    }
    /// a changed package's specifier, or a subpath of one (`@acme/pkg/sub`: the package is imported, whether or not
    /// the subpath has changes of its own)
    fn wanted(&self, spec: &str) -> bool {
        self.targets.contains_key(spec) || self.targets.keys().any(|k| spec.strip_prefix(k.as_str()).is_some_and(|rest| rest.starts_with('/')))
    }
    fn bind(&mut self, local: &Ident, spec: &str, export: Option<String>) {
        self.decl_spans.insert((local.span.lo.0, local.span.hi.0));
        if let Some(e) = &export {
            let line = self.line(local.span);
            self.imported.push((spec.to_string(), e.clone(), line, false));
        }
        self.bindings.insert(local.sym.to_string(), Binding { spec: spec.to_string(), export });
    }
    /// The bindings a type names (`Props`, `ns.Props`, inside generics and unions too)
    fn type_bindings(&self, t: &TsType) -> Vec<String> {
        struct Names<'b>(&'b HashMap<String, Binding>, Vec<String>);
        impl Visit for Names<'_> {
            fn visit_ts_type_ref(&mut self, t: &TsTypeRef) {
                match &t.type_name {
                    TsEntityName::Ident(i) if self.0.contains_key(&*i.sym) => self.1.push(i.sym.to_string()),
                    TsEntityName::TsQualifiedName(q) => {
                        if let TsEntityName::Ident(o) = &q.left {
                            if self.0.get(&*o.sym).is_some_and(|b| b.export.is_none()) {
                                self.1.push(format!("{}.{}", o.sym, q.right.sym));
                            }
                        }
                    }
                    _ => {}
                }
                t.visit_children_with(self);
            }
        }
        let mut n = Names(&self.bindings, Vec::new());
        t.visit_with(&mut n);
        n.1
    }
    /// The binding an expression names (`Button`, `ns.Button`), if it's one
    /// The internal member (`_def`) an expression reads through, when it's a changed target's - not `this._def` in a
    /// class of the file's own, its own field
    fn through_internal(&self, obj: &Expr) -> Option<String> {
        let (field, on) = match obj {
            Expr::Member(MemberExpr { prop: MemberProp::Ident(i), obj, .. }) => (i, obj),
            Expr::OptChain(o) => match &*o.base {
                OptChainBase::Member(MemberExpr { prop: MemberProp::Ident(i), obj, .. }) => (i, obj),
                _ => return None,
            },
            _ => return None,
        };
        if !self.internal_members.contains(&*field.sym) || (self.in_own_class && matches!(&**on, Expr::This(_))) {
            return None;
        }
        Some(field.sym.to_string())
    }

    fn binding_of(&self, e: &Expr) -> Option<String> {
        match e {
            Expr::Ident(i) if self.bindings.contains_key(&*i.sym) => Some(i.sym.to_string()),
            Expr::Member(m) => match (&*m.obj, &m.prop) {
                (Expr::Ident(o), MemberProp::Ident(p)) if self.bindings.get(&*o.sym).is_some_and(|b| b.export.is_none()) => Some(format!("{}.{}", o.sym, p.sym)),
                _ => None,
            },
            _ => None,
        }
    }
    fn object(&mut self, o: &ObjectLit, ctx: Vec<String>) {
        if ctx.is_empty() {
            return;
        }
        let mut keys = Vec::new();
        let mut spread = false;
        for p in &o.props {
            match p {
                PropOrSpread::Spread(_) => spread = true,
                PropOrSpread::Prop(p) => {
                    let (name, value) = match &**p {
                        Prop::Shorthand(i) => (i.sym.to_string(), None),
                        Prop::KeyValue(kv) => (prop_name(&kv.key), str_lit(&kv.value)),
                        Prop::Method(m) => (prop_name(&m.key), None),
                        Prop::Getter(g) => (prop_name(&g.key), None),
                        Prop::Setter(s) => (prop_name(&s.key), None),
                        _ => continue,
                    };
                    keys.push((name, self.line(p.span()), value));
                }
            }
        }
        let line = self.line(o.span);
        self.objects.push(ObjUse { ctx, line, keys, spread });
    }
}

fn prop_name(p: &PropName) -> String {
    match p {
        PropName::Ident(i) => i.sym.to_string(),
        PropName::Str(s) => s.value.to_string_lossy().to_string(),
        PropName::Num(n) => n.value.to_string(),
        _ => String::new(),
    }
}

fn str_lit(e: &Expr) -> Option<String> {
    match e {
        Expr::Lit(Lit::Str(s)) => Some(s.value.to_string_lossy().to_string()),
        Expr::Tpl(t) if t.exprs.is_empty() && t.quasis.len() == 1 => Some(t.quasis[0].raw.to_string()),
        Expr::Paren(p) => str_lit(&p.expr),
        Expr::TsAs(a) => str_lit(&a.expr),
        Expr::TsConstAssertion(a) => str_lit(&a.expr),
        _ => None,
    }
}

fn module_export_name(n: &ModuleExportName) -> String {
    match n {
        ModuleExportName::Ident(i) => i.sym.to_string(),
        ModuleExportName::Str(s) => s.value.to_string_lossy().to_string(),
    }
}

fn require_spec(e: &Expr) -> Option<String> {
    let Expr::Call(c) = e else { return None };
    let Callee::Expr(callee) = &c.callee else { return None };
    let Expr::Ident(i) = &**callee else { return None };
    if &*i.sym != "require" {
        return None;
    }
    match c.args.first().map(|a| &*a.expr) {
        Some(Expr::Lit(Lit::Str(s))) => Some(s.value.to_string_lossy().to_string()),
        _ => None,
    }
}

impl Visit for Scan<'_> {
    fn visit_import_decl(&mut self, d: &ImportDecl) {
        let spec = d.src.value.to_string_lossy().to_string();
        if !self.wanted(&spec) {
            return;
        }
        self.imports += 1;
        for s in &d.specifiers {
            match s {
                ImportSpecifier::Named(n) => {
                    let export = n.imported.as_ref().map(module_export_name).unwrap_or_else(|| n.local.sym.to_string());
                    self.bind(&n.local, &spec, Some(export));
                }
                ImportSpecifier::Default(d) => self.bind(&d.local, &spec, Some("default".into())),
                ImportSpecifier::Namespace(ns) => self.bind(&ns.local, &spec, None),
            }
        }
    }

    // `export { X } from 'pkg'`, `export * from 'pkg'`: a re-export passes the change on
    fn visit_named_export(&mut self, e: &NamedExport) {
        let Some(src) = &e.src else { return };
        let spec = src.value.to_string_lossy().to_string();
        if !self.wanted(&spec) {
            return;
        }
        self.imports += 1;
        let line = self.line(e.span);
        for s in &e.specifiers {
            if let ExportSpecifier::Named(n) = s {
                self.imported.push((spec.clone(), module_export_name(&n.orig), line, true));
            }
        }
    }

    fn visit_export_all(&mut self, e: &ExportAll) {
        let spec = e.src.value.to_string_lossy().to_string();
        if self.wanted(&spec) {
            self.imports += 1;
            let line = self.line(e.span);
            // everything passes on: each changed export is re-exported here
            for c in self.targets.get(&spec).into_iter().flatten() {
                self.imported.push((spec.clone(), c.name.split('.').next().unwrap_or(&c.name).to_string(), line, true));
            }
        }
    }

    // `const { X: y } = require('pkg')`, `const m = require('pkg')`; `const p: Props = { … }`
    fn visit_var_declarator(&mut self, d: &VarDeclarator) {
        if let Some(spec) = d.init.as_deref().and_then(require_spec).filter(|s| self.wanted(s)) {
            self.imports += 1;
            match &d.name {
                Pat::Ident(b) => self.bind(&b.id, &spec, None),
                Pat::Object(o) => {
                    for p in &o.props {
                        match p {
                            ObjectPatProp::Assign(a) => self.bind(&a.key.id, &spec, Some(a.key.sym.to_string())),
                            ObjectPatProp::KeyValue(kv) => {
                                if let (PropName::Ident(k), Pat::Ident(v)) = (&kv.key, &*kv.value) {
                                    self.bind(&v.id, &spec, Some(k.sym.to_string()));
                                }
                            }
                            ObjectPatProp::Rest(_) => {}
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        if let (Pat::Ident(b), Some(Expr::Object(o))) = (&d.name, d.init.as_deref()) {
            if let Some(t) = &b.type_ann {
                let ctx = self.type_bindings(&t.type_ann);
                self.object(o, ctx);
            }
        }
        d.visit_children_with(self);
    }

    fn visit_ts_satisfies_expr(&mut self, e: &TsSatisfiesExpr) {
        if let Expr::Object(o) = &*e.expr {
            let ctx = self.type_bindings(&e.type_ann);
            self.object(o, ctx);
        }
        e.visit_children_with(self);
    }

    fn visit_ts_as_expr(&mut self, e: &TsAsExpr) {
        if let Expr::Object(o) = &*e.expr {
            let ctx = self.type_bindings(&e.type_ann);
            self.object(o, ctx);
        }
        e.visit_children_with(self);
    }

    fn visit_call_expr(&mut self, c: &CallExpr) {
        if let (Callee::Super(_), Some(b)) = (&c.callee, self.extending.clone()) {
            let line = self.line(c.span);
            let n = if c.args.iter().any(|a| a.spread.is_some()) { usize::MAX } else { c.args.len() };
            self.super_calls.push((b, line, n));
        }
        if let Callee::Expr(callee) = &c.callee {
            let n = c.args.len();
            let line = self.line(c.span);
            if let Some(b) = self.binding_of(callee) {
                self.refs.push((b.clone(), line, Some(n)));
                for a in &c.args {
                    if let Expr::Object(o) = &*a.expr {
                        self.object(o, vec![b.clone()]);
                    }
                    a.visit_with(self);
                }
                return;
            }
            if let Expr::Member(MemberExpr { prop: MemberProp::Ident(p), obj, .. }) = &**callee {
                // (a spread argument passes any number of them; a call through an internal member - `x._def.shape()`
                // - is that member's type's)
                let n = if c.args.iter().any(|a| a.spread.is_some()) { usize::MAX } else { n };
                match self.through_internal(obj) {
                    Some(field) => self.deferred_calls.push((field, p.sym.to_string(), line, n)),
                    None => self.member_calls.push((p.sym.to_string(), line, n)),
                }
            }
        }
        c.visit_children_with(self);
    }

    fn visit_new_expr(&mut self, c: &NewExpr) {
        if let Some(b) = self.binding_of(&c.callee) {
            let line = self.line(c.span);
            if let Some(t) = &c.type_args {
                self.type_refs.push((b.clone(), line, t.params.len()));
            }
            self.refs.push((b.clone(), line, Some(c.args.as_ref().map_or(0, |a| a.len()))));
            for a in c.args.iter().flatten() {
                if let Expr::Object(o) = &*a.expr {
                    self.object(o, vec![b.clone()]);
                }
                a.visit_with(self);
            }
            return;
        }
        c.visit_children_with(self);
    }

    // `class X extends Box<A>`: a type use of `Box` (its type arguments counted), and the class whose `super(…)` calls
    // its constructor
    fn visit_class(&mut self, c: &Class) {
        let sup = c.super_class.as_deref().and_then(|e| self.binding_of(e));
        if let (Some(b), Some(e)) = (&sup, c.super_class.as_deref()) {
            let line = self.line(e.span());
            self.type_refs.push((b.clone(), line, c.super_type_params.as_ref().map_or(0, |p| p.params.len())));
        }
        // (a class of the file's own: its fields are its own, `this._def` included)
        if sup.is_none() {
            for m in &c.body {
                match m {
                    ClassMember::ClassProp(p) => {
                        if let PropName::Ident(i) = &p.key {
                            self.own_fields.insert(i.sym.to_string());
                        }
                    }
                    ClassMember::Constructor(k) => {
                        for p in &k.params {
                            if let ParamOrTsParamProp::TsParamProp(TsParamProp { param: TsParamPropParam::Ident(i), .. }) = p {
                                self.own_fields.insert(i.id.sym.to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let before = self.super_calls.len();
        let prev = std::mem::replace(&mut self.extending, sup.clone());
        let prev_own = std::mem::replace(&mut self.in_own_class, sup.is_none());
        c.visit_children_with(self);
        self.extending = prev;
        self.in_own_class = prev_own;
        if let (Some(b), Some(e)) = (sup, c.super_class.as_deref()) {
            if !self.super_calls[before..].iter().any(|(s, _, _)| *s == b) && !c.body.iter().any(|m| matches!(m, ClassMember::Constructor(_))) {
                let line = self.line(e.span());
                self.implicit_extends.push((b, line));
            }
        }
    }

    // `implements I<A>`, `interface J extends Box<A>`: type uses, their type arguments counted
    fn visit_ts_expr_with_type_args(&mut self, e: &TsExprWithTypeArgs) {
        if let Some(b) = self.binding_of(&e.expr) {
            let line = self.line(e.span);
            self.type_refs.push((b, line, e.type_args.as_ref().map_or(0, |p| p.params.len())));
        }
        e.visit_children_with(self);
    }

    fn visit_member_expr(&mut self, m: &MemberExpr) {
        let line = self.line(m.span);
        if let MemberProp::Ident(p) = &m.prop {
            if let Expr::Ident(o) = &*m.obj {
                match self.bindings.get(&*o.sym) {
                    Some(b) if b.export.is_none() => {
                        self.refs.push((format!("{}.{}", o.sym, p.sym), line, None));
                        return;
                    }
                    Some(_) => self.members.push((o.sym.to_string(), p.sym.to_string(), line)),
                    None => {}
                }
            }
            // `ns.Owner.member`
            if let Some(owner) = self.binding_of(&m.obj).filter(|b| b.contains('.')) {
                self.members.push((owner, p.sym.to_string(), line));
            }
            // (read through an internal member - `schema._def.items` - it's that member's type's, never a changed
            // export's: internal members aren't API)
            // (only a changed target's conventional member: a consumer's own `this._client.fetch` is read as ever)
            match self.through_internal(&m.obj) {
                Some(field) => self.deferred_reads.push((field, p.sym.to_string(), line)),
                None => self.reads.push((p.sym.to_string(), line)),
            }
        }
        m.visit_children_with(self);
    }

    fn visit_object_pat(&mut self, o: &ObjectPat) {
        for p in &o.props {
            let (name, span) = match p {
                ObjectPatProp::Assign(a) => (a.key.sym.to_string(), a.key.span),
                ObjectPatProp::KeyValue(kv) => (prop_name(&kv.key), kv.key.span()),
                ObjectPatProp::Rest(_) => continue,
            };
            let line = self.line(span);
            self.reads.push((name, line));
        }
        o.visit_children_with(self);
    }

    fn visit_str(&mut self, s: &Str) {
        let line = self.line(s.span);
        self.literals.push((s.value.to_string_lossy().to_string(), line));
    }

    fn visit_ident(&mut self, i: &Ident) {
        if self.bindings.contains_key(&*i.sym) && !self.decl_spans.contains(&(i.span.lo.0, i.span.hi.0)) {
            let line = self.line(i.span);
            self.refs.push((i.sym.to_string(), line, None));
        }
    }

    // a type position (`e: PaymentError`) names it too
    fn visit_ts_type_ref(&mut self, t: &TsTypeRef) {
        let args = t.type_params.as_ref().map_or(0, |p| p.params.len());
        match &t.type_name {
            TsEntityName::Ident(i) => {
                if self.bindings.contains_key(&*i.sym) {
                    let line = self.line(i.span);
                    self.type_refs.push((i.sym.to_string(), line, args));
                }
                self.visit_ident(i)
            }
            TsEntityName::TsQualifiedName(q) => {
                if let TsEntityName::Ident(o) = &q.left {
                    if self.bindings.get(&*o.sym).is_some_and(|b| b.export.is_none()) {
                        let line = self.line(t.span());
                        self.refs.push((format!("{}.{}", o.sym, q.right.sym), line, None));
                        self.type_refs.push((format!("{}.{}", o.sym, q.right.sym), line, args));
                    }
                }
            }
        }
        t.type_params.visit_with(self);
    }

    // `<Button size="s" />`
    fn visit_jsx_opening_element(&mut self, e: &JSXOpeningElement) {
        let tag = match &e.name {
            JSXElementName::Ident(i) if self.bindings.contains_key(&*i.sym) => Some(i.sym.to_string()),
            JSXElementName::JSXMemberExpr(m) => match &m.obj {
                JSXObject::Ident(o) if self.bindings.get(&*o.sym).is_some_and(|b| b.export.is_none()) => Some(format!("{}.{}", o.sym, m.prop.sym)),
                _ => None,
            },
            _ => None,
        };
        if let Some(tag) = tag {
            let mut attrs = Vec::new();
            let mut spread = false;
            for a in &e.attrs {
                match a {
                    JSXAttrOrSpread::SpreadElement(_) => spread = true,
                    JSXAttrOrSpread::JSXAttr(a) => {
                        let JSXAttrName::Ident(n) = &a.name else { continue };
                        let value = match &a.value {
                            Some(JSXAttrValue::Str(s)) => Some(s.value.to_string_lossy().to_string()),
                            Some(JSXAttrValue::JSXExprContainer(c)) => match &c.expr {
                                JSXExpr::Expr(e) => str_lit(e),
                                _ => None,
                            },
                            _ => None,
                        };
                        attrs.push((n.sym.to_string(), self.line(a.span), value));
                    }
                }
            }
            if let JSXElementName::JSXMemberExpr(_) = &e.name {
                let line = self.line(e.span);
                self.refs.push((tag.clone(), line, None));
            }
            let line = self.line(e.span);
            self.jsx.push(JsxUse { tag, line, attrs, spread });
        }
        e.visit_children_with(self);
    }

    fn visit_jsx_element_name(&mut self, n: &JSXElementName) {
        if let JSXElementName::Ident(i) = n {
            self.visit_ident(i);
        }
    }
}

/// One file: how many imports of a changed package it has, and its uses of what changed (each marked when it's a
/// changed value's: compiling doesn't settle that one). None when it doesn't parse.
#[cfg(test)]
fn scan(path: &Path, src: &str, targets: &HashMap<String, Vec<ApiChange>>) -> Option<(usize, Vec<(Use, bool)>)> {
    scan_file(path, src, targets).map(|(n, u, _)| (n, u))
}

/// `scan`, and where the file touches what changed at all (`touches`): a changed export (or its owner) imported, a
/// changed member called - the uses listed as safe when nothing there breaks
fn scan_file(path: &Path, src: &str, targets: &HashMap<String, Vec<ApiChange>>) -> Option<(usize, Vec<(Use, bool)>, Vec<Use>)> {
    let name = path.to_string_lossy().to_string();
    let syntax = if name.ends_with(".ts") || name.ends_with(".mts") || name.ends_with(".cts") {
        Syntax::Typescript(TsSyntax { decorators: true, dts: name.ends_with(".d.ts"), ..Default::default() })
    } else if name.ends_with(".tsx") {
        Syntax::Typescript(TsSyntax { tsx: true, decorators: true, ..Default::default() })
    } else {
        Syntax::Es(EsSyntax { jsx: true, decorators: true, ..Default::default() })
    };
    let cm: Lrc<SourceMap> = Default::default();
    let fm = cm.new_source_file(Lrc::new(FileName::Custom(name)), src.to_string());
    let module = Parser::new(syntax, StringInput::from(&*fm), None).parse_module().ok()?;
    let mut s = Scan {
        targets,
        cm,
        bindings: HashMap::new(),
        refs: Vec::new(),
        imported: Vec::new(),
        imports: 0,
        decl_spans: BTreeSet::new(),
        jsx: Vec::new(),
        objects: Vec::new(),
        members: Vec::new(),
        reads: Vec::new(),
        member_calls: Vec::new(),
        type_refs: Vec::new(),
        super_calls: Vec::new(),
        implicit_extends: Vec::new(),
        extending: None,
        internal_members: targets.values().flatten().filter(|c| conventional_member(c)).filter_map(|c| c.name.split_once('.').map(|(_, m)| m.to_string())).collect(),
        own_fields: Default::default(),
        in_own_class: false,
        deferred_reads: Vec::new(),
        deferred_calls: Vec::new(),
        literals: Vec::new(),
    };
    module.visit_with(&mut s);
    // (through a field the file's own classes declare under an internal member's name: read as ever)
    for (f, m, l) in std::mem::take(&mut s.deferred_reads) {
        if s.own_fields.contains(&f) {
            s.reads.push((m, l));
        }
    }
    for (f, m, l, n) in std::mem::take(&mut s.deferred_calls) {
        if s.own_fields.contains(&f) {
            s.member_calls.push((m, l, n));
        }
    }
    Some((s.imports, judge(&s), touches(&s)))
}

/// Where a file touches what changed: each changed export (or a changed member's owner) it imports, and each call of
/// a changed member's name - as `safe` uses, kept where no finding is (`check_tree`)
fn touches(s: &Scan) -> Vec<Use> {
    let mut out: Vec<Use> = Vec::new();
    let mut push = |spec: &str, export: &str, line: usize, note: String| {
        if !out.iter().any(|u| u.line == line && u.export == export) {
            out.push(Use { file: String::new(), line, package: spec.to_string(), export: export.to_string(), verdict: SAFE.into(), note, confidence: SYNTAX_ONLY.into() });
        }
    };
    for (spec, changes) in s.targets {
        for c in changes {
            let (owner, member) = match c.name.split_once('.') {
                Some((o, m)) => (o, Some(m)),
                None => (c.name.as_str(), None),
            };
            for (_, _, l, _) in s.imported.iter().filter(|(sp, e, _, reexport)| sp == spec && e == owner && !reexport) {
                push(spec, &c.name, *l, format!("imports `{owner}`"));
            }
            let Some(m) = member else { continue };
            for (_, l, n) in s.member_calls.iter().filter(|(mm, _, _)| mm == m) {
                let args = if *n == usize::MAX { String::new() } else { format!(", {n} argument{}", if *n == 1 { "" } else { "s" }) };
                push(spec, &c.name, *l, format!("calls `.{m}(…)`{args}"));
            }
        }
    }
    out.sort_by(|a, b| a.line.cmp(&b.line).then(a.export.cmp(&b.export)));
    out
}

/// "passes 2 arguments: <reason>" (a spread's count isn't known: the reason alone)
fn passes(n: usize, reason: &str) -> String {
    match n {
        usize::MAX => reason.to_string(),
        _ => format!("passes {n} argument{}: {reason}", if n == 1 { "" } else { "s" }),
    }
}

/// Whether a const's change has several call signatures on either side (`api::const_call_signatures`: overloads)
fn overloaded(c: &ApiChange) -> bool {
    [&c.before, &c.after].iter().any(|s| s.as_deref().and_then(crate::api::const_call_signatures).is_some_and(|sigs| sigs.len() > 1))
}

/// Whether a callable's change says which calls it breaks (`calls_broken` is Some)
fn has_call_rule(c: &ApiChange) -> bool {
    calls_broken(c, &[]).is_some()
}

/// Whether a callable's change breaks every call, whatever it passes: TypeScript found it breaking somewhere other
/// than a parameter it names (its return - it checks the parameters first -, a type parameter, the whole type)
fn every_call(c: &ApiChange) -> bool {
    let reason = c.reason.as_deref().unwrap_or("");
    c.change == "changed" && !overloaded(c) && c.verdict == BREAKING && reason.contains("(TypeScript)") && crate::api::callable_sig(c.before.as_deref().unwrap_or("")) && crate::api::args_reaching_named(c.before.as_deref().unwrap_or(""), c.after.as_deref().unwrap_or(""), reason).is_none()
}

/// The calls (line, arguments passed) a callable's change breaks, by the arguments each passes: those passing too few
/// for a parameter now required or added (`api::required_params`), those passing a position whose parameter was
/// removed, shifted or retyped (`api::args_breaking_from`), and those passing a parameter TypeScript's breaking reason
/// names (`api::args_reaching_named`: a callback of the same arity syntax leaves alone) - every rule that applies at
/// once; every call when TypeScript found the break elsewhere (`every_call`: its return). None when the change isn't
/// one of those (the caller decides).
fn calls_broken(c: &ApiChange, calls: &[(usize, usize)]) -> Option<Vec<(usize, usize)>> {
    // (a const typed by several call signatures - a dual API: which calls break turns on the overload each matches,
    // not on argument counts read off one signature)
    if c.change != "changed" || overloaded(c) {
        return None;
    }
    if every_call(c) {
        return Some(calls.to_vec());
    }
    let (b, a) = (c.before.as_deref().unwrap_or(""), c.after.as_deref().unwrap_or(""));
    let required = match (crate::api::required_params(b), crate::api::required_params(a)) {
        (Some(rb), Some(r)) if r > rb => Some(r),
        _ => None,
    };
    let mut from = crate::api::args_breaking_from(b, a);
    if c.verdict == BREAKING && c.reason.as_deref().is_some_and(|r| r.contains("(TypeScript)")) {
        if let Some(k) = crate::api::args_reaching_named(b, a, c.reason.as_deref().unwrap_or("")) {
            from = Some(from.map_or(k, |f| f.min(k)));
        }
    }
    if required.is_none() && from.is_none() {
        return None;
    }
    // (a spread's count isn't known: it may pass any position)
    Some(calls.iter().copied().filter(|(_, n)| *n == usize::MAX || required.is_some_and(|r| *n < r) || from.is_some_and(|k| *n >= k)).collect())
}

/// The string literals a signature names (`'top' | 'left'`, `"basil"`)
fn literals_in(sig: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut chars = sig.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '\'' || c == '"' {
            if let Some(end) = sig[i + 1..].find(c) {
                out.insert(sig[i + 1..i + 1 + end].to_string());
                while chars.peek().is_some_and(|(j, _)| *j <= i + 1 + end) {
                    chars.next();
                }
            }
        }
    }
    out
}

/// What a change narrowed away, as string literals: those its old signature (or TypeScript's old type, in its
/// reason) has and its new one doesn't, and those TypeScript says are no longer accepted
fn removed_literals(c: &ApiChange) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = match (&c.before, &c.after) {
        (Some(b), Some(a)) => literals_in(b).difference(&literals_in(a)).cloned().collect(),
        _ => BTreeSet::new(),
    };
    if let Some(r) = &c.reason {
        // `…: "a" | "b" → "b"` (TypeScript's types, old → new)
        if let Some((old, new)) = r.rsplit_once(" → ") {
            let old = old.rsplit_once(": ").map(|(_, o)| o).unwrap_or(old);
            out.extend(literals_in(old).difference(&literals_in(new)).cloned());
        }
        // `` `variant`: "headingH2Light" no longer accepted ``
        for (i, _) in r.match_indices(" no longer accepted") {
            let head = &r[..i];
            let lit = head.rsplit_once("`: ").map(|(_, l)| l).unwrap_or(head);
            if lit.starts_with('"') || lit.starts_with('\'') {
                out.extend(literals_in(lit));
            }
        }
    }
    out
}

/// The member a reason says no longer accepts a value (`` `variant`: "x" no longer accepted ``)
fn member_in_reason(r: &str) -> Option<String> {
    let i = r.find(" no longer accepted")?;
    let head = &r[..i];
    let (before, _) = head.rsplit_once("`: ")?;
    let name = before.rsplit_once('`').map(|(_, n)| n)?;
    (!name.is_empty() && !name.contains(' ') && name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$')).then(|| name.to_string())
}

/// Each use of a changed export, judged by its change (true: a changed value's use)
fn judge(s: &Scan) -> Vec<(Use, bool)> {
    let mut out: Vec<(Use, bool)> = Vec::new();
    let mut push = |u: Use, value: bool| {
        if !out.iter().any(|(o, _)| o.line == u.line && o.export == u.export && o.verdict == u.verdict) {
            out.push((u, value));
        }
    };
    let use_of = |spec: &str, export: &str, line: usize, verdict: &str, note: String| Use { file: String::new(), line, package: spec.to_string(), export: export.to_string(), verdict: verdict.to_string(), note, confidence: SYNTAX_ONLY.to_string() };
    // the bindings standing for an export of `spec`: local names (and `ns.Export` through a namespace)
    let names_of = |spec: &str, export: &str| -> Vec<String> {
        let mut v: Vec<String> = s.bindings.iter().filter(|(_, b)| b.spec == spec && b.export.as_deref() == Some(export)).map(|(n, _)| n.clone()).collect();
        v.extend(s.bindings.iter().filter(|(_, b)| b.spec == spec && b.export.is_none()).map(|(n, _)| format!("{n}.{export}")));
        v
    };
    // the references to each changed export: (line, Some(args) for a call)
    let refs_to = |spec: &str, export: &str| -> Vec<(usize, Option<usize>)> {
        let names = names_of(spec, export);
        s.refs.iter().filter(|(n, _, _)| names.contains(n)).map(|(_, l, a)| (*l, *a)).collect()
    };
    // (the lines an internal member's read is reviewed on, by member)
    let mut internal_seen: std::collections::HashSet<(usize, String)> = std::collections::HashSet::new();
    for (spec, changes) in s.targets {
        // the exports a change reaches consumers through: `Tooltip` for `TooltipProps` (it changed through it, or its
        // signature names it)
        // (once an owner: a type's every member change asks for it, and each call reads every change)
        let related_cache: std::cell::RefCell<HashMap<String, Vec<String>>> = Default::default();
        let related = |owner: &str| -> Vec<String> {
            if let Some(v) = related_cache.borrow().get(owner) {
                return v.clone();
            }
            let mut v = vec![owner.to_string()];
            // (a component's props: `ButtonProps` reaches consumers through `<Button>`)
            if let Some(component) = owner.strip_suffix("Props").filter(|c| !c.is_empty()) {
                v.push(component.to_string());
            }
            for c in changes.iter().filter(|c| !c.name.contains('.')) {
                let through = c.reason.as_deref().is_some_and(|r| r.contains(&format!("through `{owner}`")));
                let names = c.after.as_deref().or(c.before.as_deref()).is_some_and(|sig| sig.split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '$')).any(|w| w == owner));
                if (through || names) && !v.contains(&c.name) {
                    v.push(c.name.clone());
                }
            }
            related_cache.borrow_mut().insert(owner.to_string(), v.clone());
            v
        };
        // the owners whose members changed: an export changed through one of them is felt where those members are
        let member_owners: BTreeSet<&str> = changes.iter().filter_map(|c| c.name.split_once('.').map(|(o, _)| o)).collect();
        for c in changes {
            // a member's change: felt where its owner is used
            let (owner, member) = match c.name.split_once('.') {
                Some((o, m)) => (o, Some(m)),
                None => (c.name.as_str(), None),
            };
            // (an object's key TypeScript says was removed - `` `KEY` removed: code reading it no longer compiles `` - is
            // that member's change)
            let implied = c.reason.as_deref().filter(|r| r.contains("removed: code reading it")).and_then(|r| r.split_once("` removed").map(|(h, _)| h)).and_then(|h| h.rsplit_once('`').map(|(_, m)| m.to_string()));
            let member = member.or(implied.as_deref());
            let imported_here: Vec<(usize, bool)> = s.imported.iter().filter(|(sp, e, _, _)| sp == spec && e == owner).map(|(_, _, l, r)| (*l, *r)).collect();
            let rel_exports = related(owner);
            let refs: Vec<(usize, Option<usize>)> = rel_exports.iter().take(1).flat_map(|e| refs_to(spec, e)).collect();
            let rel_names: Vec<String> = rel_exports.iter().flat_map(|e| names_of(spec, e)).collect();
            let rel_used = rel_names.iter().any(|n| s.refs.iter().any(|(r, _, _)| r == n));
            if imported_here.is_empty() && refs.is_empty() && !rel_used {
                continue;
            }
            let reason = c.reason.clone().unwrap_or_else(|| format!("{} {}", c.kind, c.change));
            // a member internal by convention whose type changed (zod's `_def`): review where it's read - once a line,
            // whichever owner's (every schema class inherits it)
            if conventional_member(c) {
                let Some(member) = member else { continue };
                for (m, l) in s.reads.iter().filter(|(m, _)| m == member) {
                    if internal_seen.insert((*l, member.to_string())) {
                        let what = match (c.before.as_deref(), c.after.as_deref()) {
                            (Some(b), Some(a)) => format!("type changed (`{}`: `{}` → `{}`)", c.name, crate::api::one_line(b), crate::api::one_line(a)),
                            _ => format!("removed (`{}`)", c.name),
                        };
                        push(use_of(spec, &c.name, *l, "review", format!("reads `{m}`, internal API whose {what}: check what's read through it")), false);
                    }
                }
                continue;
            }
            // a re-export passes it on: what imports it from here is where it's felt
            for (l, _) in imported_here.iter().filter(|(_, r)| *r) {
                push(use_of(spec, &c.name, *l, REEXPORTS, format!("re-exports `{owner}`: {reason}")), false);
            }
            let imported_lines: Vec<usize> = imported_here.iter().filter(|(_, r)| !*r).map(|(l, _)| *l).collect();
            if imported_lines.is_empty() && refs.is_empty() && !rel_used {
                continue;
            }
            if c.verdict == REVIEW {
                // where it's used (its import only when nothing uses it past that)
                let lines: Vec<usize> = if refs.is_empty() { imported_lines.clone() } else { refs.iter().map(|(l, _)| *l).collect() };
                for l in lines {
                    push(use_of(spec, &c.name, l, "review", reason.clone()), false);
                }
                continue;
            }
            // breaking
            if c.change == "removed" && member.is_none() {
                for l in imported_lines.iter().copied().chain(refs.iter().map(|(l, _)| *l)) {
                    push(use_of(spec, &c.name, l, "breaks", format!("`{}` was removed", c.name)), false);
                }
                continue;
            }
            let removed = removed_literals(c);
            if let Some(member) = member {
                // a member's change: where it's set (an attribute, a key), read (`.member`, destructured) or - when it's
                // now required - left out
                // (a method's or constructor's: what it takes, judged call by call below - not a key left out)
                let callable_member = c.kind == "constructor" || (c.kind == "method" && has_call_rule(c));
                let now_required = !callable_member && (c.reason.as_deref().is_some_and(|r| r.contains("now required")) || (c.before.as_deref().is_some_and(|b| b.contains("?:")) && c.after.as_deref().is_some_and(|a| !a.contains("?:") && !a.is_empty())));
                let value_changed = c.reason.as_deref().is_some_and(|r| r.contains("value changed"));
                let read_breaks = c.change == "removed" || c.reason.as_deref().is_some_and(|r| r.contains("code reading it no longer compiles"));
                // the owner's own member (`Owner.KEY`)
                for (b, m, l) in &s.members {
                    if m == member && rel_names.iter().take(names_of(spec, owner).len()).any(|n| n == b) {
                        if value_changed {
                            push(use_of(spec, &c.name, *l, "review", format!("compiles, but `{}` now stands for another value: {reason}", c.name)), true);
                        } else if has_call_rule(c) {
                            // a callable reached through its owner (`z.lazy(…)`, `Owner.create(…)`): the calls its
                            // change breaks, by the arguments each passes; read without a call (`xs.map(z.lazy)`),
                            // what it's passed to may pass them - reviewed, or broken when every call is
                            let calls: Vec<(usize, usize)> = s.member_calls.iter().filter(|(mm, ll, _)| mm == member && ll == l).map(|(_, ll, n)| (*ll, *n)).collect();
                            if calls.is_empty() {
                                if every_call(c) {
                                    push(use_of(spec, &c.name, *l, "breaks", reason.clone()), false);
                                } else {
                                    push(use_of(spec, &c.name, *l, "review", format!("referenced, not called: {reason}")), false);
                                }
                            }
                            for (ll, n) in calls_broken(c, &calls).unwrap_or_default() {
                                push(use_of(spec, &c.name, ll, "breaks", if every_call(c) { reason.clone() } else { passes(n, &reason) }), false);
                            }
                        } else {
                            push(use_of(spec, &c.name, *l, "breaks", reason.clone()), false);
                        }
                    }
                }
                if value_changed {
                    continue;
                }
                // the calls a constructor's change reaches: `new Owner(…)` and `super(…)` in a class extending it (every
                // object has a `.constructor`: reading it isn't a use), by the arguments each passes; a class extending
                // it without a constructor of its own passes on whatever `new` gets - reviewed when the change has an
                // argument rule, else broken
                if c.kind == "constructor" {
                    let owners = names_of(spec, owner);
                    let mut calls: Vec<(usize, usize)> = refs.iter().filter_map(|(l, a)| a.map(|n| (*l, n))).collect();
                    calls.extend(s.super_calls.iter().filter(|(b, _, _)| owners.contains(b)).map(|(_, l, n)| (*l, *n)));
                    let rule = calls_broken(c, &calls);
                    for (l, n) in rule.clone().unwrap_or(calls) {
                        push(use_of(spec, &c.name, l, "breaks", passes(n, &reason)), false);
                    }
                    for (_, l) in s.implicit_extends.iter().filter(|(b, _)| owners.contains(b)) {
                        if rule.is_some() && !every_call(c) {
                            push(use_of(spec, &c.name, *l, "review", format!("extends `{owner}` without a constructor of its own: {reason}")), false);
                        } else {
                            push(use_of(spec, &c.name, *l, "breaks", format!("extends `{owner}`: {reason}")), false);
                        }
                    }
                    continue;
                }
                // a method's changed parameters with an argument rule: the calls of `.member(…)` it breaks, each by the
                // arguments it passes - then, as for any member, where it's set as a key or attribute (a method
                // without one: as before, below)
                if callable_member {
                    let calls: Vec<(usize, usize)> = s.member_calls.iter().filter(|(m, _, _)| m == member).map(|(_, l, n)| (*l, *n)).collect();
                    for (l, n) in calls_broken(c, &calls).unwrap_or_default() {
                        push(use_of(spec, &c.name, l, "breaks", passes(n, &reason)), false);
                    }
                }
                let tagged = |tag: &str| rel_names.iter().any(|n| n == tag);
                // the value set where it's narrowed: only one the new type left out (a literal it no longer has, or one
                // that can't be told)
                let set_breaks = |value: &Option<String>| removed.is_empty() || c.change == "removed" || value.as_ref().is_none_or(|v| removed.contains(v));
                for j in s.jsx.iter().filter(|j| tagged(&j.tag)) {
                    if now_required {
                        if !j.spread && !j.attrs.iter().any(|(n, _, _)| n == member) {
                            push(use_of(spec, &c.name, j.line, "breaks", format!("leaves out `{member}`: {reason}")), false);
                        }
                        continue;
                    }
                    for (n, l, v) in &j.attrs {
                        if n == member && set_breaks(v) {
                            push(use_of(spec, &c.name, *l, "breaks", reason.clone()), false);
                        }
                    }
                }
                for o in s.objects.iter().filter(|o| o.ctx.iter().any(|t| tagged(t))) {
                    if now_required {
                        if !o.spread && !o.keys.iter().any(|(n, _, _)| n == member) {
                            push(use_of(spec, &c.name, o.line, "breaks", format!("leaves out `{member}`: {reason}")), false);
                        }
                        continue;
                    }
                    for (n, l, v) in &o.keys {
                        if n == member && set_breaks(v) {
                            push(use_of(spec, &c.name, *l, "breaks", reason.clone()), false);
                        }
                    }
                }
                if read_breaks {
                    for (m, l) in &s.reads {
                        if m == member {
                            push(use_of(spec, &c.name, *l, "breaks", reason.clone()), false);
                        }
                    }
                }
                continue;
            }
            // changed through an owner whose members changed: felt where those members are (their own changes say where)
            if c.reason.as_deref().is_some_and(|r| member_owners.iter().any(|o| r.contains(&format!("through `{o}`")))) {
                continue;
            }
            // a callable now requiring more arguments: only the calls passing too few break
            let required_before = c.before.as_deref().and_then(crate::api::required_params);
            let required = c.after.as_deref().and_then(crate::api::required_params);
            let more_required = match (required_before, required) {
                (Some(b), Some(a)) => a > b,
                (None, Some(_)) => reason.contains("required"),
                _ => false,
            };
            let calls: Vec<(usize, usize)> = refs.iter().filter_map(|(l, a)| a.map(|n| (*l, n))).collect();
            // a parameter removed (or one inserted before it, or one TypeScript names): only the calls passing that
            // position break - an optional one's, the calls passing at least that many arguments; a reference that
            // isn't a call (`const f = z.any`, `xs.map(z.any)`) is reviewed - what it's passed to may pass them. (Not
            // when TypeScript found the break elsewhere - its return: every call and use, below.)
            let by_args = (c.before.as_deref().zip(c.after.as_deref()).and_then(|(b, a)| crate::api::args_breaking_from(b, a)).is_some() || (c.verdict == BREAKING && reason.contains("(TypeScript)") && has_call_rule(c))) && !every_call(c);
            if by_args {
                for (l, n) in calls_broken(c, &calls).unwrap_or_default() {
                    push(use_of(spec, &c.name, l, "breaks", passes(n, &reason)), false);
                }
                let called: std::collections::HashSet<usize> = calls.iter().map(|(l, _)| *l).collect();
                let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
                for (l, _) in refs.iter().filter(|(l, a)| a.is_none() && !called.contains(l)) {
                    if seen.insert(*l) {
                        push(use_of(spec, &c.name, *l, "review", format!("referenced, not called: {reason}")), false);
                    }
                }
                continue;
            }
            // a type's type parameters removed (zod 4's `ZodObject<T, UnknownKeys, Catchall, Output, Input>` →
            // `ZodObject<Shape, Config>`): only the uses passing more type arguments than it now takes break
            let only_removed = !reason.is_empty() && reason.split("; ").all(|r| r.starts_with("type parameter `") && r.ends_with("` removed"));
            if c.change == "changed" && only_removed && matches!(c.kind.as_str(), "class" | "interface" | "type") {
                if let Some(now) = c.after.as_deref().and_then(crate::api::type_param_count) {
                    let names = names_of(spec, owner);
                    for (_, l, n) in s.type_refs.iter().filter(|(t, _, n)| names.contains(t) && *n > now) {
                        push(use_of(spec, &c.name, *l, "breaks", format!("passes {n} type argument{}: {reason}", if *n == 1 { "" } else { "s" })), false);
                    }
                    continue;
                }
            }
            if let (Some(req), true) = (required, more_required) {
                if !calls.is_empty() {
                    for (l, n) in calls.into_iter().filter(|(_, n)| *n < req) {
                        push(use_of(spec, &c.name, l, "breaks", format!("passes {n} argument{}: {reason}", if n == 1 { "" } else { "s" })), false);
                    }
                    continue;
                }
            }
            // a value narrowed away (`'basil'` from `Topping`): where it's written
            if !removed.is_empty() {
                let mut hit = false;
                for (v, l) in &s.literals {
                    if removed.contains(v) {
                        push(use_of(spec, &c.name, *l, "breaks", format!("`{v}`: {reason}")), false);
                        hit = true;
                    }
                }
                // (a member TypeScript names: the attributes and keys setting it, whatever their value)
                if let Some(m) = c.reason.as_deref().and_then(member_in_reason) {
                    let tagged = |tag: &str| rel_names.iter().any(|n| n == tag);
                    for j in s.jsx.iter().filter(|j| tagged(&j.tag)) {
                        for (n, l, v) in &j.attrs {
                            if *n == m && v.as_ref().is_none_or(|v| removed.contains(v)) {
                                push(use_of(spec, &c.name, *l, "breaks", reason.clone()), false);
                                hit = true;
                            }
                        }
                    }
                }
                if hit || c.kind == "type" || c.kind == "interface" {
                    continue;
                }
            }
            // a callable's calls (a narrowed parameter, a changed return): each call is where it's felt; else each use
            let lines: Vec<usize> = if !calls.is_empty() {
                calls.iter().map(|(l, _)| *l).collect()
            } else if refs.is_empty() {
                imported_lines
            } else {
                refs.iter().map(|(l, _)| *l).collect()
            };
            for l in lines {
                push(use_of(spec, &c.name, l, "breaks", reason.clone()), false);
            }
        }
    }
    out.sort_by(|a, b| a.0.line.cmp(&b.0.line).then(a.0.export.cmp(&b.0.export)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(name: &str, change: &str, verdict: &str, after: Option<&str>, reason: &str) -> ApiChange {
        ApiChange { name: name.into(), kind: "function".into(), change: change.into(), before: None, after: after.map(String::from), verdict: verdict.into(), reason: Some(reason.into()), probe: false }
    }

    fn uses(src: &str, file: &str) -> Vec<(usize, String, String)> {
        let mut targets: HashMap<String, Vec<ApiChange>> = HashMap::new();
        targets.insert(
            "@acme/checkout-flow".into(),
            vec![
                change("PaymentError", "removed", BREAKING, None, "export removed"),
                change("retryPayment", "changed", BREAKING, Some("function retryPayment(orderId: string, attempts: number): Promise<boolean>"), "parameter `attempts` is now required"),
            ],
        );
        let (_, u) = scan(Path::new(file), src, &targets).expect("parses");
        u.into_iter().map(|(u, _)| (u.line, u.export, u.verdict)).collect()
    }

    #[test]
    fn a_removed_export_breaks_where_it_is_imported_and_used() {
        let u = uses("import { PaymentError } from '@acme/checkout-flow';\nexport const show = (e: PaymentError) => e;\n", "a.ts");
        assert_eq!(u, [(1, "PaymentError".into(), "breaks".into()), (2, "PaymentError".into(), "breaks".into())]);
    }

    #[test]
    fn only_calls_passing_too_few_arguments_break() {
        let u = uses("import { retryPayment as retry } from '@acme/checkout-flow';\nretry('a');\nretry('a', 3);\n", "a.ts");
        assert_eq!(u, [(2, "retryPayment".into(), "breaks".into())]);
    }

    #[test]
    fn namespaces_requires_and_jsx_are_followed() {
        let u = uses("import * as cf from '@acme/checkout-flow';\ncf.retryPayment('x');\ntype E = cf.PaymentError;\n", "a.ts");
        assert_eq!(u, [(2, "retryPayment".into(), "breaks".into()), (3, "PaymentError".into(), "breaks".into())]);
        let u = uses("const { retryPayment } = require('@acme/checkout-flow');\nretryPayment('x');\n", "a.js");
        assert_eq!(u, [(2, "retryPayment".into(), "breaks".into())]);
        let u = uses("import { PaymentError } from '@acme/checkout-flow';\nexport const A = () => <PaymentError />;\n", "a.tsx");
        assert_eq!(u.len(), 2, "{u:?}");
    }

    /// a subpath import of a changed package with no API change: the file imports it (counted), and uses nothing
    /// that changed
    #[test]
    fn a_subpath_import_of_a_changed_package_counts_as_an_import() {
        let targets: HashMap<String, Vec<ApiChange>> = HashMap::from([("@acme/pkg".to_string(), Vec::new())]);
        let (imports, uses) = scan(Path::new("a.ts"), "import { x } from '@acme/pkg/sub';\nexport const y = x;\n", &targets).expect("parses");
        assert_eq!((imports, uses.len()), (1, 0));
        // (another package sharing the prefix isn't it)
        let (imports, _) = scan(Path::new("a.ts"), "import { x } from '@acme/pkg-other';\n", &targets).expect("parses");
        assert_eq!(imports, 0);
    }

    #[test]
    fn uses_link_to_their_line_at_the_commit_read() {
        assert_eq!(web_url("https://github.com/acme/drone.git").as_deref(), Some("https://github.com/acme/drone"));
        assert_eq!(web_url("git@github.com:acme/drone.git").as_deref(), Some("https://github.com/acme/drone"));
        assert_eq!(web_url("https://x-access-token:secret@github.com/acme/drone").as_deref(), Some("https://github.com/acme/drone"));
        assert_eq!(web_url("ssh://git@gitlab.com/acme/sub/drone.git").as_deref(), Some("https://gitlab.com/acme/sub/drone"));
        assert_eq!(web_url("https://example.com/acme/drone.git"), None);
        assert_eq!(web_url("/tmp/drone"), None);
        let r = ConsumerReport { web: Some("https://github.com/acme/drone".into()), commit: Some("abc123".into()), ..Default::default() };
        assert_eq!(r.line_url("src/my file.ts", 12).as_deref(), Some("https://github.com/acme/drone/blob/abc123/src/my%20file.ts#L12"));
        let r = ConsumerReport { web: Some("https://gitlab.com/acme/drone".into()), commit: Some("abc123".into()), ..Default::default() };
        assert_eq!(r.line_url("a.ts", 3).as_deref(), Some("https://gitlab.com/acme/drone/-/blob/abc123/a.ts#L3"));
        assert_eq!(ConsumerReport::default().line_url("a.ts", 3), None);
    }

    #[test]
    fn a_file_using_only_what_did_not_change_is_safe() {
        let mut targets: HashMap<String, Vec<ApiChange>> = HashMap::new();
        targets.insert("@acme/checkout-flow".into(), vec![change("PaymentError", "removed", BREAKING, None, "export removed")]);
        let (imports, u) = scan(Path::new("a.ts"), "import { other } from '@acme/checkout-flow';\nother();\n", &targets).unwrap();
        assert_eq!((imports, u.len()), (1, 0));
    }

    fn judged(changes: Vec<ApiChange>, src: &str, file: &str) -> Vec<(usize, String, String)> {
        let mut targets: HashMap<String, Vec<ApiChange>> = HashMap::new();
        targets.insert("@acme/kitchen".into(), changes);
        let (_, u) = scan(Path::new(file), src, &targets).expect("parses");
        u.into_iter().map(|(u, _)| (u.line, u.export, u.verdict)).collect()
    }

    fn changed(name: &str, kind: &str, change_: &str, before: Option<&str>, after: Option<&str>, reason: &str) -> ApiChange {
        ApiChange { name: name.into(), kind: kind.into(), change: change_.into(), before: before.map(String::from), after: after.map(String::from), verdict: BREAKING.into(), reason: Some(reason.into()), probe: false }
    }

    #[test]
    fn a_narrowed_parameter_breaks_each_call_not_only_short_ones() {
        let c = changed("knead", "function", "changed", Some("knead(flour: Grams): Dough"), Some("knead(flour: 500 | 1000): Dough"), "parameter `flour`: number no longer accepted (now 500 | 1000) (TypeScript)");
        let u = judged(vec![c], "import { knead } from '@acme/kitchen';\n\nexport const d = knead(250);\n", "a.ts");
        assert_eq!(u, [(3, "knead".into(), "breaks".into())]);
    }

    #[test]
    fn a_narrowed_member_breaks_only_where_it_is_set_to_what_was_removed() {
        let props = changed("TooltipProps.placement", "property", "changed", Some("placement?: 'top' | 'right' | 'left'"), Some("placement?: 'top' | 'right'"), "narrower (TypeScript): code reading it is fine, code creating it no longer fits");
        let comp = changed("Tooltip", "function", "changed", Some("function Tooltip(p: TooltipProps)"), Some("function Tooltip(p: TooltipProps)"), "through `TooltipProps`: parameter 1: TooltipProps no longer accepted (TypeScript)");
        let src = "import { Tooltip, type TooltipProps } from '@acme/kitchen';\nconst a = <Tooltip placement=\"top\">x</Tooltip>;\nconst b = <Tooltip\n  placement=\"left\">x</Tooltip>;\nconst c = <Tooltip>x</Tooltip>;\nexport const p: TooltipProps = { placement: 'left' };\nexport const side = (t: TooltipProps) => t.placement;\n";
        let u = judged(vec![props, comp], src, "a.tsx");
        assert_eq!(u, [(4, "TooltipProps.placement".into(), "breaks".into()), (6, "TooltipProps.placement".into(), "breaks".into())], "{u:?}");
    }

    #[test]
    fn a_member_made_required_breaks_where_it_is_left_out() {
        let props = changed("TooltipProps.content", "property", "changed", Some("content?: ReactNode"), Some("content: ReactNode"), "now required (TypeScript): code creating it without it no longer compiles");
        let comp = changed("Tooltip", "function", "changed", None, None, "through `TooltipProps`: parameter 1: TooltipProps no longer accepted (TypeScript)");
        let src = "import { Tooltip } from '@acme/kitchen';\nconst a = <Tooltip content=\"hi\">x</Tooltip>;\nconst b = <Tooltip>x</Tooltip>;\nconst c = <Tooltip {...rest}>x</Tooltip>;\n";
        assert_eq!(judged(vec![props, comp], src, "a.tsx"), [(3, "TooltipProps.content".into(), "breaks".into())]);
    }

    #[test]
    fn a_removed_member_breaks_where_it_is_read_not_where_its_type_is_named() {
        let c = changed("HotPizza.celsius", "property", "removed", Some("celsius: number"), None, "property removed");
        let src = "import type { HotPizza } from '@acme/kitchen';\n\nexport function route(pizza: HotPizza) {\n  const id = pizza.id;\n  return pizza.celsius > 60 ? id : '';\n}\n";
        assert_eq!(judged(vec![c], src, "a.ts"), [(5, "HotPizza.celsius".into(), "breaks".into())]);
    }

    #[test]
    fn a_value_narrowed_out_of_a_union_breaks_where_it_is_written() {
        let c = changed("Topping", "type", "changed", Some("type Topping = \"cheese\" | \"basil\""), Some("type Topping = \"cheese\""), "narrower (TypeScript): code reading it is fine, code creating it no longer fits: \"basil\" | \"cheese\" → \"cheese\"");
        let src = "import type { Topping } from '@acme/kitchen';\n\nexport function offset(t: Topping): number {\n  switch (t) {\n    case \"cheese\": return 1;\n    case \"basil\": return 2;\n  }\n}\n";
        assert_eq!(judged(vec![c], src, "a.ts"), [(6, "Topping".into(), "breaks".into())]);
    }

    #[test]
    fn a_re_export_passes_the_change_on_and_a_changed_value_is_reviewed() {
        let removed = change("PaymentError", "removed", BREAKING, None, "export removed");
        let u = judged(vec![removed], "export * from '@acme/kitchen';\n", "index.ts");
        assert_eq!(u, [(1, "PaymentError".into(), REEXPORTS.into())]);
        let value = changed("TimeUnit.MINUTES", "member", "changed", Some("MINUTES = 'minutes'"), Some("MINUTES = 'mins'"), "enum member's value changed (TypeScript): \"minutes\" → \"mins\"");
        let src = "import { TimeUnit } from '@acme/kitchen';\nexport const u = TimeUnit.MINUTES;\nexport const h = TimeUnit.HOURS;\n";
        let mut targets: HashMap<String, Vec<ApiChange>> = HashMap::new();
        targets.insert("@acme/kitchen".into(), vec![value]);
        let (_, u) = scan(Path::new("a.ts"), src, &targets).unwrap();
        assert_eq!(u.iter().map(|(u, v)| (u.line, u.verdict.as_str(), *v)).collect::<Vec<_>>(), [(2, "review", true)]);
    }

    /// zod 4: `any(params?)` → `any()`, `.strict(message?)` → `.strict()` - only the calls passing the argument break
    /// (not every call, and a method's change isn't a key left out of objects); a constructor's removal is felt at
    /// `new Owner(…)`, not where `.constructor` is read (every object has one)
    #[test]
    fn a_removed_optional_parameter_breaks_only_the_calls_passing_it() {
        let any = ApiChange { kind: "function".into(), ..changed("any", "function", "changed", Some("function any(params?: RawCreateParams): ZodAny"), Some("function any(): ZodAny"), "parameter `params` removed") };
        let strict = changed("ZodObject.strict", "method", "changed", Some("strict(message?: ErrMessage): ZodObject<T, \"strict\">"), Some("strict(): ZodObject<Shape, core.$strict>"), "parameter `message` removed");
        let src = "import { z } from '@acme/kitchen';\nexport const a = z.any();\nexport const b = z.any({ description: 'x' });\nexport const o = z.object({ a: z.any() }).strict();\nexport const p = z.object({}).strict('no extra keys');\n";
        let mut targets: HashMap<String, Vec<ApiChange>> = HashMap::new();
        targets.insert("@acme/kitchen".into(), vec![any, strict, ApiChange { verdict: REVIEW.into(), ..changed("object", "function", "changed", None, Some("function object(shape?: T): ZodObject<T>"), "return type changed") }]);
        let (_, u) = scan(Path::new("a.ts"), &src.replace("import { z }", "import * as z"), &targets).unwrap();
        let got: Vec<(usize, String, String)> = u.into_iter().filter(|(u, _)| u.verdict == "breaks").map(|(u, _)| (u.line, u.export, u.note)).collect();
        assert_eq!(got, [(3, "any".into(), "passes 1 argument: parameter `params` removed".into()), (5, "ZodObject.strict".into(), "passes 1 argument: parameter `message` removed".into())], "{got:#?}");
        let ctor = changed("ZodType.constructor", "constructor", "removed", Some("constructor(def: Def)"), None, "constructor removed");
        let src = "import { ZodType } from '@acme/kitchen';\nexport function name(schema: ZodType) {\n  return schema.constructor.name;\n}\nexport const t = new ZodType({});\n";
        assert_eq!(judged(vec![ctor], src, "a.ts"), [(5, "ZodType.constructor".into(), "breaks".into())]);
        // reached through an imported object (`import { z }`, zod's `z.lazy`): the same, call by call
        let lazy = changed("z.lazy", "function", "changed", Some("create: (getter: () => Inner, params?: RawCreateParams) => ZodLazy<Inner>"), Some("lazy<T extends core.SomeType>(getter: () => T): ZodLazy<T>"), "parameter `params` removed");
        let src = "import { z } from '@acme/kitchen';\nexport const a = z.lazy(() => z.string());\nexport const b = z.lazy(() => z.string(), { description: 'x' });\n";
        assert_eq!(judged(vec![lazy], src, "a.ts"), [(3, "z.lazy".into(), "breaks".into())]);
    }

    /// a consumer's own `_` field is read as ever (`this._client.fetch`): only a changed target's conventional member
    /// (`_def`) hides what's read through it
    #[test]
    fn a_consumers_own_internal_field_is_still_read_through() {
        let fetch = changed("Client.fetch", "method", "removed", Some("fetch(id: number): Promise<unknown>"), None, "method removed");
        let src = "import { Client } from '@acme/kitchen';\nexport class Api {\n  _client = new Client();\n  get(id: number) {\n    return this._client.fetch(id);\n  }\n}\n";
        assert!(judged(vec![fetch.clone()], src, "a.ts").contains(&(5, "Client.fetch".into(), "breaks".into())));
        let def = ApiChange { verdict: INTERNAL.into(), kind: "property".into(), ..changed("Client._def", "property", "changed", Some("_def: Def"), Some("_def: Internals['def']"), "internal API: property type changed") };
        let src = "import { Client } from '@acme/kitchen';\nexport const f = (c: Client) => c._def.fetch;\n";
        let u = judged(vec![fetch, def], src, "a.ts");
        assert!(!u.iter().any(|x| x.1 == "Client.fetch"), "read through the target's `_def`: {u:?}");
        assert!(u.iter().any(|x| x.1 == "Client._def" && x.2 == "review"), "{u:?}");
    }

    /// a consumer's own class declaring a field named as a changed target's internal member (`_def`): what's read
    /// through `this._def`, or through that field elsewhere in the file, is read as ever
    #[test]
    fn a_consumers_own_field_named_as_an_internal_member_is_read_through() {
        let fetch = changed("Client.fetch", "method", "removed", Some("fetch(id: number): Promise<unknown>"), None, "method removed");
        let def = ApiChange { verdict: INTERNAL.into(), kind: "property".into(), ..changed("Client._def", "property", "changed", Some("_def: Def"), Some("_def: Internals['def']"), "internal API: property type changed") };
        let src = "import { Client } from '@acme/kitchen';\nexport class Api {\n  _def = new Client();\n  get(id: number) {\n    return this._def.fetch(id);\n  }\n}\n";
        let u = judged(vec![fetch.clone(), def.clone()], src, "a.ts");
        assert!(u.contains(&(5, "Client.fetch".into(), "breaks".into())), "{u:?}");
        let src = "import { Client } from '@acme/kitchen';\nexport const read = (a: Api) => a._def.fetch;\nclass Api {\n  _def = new Client();\n}\n";
        let u = judged(vec![fetch, def], src, "a.ts");
        assert!(u.contains(&(2, "Client.fetch".into(), "breaks".into())), "{u:?}");
    }

    /// with an argument rule: a reference that isn't a call is reviewed; a parameter only widened breaks no call; and
    /// a return type TypeScript found broken breaks every call, not only those passing the parameter
    #[test]
    fn argument_rules_leave_references_returns_and_widened_parameters_right() {
        let any = changed("any", "function", "changed", Some("function any(params?: RawCreateParams): ZodAny"), Some("function any(): ZodAny"), "parameter `params` removed");
        let src = "import { any } from '@acme/kitchen';\nexport const a = any();\nexport const f = any;\n";
        let u = judged(vec![any], src, "a.ts");
        assert!(u.contains(&(3, "any".into(), "review".into())) && !u.iter().any(|x| x.2 == "breaks"), "{u:?}");
        let wide = changed("f", "function", "changed", Some("function f(a: string, b?: string, c?: X): void"), Some("function f(a: string, b?: string | number): void"), "parameter `c` removed");
        let src = "import { f } from '@acme/kitchen';\nf('a', 'b');\nf('a', 'b', x);\n";
        assert_eq!(judged(vec![wide], src, "a.ts"), [(3, "f".into(), "breaks".into())]);
        let ret = changed("g", "function", "changed", Some("function g(a: string, b?: number): R"), Some("function g(a: string, b?: string): S"), "return type: S lacks `x` (TypeScript)");
        let src = "import { g } from '@acme/kitchen';\ng('a');\ng('a', 1);\n";
        let u = judged(vec![ret], src, "a.ts");
        assert!(u.contains(&(2, "g".into(), "breaks".into())) && u.contains(&(3, "g".into(), "breaks".into())), "{u:?}");
        // a same-arity callback TypeScript names: the calls passing it
        let cb = changed("h", "function", "changed", Some("function h(cb: (a: A) => void, o?: X): void"), Some("function h(cb: (a: B) => void): void"), "parameter `cb`: (a: A) => void no longer accepted (now (a: B) => void) (TypeScript)");
        let src = "import { h } from '@acme/kitchen';\nh(() => {});\n";
        assert!(judged(vec![cb], src, "a.ts").contains(&(2, "h".into(), "breaks".into())));
    }

    /// a method change without an argument rule keeps the earlier judging: its key set in an object made for the owner
    /// breaks, as do reads TypeScript says no longer compile
    #[test]
    fn a_method_change_without_an_argument_rule_is_judged_as_before() {
        let m = changed("Handlers.onSave", "method", "changed", None, None, "narrower (TypeScript): code reading it no longer compiles");
        let src = "import type { Handlers } from '@acme/kitchen';\nexport const h: Handlers = {\n  onSave() {},\n};\nexport const r = (x: Handlers) => x.onSave;\n";
        let u = judged(vec![m], src, "a.ts");
        assert!(u.contains(&(3, "Handlers.onSave".into(), "breaks".into())) && u.contains(&(5, "Handlers.onSave".into(), "breaks".into())), "{u:?}");
    }

    /// a constructor's change reaches `super(…)` in a class extending it, by its arguments, and a class extending it
    /// with no constructor of its own (reviewed: it passes on what `new` gets)
    #[test]
    fn a_constructor_change_reaches_subclasses() {
        let c = changed("Base.constructor", "constructor", "changed", Some("constructor(a: number, b?: number)"), Some("constructor(a: number)"), "parameter `b` removed");
        let src = "import { Base } from '@acme/kitchen';\nexport class Two extends Base {\n  constructor() {\n    super(1, 2);\n  }\n}\nexport class One extends Base {\n  constructor() {\n    super(1);\n  }\n}\nexport class Plain extends Base {}\n";
        let u = judged(vec![c], src, "a.ts");
        assert!(u.contains(&(4, "Base.constructor".into(), "breaks".into())), "{u:?}");
        assert!(!u.iter().any(|x| x.0 == 9 && x.2 == "breaks"), "{u:?}");
        assert!(u.contains(&(12, "Base.constructor".into(), "review".into())), "{u:?}");
    }

    /// a type that drops type parameters breaks the uses passing more, wherever the type is named with them:
    /// `extends`, `implements`, an interface's `extends`, `new Box<…>()`
    #[test]
    fn type_arguments_are_counted_in_heritage_and_new() {
        let c = ApiChange { kind: "class".into(), ..changed("Box", "class", "changed", Some("class Box<A, B, C>"), Some("class Box<A, B>"), "type parameter `C` removed") };
        let src = "import { Box } from '@acme/kitchen';\nexport class X extends Box<1, 2, 3> {}\nexport interface J extends Box<1, 2, 3> {}\nexport class Y implements Box<1, 2, 3> {}\nexport const b = new Box<1, 2, 3>();\nexport const ok: Box<1, 2> = b;\n";
        let u = judged(vec![c], src, "a.ts");
        let lines: Vec<usize> = u.iter().filter(|x| x.2 == "breaks").map(|x| x.0).collect();
        assert_eq!(lines, [2, 3, 4, 5], "{u:?}");
    }

    /// a worker that died says why in Node's words - not the last frame of a native stack trace
    #[test]
    fn a_crashed_worker_says_why() {
        let oom = "<--- Last few GCs --->\nFATAL ERROR: Ineffective mark-compacts near heap limit Allocation failed - JavaScript heap out of memory\n----- Native stack trace -----\n 1: 0x1001 node::Abort()\n135: 0x18d9f3e00 start [/usr/lib/dyld]\n";
        assert!(worker_failure(oom, None).starts_with("the TypeScript worker ran out of memory (FATAL ERROR"), "{}", worker_failure(oom, None));
        let thrown = "/tmp/w.js:120\n    target: ts.ScriptTarget.ES2022,\nTypeError: Cannot read properties of undefined (reading 'ES2022')\n    at run (/tmp/w.js:120:29)\n";
        assert_eq!(worker_failure(thrown, Some(1)), "the TypeScript worker crashed: TypeError: Cannot read properties of undefined (reading 'ES2022')");
        assert_eq!(worker_failure("", Some(3)), "the TypeScript worker exited with code 3");
    }

    /// the worker's heap grows with the consumer (a 4,760-file repository needed 16 GB), within the machine's memory,
    /// never below the 8 GB it always had
    #[test]
    fn the_workers_heap_scales_with_the_files_and_the_machine() {
        assert_eq!(judge_heap_mb(10, Some(65536)), 8192);
        assert_eq!(judge_heap_mb(4760, Some(65536)), 16328);
        assert_eq!(judge_heap_mb(4760, Some(16384)), 12288, "three quarters of the machine's memory");
        assert_eq!(judge_heap_mb(4760, Some(8192)), 8192, "never below what it always had");
        assert_eq!(judge_heap_mb(50_000, None), 16384, "16 GB when the memory isn't known");
    }

    /// a consumer importing what changed in which nothing was found is safe only when TypeScript checked some of it:
    /// else (it didn't run, or reached none of the changed code) "not checked" - and it doesn't import anything, or
    /// there was nothing to check, as before
    #[test]
    fn nothing_found_without_a_type_check_is_not_checked() {
        let report = |typescript: Option<ConsumerTypes>| ConsumerReport { files_using: 2, files_safe: 2, typescript, ..Default::default() };
        assert_eq!(report(None).verdict(), NOT_CHECKED);
        assert_eq!(report(Some(ConsumerTypes { skipped: Some("out of memory".into()), ..Default::default() })).verdict(), NOT_CHECKED);
        assert_eq!(report(Some(ConsumerTypes { ran: true, checked: 0, unreached: vec!["pkg/types.js".into()], ..Default::default() })).verdict(), NOT_CHECKED);
        assert_eq!(report(Some(ConsumerTypes { ran: true, checked: 2, ..Default::default() })).verdict(), "safe");
        assert_eq!(ConsumerReport { nothing_to_check: true, ..report(None) }.verdict(), "safe");
        assert_eq!(ConsumerReport::default().verdict(), "safe", "imports nothing");
        let settled = serde_json::to_value(report(None).settle()).unwrap();
        assert_eq!(settled["verdict"], NOT_CHECKED);
    }

    #[test]
    fn a_key_typescript_says_was_removed_and_a_components_props_are_felt_where_they_are_used() {
        let variant = changed("TypographyVariant", "variable", "changed", None, None, "inferred type: `HEADING_H2_LIGHT` removed: code reading it no longer compiles");
        let src = "import { TypographyVariant, Typography } from '@acme/kitchen';\nconst a = <Typography variant={TypographyVariant.BODY} />;\nconst b = <Typography variant={TypographyVariant.HEADING_H2_LIGHT} />;\n";
        assert_eq!(judged(vec![variant], src, "a.tsx"), [(3, "TypographyVariant".into(), "breaks".into())]);
        let wrap = changed("StackProps.wrap", "property", "removed", Some("wrap?: FlexWrap"), None, "property removed");
        let src = "import { Stack } from '@acme/kitchen';\nconst a = <Stack gap={2} />;\nconst b = <Stack wrap=\"wrap\" />;\n";
        assert_eq!(judged(vec![wrap], src, "a.tsx"), [(3, "StackProps.wrap".into(), "breaks".into())]);
    }

    /// A TypeScript error in `a.ts` on `line`, at offset `start`, in the statement `statement` (its node: its first
    /// character): as the worker gives it now, and as one of the old sources' errors
    fn ts_error(line: usize, start: usize, code: u32, msg: &str, statement: &str) -> (JudgeDiag, OldError) {
        let node = format!("{start}:{}", start + 1);
        let now = JudgeDiag { file: "a.ts".into(), line, code, msg: msg.into(), spec: "pkg".into(), export: String::new(), erased: false, start, norm: msg.into(), statement: statement.into(), node: node.clone() };
        let had = OldError { file: "a.ts".into(), start, code, norm: msg.into(), statement: statement.into(), node };
        (now, had)
    }

    /// (line, code) of the errors `new_errors` keeps, against one old error
    fn kept(now: Vec<JudgeDiag>, had: &OldError) -> Vec<(usize, u32)> {
        new_errors(now, std::slice::from_ref(had)).iter().map(|d| (d.line, d.code)).collect()
    }

    /// rxjs 7.8.1 → 7.8.2: `new Observable<number>(s => { s.next(); })` stops compiling (line 2); `new
    /// Subject<string>().next()` never did (line 3). Both say "Expected 1 arguments, but got 0.": the old line 3
    /// accounts for line 3 only, not for line 2's new error.
    #[test]
    fn an_old_error_with_the_same_message_elsewhere_does_not_hide_a_new_one() {
        const EXPECTED: &str = "Expected 1 arguments, but got 0.";
        let (observable, _) = ts_error(2, 98, 2554, EXPECTED, "95:105");
        let (subject, subject_before) = ts_error(3, 160, 2554, EXPECTED, "117:168");
        assert_eq!(kept(vec![observable, subject], &subject_before), [(2, 2554)]);
        // (whichever comes first)
        let (observable, _) = ts_error(2, 98, 2554, EXPECTED, "95:105");
        let (subject, _) = ts_error(3, 160, 2554, EXPECTED, "117:168");
        assert_eq!(kept(vec![subject, observable], &subject_before), [(2, 2554)]);
    }

    /// `trace` becomes a required member of `Logger`; `const a: Logger = { info: jest.fn() }` without jest's types
    /// had "Cannot find name 'jest'" before and has it still, in the same statement: the missing `trace` is new.
    #[test]
    fn an_old_error_in_the_same_statement_does_not_hide_a_new_one_with_another_message() {
        let (missing, _) = ts_error(3, 6, 2741, "Property 'trace' is missing in type '{ info: any; }' but required in type 'Logger'.", "0:40");
        let (jest, jest_before) = ts_error(3, 28, 2304, "Cannot find name 'jest'.", "0:40");
        assert_eq!(kept(vec![missing, jest], &jest_before), [(3, 2741)]);
        let (missing, _) = ts_error(3, 6, 2741, "Property 'trace' is missing in type '{ info: any; }' but required in type 'Logger'.", "0:40");
        let (jest, _) = ts_error(3, 28, 2304, "Cannot find name 'jest'.", "0:40");
        assert_eq!(kept(vec![jest, missing], &jest_before), [(3, 2741)]);
    }

    /// The same error before and after, at the same place (t3code's `PullRequestService.ts`): not the change's - each
    /// old error once
    #[test]
    fn the_same_error_before_and_after_is_not_the_changes_and_accounts_for_one_error_now() {
        let (now, had) = ts_error(7, 140, 2345, "Argument of type 'string' is not assignable to parameter of type 'never'.", "120:180");
        assert_eq!(kept(vec![now], &had), []);
        let (now, _) = ts_error(7, 140, 2345, "Argument of type 'string' is not assignable to parameter of type 'never'.", "120:180");
        let (twin, _) = ts_error(7, 140, 2345, "Argument of type 'string' is not assignable to parameter of type 'never'.", "120:180");
        assert_eq!(kept(vec![now, twin], &had), [(7, 2345)]);
    }

    /// At the same place under the same code with another message, it's the old error: the message prints the
    /// library's types, which an additive change rewords ("Expected 1 arguments, but got 3." → "Expected 1-2
    /// arguments, but got 3." once an optional parameter is added) - one for one
    #[test]
    fn an_error_at_an_old_errors_place_under_its_code_is_the_old_one_whatever_its_message() {
        let (now, _) = ts_error(4, 60, 2554, "Expected 1-2 arguments, but got 3.", "50:70");
        let (_, had) = ts_error(4, 60, 2554, "Expected 1 arguments, but got 3.", "50:70");
        assert_eq!(kept(vec![now], &had), []);
        let (now, _) = ts_error(4, 60, 2554, "Expected 1-2 arguments, but got 3.", "50:70");
        let (twin, _) = ts_error(4, 60, 2554, "Expected 1-2 arguments, but got 3.", "50:70");
        assert_eq!(kept(vec![now, twin], &had), [(4, 2554)]);
    }

    /// `tick(1, 2, 3)` with an optional parameter added: TypeScript puts "Expected 1-2 arguments, but got 3." on the
    /// first excess argument - `3` now, `2` before - on the same call (the error's node): the old error. Another
    /// count on that call, or the same count on another call, is new.
    #[test]
    fn an_excess_argument_error_that_moved_on_its_call_is_the_old_one() {
        let on_call = |e: (JudgeDiag, OldError)| (JudgeDiag { node: "50:66".into(), ..e.0 }, OldError { node: "50:66".into(), ..e.1 });
        let (_, before) = on_call(ts_error(3, 61, 2554, "Expected 1 arguments, but got 3.", "40:67"));
        let (now, _) = on_call(ts_error(3, 64, 2554, "Expected 1-2 arguments, but got 3.", "40:67"));
        assert_eq!(kept(vec![now], &before), []);
        let (fewer, _) = on_call(ts_error(3, 50, 2554, "Expected 2 arguments, but got 1.", "40:67"));
        assert_eq!(kept(vec![fewer], &before), [(3, 2554)]);
        let (elsewhere, _) = ts_error(5, 90, 2554, "Expected 1-2 arguments, but got 3.", "80:110");
        assert_eq!(kept(vec![elsewhere], &before), [(5, 2554)]);
    }

    /// TypeScript reports the same failure on another node of the statement (the property rather than the
    /// declaration): not the change's - unless there are more of them now than before (which one is new isn't clear)
    #[test]
    fn the_same_error_on_another_node_of_its_statement_is_not_the_changes_unless_there_are_more_now() {
        const MSG: &str = "Type 'number' is not assignable to type 'string'.";
        let (now, _) = ts_error(4, 30, 2322, MSG, "10:60");
        let (_, had) = ts_error(4, 12, 2322, MSG, "10:60");
        assert_eq!(kept(vec![now], &had), []);
        let (a, _) = ts_error(4, 30, 2322, MSG, "10:60");
        let (b, _) = ts_error(4, 44, 2322, MSG, "10:60");
        assert_eq!(kept(vec![a, b], &had), [(4, 2322), (4, 2322)]);
    }

    /// One failed assignment that TypeScript named TS2322 before and TS2375 after (`exactOptionalPropertyTypes`), in
    /// the same statement: not the change's. Two such errors now against one before: which is new isn't clear - both
    /// stay. Another code (a member now missing, TS2741) is never that failure.
    #[test]
    fn a_failed_assignment_renamed_in_its_statement_is_not_the_changes_when_unambiguous() {
        // (the declaration `hs: Headers = { accept }` at 22..58 holds the property `accept` at 33)
        let declaration = |e: (JudgeDiag, OldError)| (JudgeDiag { node: "22:58".into(), ..e.0 }, e.1);
        let (_, before) = ts_error(4, 33, 2322, "Type 'number | undefined' is not assignable to type 'string | undefined'.", "20:60");
        let (after, _) = declaration(ts_error(4, 26, 2375, "Type '{ accept: number | undefined; }' is not assignable to type 'Headers' with 'exactOptionalPropertyTypes: true'.", "20:60"));
        assert_eq!(kept(vec![after], &before), []);
        let (after, _) = ts_error(4, 26, 2375, "Type '{ accept: number | undefined; }' is not assignable to type 'Headers' with 'exactOptionalPropertyTypes: true'.", "20:60");
        let (other, _) = ts_error(4, 40, 2719, "Type 'Headers' is not assignable to type 'Headers'. Two different types with this name exist.", "20:60");
        assert_eq!(kept(vec![after, other], &before), [(4, 2375), (4, 2719)]);
        let (missing, _) = ts_error(4, 26, 2741, "Property 'trace' is missing in type '{}' but required in type 'Logger'.", "20:60");
        assert_eq!(kept(vec![missing], &before), [(4, 2741)]);
        // (on the property under `exactOptionalPropertyTypes` before, on the declaration after)
        let (_, on_property) = ts_error(4, 33, 2412, "Type 'number | undefined' is not assignable to type 'string | undefined' with 'exactOptionalPropertyTypes: true'.", "20:60");
        let (after, _) = declaration(ts_error(4, 26, 2375, "Type '{ accept: number | undefined; }' is not assignable to type 'Headers' with 'exactOptionalPropertyTypes: true'.", "20:60"));
        assert_eq!(kept(vec![after], &on_property), []);
        // (another assignment of the statement - a sibling property: new)
        let (sibling, _) = ts_error(4, 50, 2375, "Type '{ size: number | undefined; }' is not assignable to type 'Props' with 'exactOptionalPropertyTypes: true'.", "20:60");
        assert_eq!(kept(vec![sibling], &on_property), [(4, 2375)]);
        // (in another statement: new)
        let (elsewhere, _) = ts_error(6, 90, 2375, "Type '{ accept: number | undefined; }' is not assignable to type 'Headers' with 'exactOptionalPropertyTypes: true'.", "80:120");
        assert_eq!(kept(vec![elsewhere], &before), [(6, 2375)]);
    }

    /// A pre-existing error whose message prints a library type that changed additively (a union widened) - same
    /// file, position, code; only the printed type differs: the old error
    #[test]
    fn a_pre_existing_error_with_a_reworded_message_is_not_new() {
        let (now, _) = ts_error(3, 40, 2345, "Argument of type '\"x\"' is not assignable to parameter of type '\"a\" | \"b\" | \"c\"'.", "20:60");
        let (_, had) = ts_error(3, 40, 2345, "Argument of type '\"x\"' is not assignable to parameter of type '\"a\" | \"b\"'.", "20:60");
        assert_eq!(kept(vec![now], &had), [], "pre-existing error reported as new because its message drifted");
    }

    /// The same TS2322 at the same position, the target's printed shape changed (an optional property added): the old
    /// error
    #[test]
    fn a_pre_existing_assignment_error_with_a_reworded_message_is_not_new() {
        let (now, _) = ts_error(3, 40, 2322, "Type 'number' is not assignable to type '{ a: string; b?: string; }'.", "20:60");
        let (_, had) = ts_error(3, 40, 2322, "Type 'number' is not assignable to type '{ a: string; }'.", "20:60");
        assert_eq!(kept(vec![now], &had), [], "pre-existing 2322 reported as new because its message drifted");
    }

    /// One big statement (a JSX tree, a config object): a pre-existing TS2322 doesn't hide a new TS2375 on another
    /// node far away in it
    #[test]
    fn review_rule3_hides_new_assignment_failure_on_another_node_of_a_big_statement() {
        let (_, old_prop) = ts_error(10, 300, 2322, "Type 'number' is not assignable to type 'string'.", "100:5000");
        let (old_now, _) = ts_error(10, 300, 2322, "Type 'number' is not assignable to type 'string'.", "100:5000");
        // the old error is still there (rule 1 takes it) - a new one: kept
        let (new_far, _) = ts_error(90, 4200, 2375, "Type '{ size: number | undefined; }' is not assignable to type 'Props' with 'exactOptionalPropertyTypes: true'.", "100:5000");
        assert_eq!(kept(vec![old_now, new_far], &old_prop), [(90, 2375)]);
        // (the old error's message reworded - still the old error, at its position under its code - and a new 2375
        // elsewhere: kept)
        let (drifted, _) = ts_error(10, 300, 2322, "Type 'number' is not assignable to type 'string | undefined'.", "100:5000");
        let (new_far, _) = ts_error(90, 4200, 2375, "Type '{ size: number | undefined; }' is not assignable to type 'Props' with 'exactOptionalPropertyTypes: true'.", "100:5000");
        let k = kept(vec![drifted, new_far], &old_prop);
        assert!(k.contains(&(90, 2375)), "new 2375 hidden: {k:?}");
    }

    /// The old error disappears (fixed by the change) and a new, unrelated assignment failure under another code
    /// appears elsewhere in the same statement, on another node: new, not paired with the fixed one
    #[test]
    fn review_rule3_pairs_a_fixed_old_error_with_an_unrelated_new_one() {
        let (_, old_prop) = ts_error(10, 300, 2322, "Type 'number' is not assignable to type 'string'.", "100:5000");
        let (new_far, _) = ts_error(90, 4200, 2375, "Type '{ size: number | undefined; }' is not assignable to type 'Props' with 'exactOptionalPropertyTypes: true'.", "100:5000");
        assert_eq!(kept(vec![new_far], &old_prop), [(90, 2375)], "unrelated new failure swallowed by a fixed old one");
    }

    /// `f(1, 2, 3)` was too many for `f(a)`; the change makes f take 4 required: "Expected 4 arguments, but got 3." on
    /// the same call (at the callee now). Dropping arguments no longer fixes it: a new break, not the old error.
    #[test]
    fn review2_too_many_becomes_too_few_on_the_same_call() {
        let on_call = |e: (JudgeDiag, OldError)| (JudgeDiag { node: "50:66".into(), ..e.0 }, OldError { node: "50:66".into(), ..e.1 });
        let (_, before) = on_call(ts_error(3, 61, 2554, "Expected 1 arguments, but got 3.", "40:67"));
        let (now, _) = on_call(ts_error(3, 50, 2554, "Expected 4 arguments, but got 3.", "40:67"));
        assert_eq!(kept(vec![now], &before), [(3, 2554)], "arity made stricter hidden by an old excess error on the call");
    }

    /// `h(f(x))`: the change loosens h (its old "Expected 2 arguments, but got 1." goes) and tightens f (the same
    /// message, at f's callee). The worker gives each error its innermost call (`callAt`: f's `52:58`, not h's
    /// `50:60`), so h's fixed error doesn't hide f's new one.
    #[test]
    fn review2_nested_call_attributed_to_outer_call() {
        let (_, h_old) = ts_error(3, 50, 2554, "Expected 2 arguments, but got 1.", "40:67");
        let h_old = OldError { node: "50:60".into(), ..h_old };
        let (f_new, _) = ts_error(3, 52, 2554, "Expected 2 arguments, but got 1.", "40:67");
        let f_new = JudgeDiag { node: "52:58".into(), ..f_new };
        assert_eq!(kept(vec![f_new], &h_old), [(3, 2554)], "f's new arity break hidden by h's fixed one");
    }

    /// The counts a wrong-count message expects, and when a new one still accepts every count the old one did
    #[test]
    fn argument_count_messages_are_read_as_ranges() {
        assert_eq!(expected_arguments("Expected 2 arguments, but got 1."), Some((2, 2)));
        assert_eq!(expected_arguments("Expected 1-2 arguments, but got 3."), Some((1, 2)));
        assert_eq!(expected_arguments("Expected at least 1 arguments, but got 0."), Some((1, u32::MAX)));
        assert_eq!(expected_arguments("Cannot find name 'jest'."), None);
        assert!(accepts_as_many("Expected 1 arguments, but got 3.", "Expected 1-2 arguments, but got 3."));
        assert!(accepts_as_many("Expected 2 arguments, but got 1.", "Expected 2 arguments, but got 1."));
        assert!(!accepts_as_many("Expected 1 arguments, but got 3.", "Expected 4 arguments, but got 3."));
        assert!(!accepts_as_many("Expected 1-3 arguments, but got 4.", "Expected 2-3 arguments, but got 4."));
        assert!(!accepts_as_many("Expected at least 1 arguments, but got 0.", "Expected 1-5 arguments, but got 0."));
    }

    /// Many files with many errors each, every one pre-existing (types not installed): matched in linear time
    #[test]
    fn new_errors_scales() {
        let (files, per) = (200usize, 250usize);
        let mut now = Vec::new();
        let mut had = Vec::new();
        for f in 0..files {
            for e in 0..per {
                let (mut d, mut h) = ts_error(e + 1, e * 10, 7026, "JSX element implicitly has type 'any' because no interface 'JSX.IntrinsicElements' exists.", &format!("{}:{}", e * 10, e * 10 + 5));
                d.file = format!("src/some/deep/folder/file-{f}.tsx");
                h.file = d.file.clone();
                now.push(d);
                had.push(h);
            }
        }
        let t = std::time::Instant::now();
        let k = new_errors(now, &had);
        let ms = t.elapsed().as_millis();
        eprintln!("new_errors: {} errors now/before -> {} kept in {ms} ms", files * per, k.len());
        assert!(k.is_empty());
        assert!(ms < 2000, "{ms} ms for {} errors", files * per);
    }
}
