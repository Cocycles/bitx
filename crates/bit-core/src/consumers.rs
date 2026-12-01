//! `bitx impact --repo <dir>`: what the workspace's API changes do to another repository that uses its packages.
//! The repo's code is read, never installed or built: every file importing a changed package, and in it each use of
//! what changed - a removed export imported, a call passing fewer arguments than the new signature requires, a
//! changed type used - with its file and line.

use crate::api::{ApiChange, BREAKING, REVIEW};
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
    /// breaks, or review (a changed type used: whether it breaks depends on how)
    pub verdict: String,
    /// why, in this use's terms: "`PaymentError` was removed", "passes 1 argument, `attempts` is now required"
    pub note: String,
}

/// What the changes do to one consumer
#[derive(Debug, Clone, Default, Serialize)]
pub struct ConsumerReport {
    /// as given: a path or a git URL, or `name@version` for a package
    pub target: String,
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

    /// breaks, else review, else safe (or unknown when the consumer couldn't be read)
    pub fn verdict(&self) -> &'static str {
        if self.error.is_some() {
            "unknown"
        } else if self.uses.iter().any(|u| u.verdict == "breaks") {
            "breaks"
        } else if self.uses.iter().any(|u| u.verdict == "review") {
            "review"
        } else {
            "safe"
        }
    }
}

/// The changes a consumer could feel, by the module specifier that brings them in (`@acme/checkout-flow`, or
/// `@acme/checkout-flow/sub` for an `exports` subpath's): the export (or `Owner.member`) and its change
pub type Targets = HashMap<String, Vec<ApiChange>>;

/// `api_changes` (by component id) as `Targets`: each component's package name (its package.json `name` in a
/// manifest workspace, Bit's package name otherwise), only the changes that can break a consumer
pub fn targets(ws: &crate::workspace::Workspace, api_changes: &BTreeMap<String, Vec<ApiChange>>) -> Targets {
    let bitmap = ws.bitmap().ok();
    let mut out: Targets = HashMap::new();
    for (id, changes) in api_changes {
        let manifest_name = bitmap
            .as_ref()
            .and_then(|b| b.entries.iter().find(|e| e.id().to_string() == *id))
            .and_then(|e| std::fs::read_to_string(ws.root.join(e.root_dir()).join("package.json")).ok())
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s.trim_start_matches('\u{feff}')).ok())
            .and_then(|pj| pj["name"].as_str().map(String::from));
        let pkg = manifest_name.unwrap_or_else(|| crate::deps::detect::component_package_name(&crate::models::ComponentId::parse_scoped(id).0));
        for c in changes.iter().filter(|c| c.verdict == BREAKING || c.verdict == REVIEW) {
            // `./sub:Name`: the subpath's own specifier
            let (spec, name) = match c.name.split_once(':').filter(|(s, _)| s.starts_with("./")) {
                Some((sub, n)) => (format!("{pkg}/{}", sub.trim_start_matches("./")), n.to_string()),
                None => (pkg.clone(), c.name.clone()),
            };
            out.entry(spec).or_default().push(ApiChange { name, ..c.clone() });
        }
    }
    out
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
    let fail = |e: String| ConsumerReport { target: spec.to_string(), kind: "repo".into(), error: Some(e), ..Default::default() };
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
pub fn check_package(ws_root: &Path, spec: &str, targets: &Targets) -> ConsumerReport {
    let fail = |e: String| ConsumerReport { target: spec.to_string(), kind: "package".into(), error: Some(e), ..Default::default() };
    // `name`, `name@version`, `@scope/name@version`
    let (name, wanted) = match spec.rsplit_once('@').filter(|(n, _)| !n.is_empty()) {
        Some((n, v)) => (n.to_string(), Some(v.to_string())),
        None => (spec.to_string(), None),
    };
    let regs = crate::install::registry::Registries::load(ws_root, None);
    let dl = crate::install::registry::Downloader::new();
    let registry = regs.registry_for(&name);
    let url = format!("{registry}/{}", name.replacen('/', "%2F", 1));
    let meta = match dl.get_json(&regs, &registry, &url) {
        Ok(m) => m,
        Err(e) => return fail(format!("{e:#}")),
    };
    let version = match wanted {
        Some(v) if meta["versions"][v.as_str()].is_object() => v,
        Some(tag) => match meta["dist-tags"][tag.as_str()].as_str() {
            Some(v) => v.to_string(),
            None => return fail(format!("{name} has no version or tag {tag}")),
        },
        None => match meta["dist-tags"]["latest"].as_str() {
            Some(v) => v.to_string(),
            None => return fail(format!("{name} has no latest version")),
        },
    };
    let Some(integrity) = meta["versions"][version.as_str()]["dist"]["integrity"].as_str().map(String::from) else {
        return fail(format!("{name}@{version} has no integrity in the registry"));
    };
    let store = match crate::install::registry::Store::open() {
        Ok(s) => s,
        Err(e) => return fail(format!("{e:#}")),
    };
    if !store.has(&integrity) {
        if let Err(e) = dl.fetch_into_store(&regs, &store, &name, &version, &integrity, true) {
            return fail(format!("{e:#}"));
        }
    }
    let dir = match store.path_for(&integrity) {
        Ok(d) => d,
        Err(e) => return fail(format!("{e:#}")),
    };
    ConsumerReport { kind: "package".into(), ..check_tree(&dir, &format!("{name}@{version}"), targets, true) }
}

fn check_tree(dir: &Path, label: &str, targets: &Targets, whole: bool) -> ConsumerReport {
    let mut report = ConsumerReport { target: label.to_string(), kind: if whole { "package".into() } else { "repo".into() }, ..Default::default() };
    if !dir.is_dir() {
        report.error = Some(format!("{} isn't a directory", dir.display()));
        return report;
    }
    if targets.is_empty() {
        return report;
    }
    let mut files = Vec::new();
    collect(dir, &mut files, whole);
    files.sort();
    for f in files {
        let Ok(src) = std::fs::read_to_string(&f) else {
            report.unreadable.push(rel(dir, &f));
            continue;
        };
        // (a file that doesn't name a changed package can't import it)
        if !targets.keys().any(|spec| src.contains(spec.as_str())) {
            continue;
        }
        match scan(&f, &src, targets) {
            Some((imports, uses)) => {
                if imports == 0 {
                    continue;
                }
                report.files_using += 1;
                if uses.is_empty() {
                    report.files_safe += 1;
                }
                let file = rel(dir, &f);
                report.uses.extend(uses.into_iter().map(|u| Use { file: file.clone(), ..u }));
            }
            None => report.unreadable.push(rel(dir, &f)),
        }
    }
    report
}

fn rel(root: &Path, f: &Path) -> String {
    f.strip_prefix(root).unwrap_or(f).to_string_lossy().replace('\\', "/")
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>, whole: bool) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            let skip = if whole { name == "node_modules" } else { SKIP_DIRS.contains(&name.as_str()) || name.starts_with('.') };
            if !skip {
                collect(&p, out, whole);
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

struct Scan<'a> {
    targets: &'a Targets,
    cm: Lrc<SourceMap>,
    bindings: HashMap<String, Binding>,
    /// (binding's local name or `ns.Export`, line, Some(argument count) for a call)
    refs: Vec<(String, usize, Option<usize>)>,
    /// (spec, export, line): imported (or re-exported) by name
    imported: Vec<(String, String, usize)>,
    imports: usize,
    /// spans of the import specifiers: not references
    decl_spans: BTreeSet<(u32, u32)>,
}

impl Scan<'_> {
    fn line(&self, span: Span) -> usize {
        self.cm.lookup_char_pos(span.lo).line
    }
    fn wanted(&self, spec: &str) -> bool {
        self.targets.contains_key(spec)
    }
    fn bind(&mut self, local: &Ident, spec: &str, export: Option<String>) {
        self.decl_spans.insert((local.span.lo.0, local.span.hi.0));
        if let Some(e) = &export {
            let line = self.line(local.span);
            self.imported.push((spec.to_string(), e.clone(), line));
        }
        self.bindings.insert(local.sym.to_string(), Binding { spec: spec.to_string(), export });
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
                self.imported.push((spec.clone(), module_export_name(&n.orig), line));
            }
        }
    }

    fn visit_export_all(&mut self, e: &ExportAll) {
        let spec = e.src.value.to_string_lossy().to_string();
        if self.wanted(&spec) {
            self.imports += 1;
            let line = self.line(e.span);
            // everything passes on: each changed export is used here
            for c in self.targets.get(&spec).into_iter().flatten() {
                self.imported.push((spec.clone(), c.name.split('.').next().unwrap_or(&c.name).to_string(), line));
            }
        }
    }

    // `const { X: y } = require('pkg')`, `const m = require('pkg')`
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
        d.visit_children_with(self);
    }

    fn visit_call_expr(&mut self, c: &CallExpr) {
        if let Callee::Expr(callee) = &c.callee {
            let n = c.args.len();
            let line = self.line(c.span);
            match &**callee {
                Expr::Ident(i) if self.bindings.contains_key(&*i.sym) => {
                    self.refs.push((i.sym.to_string(), line, Some(n)));
                    for a in &c.args {
                        a.visit_with(self);
                    }
                    return;
                }
                Expr::Member(m) => {
                    if let (Expr::Ident(o), MemberProp::Ident(p)) = (&*m.obj, &m.prop) {
                        if self.bindings.get(&*o.sym).is_some_and(|b| b.export.is_none()) {
                            self.refs.push((format!("{}.{}", o.sym, p.sym), line, Some(n)));
                            for a in &c.args {
                                a.visit_with(self);
                            }
                            return;
                        }
                    }
                }
                _ => {}
            }
        }
        c.visit_children_with(self);
    }

    fn visit_member_expr(&mut self, m: &MemberExpr) {
        if let (Expr::Ident(o), MemberProp::Ident(p)) = (&*m.obj, &m.prop) {
            if self.bindings.get(&*o.sym).is_some_and(|b| b.export.is_none()) {
                let line = self.line(m.span);
                self.refs.push((format!("{}.{}", o.sym, p.sym), line, None));
                return;
            }
        }
        m.visit_children_with(self);
    }

    fn visit_ident(&mut self, i: &Ident) {
        if self.bindings.contains_key(&*i.sym) && !self.decl_spans.contains(&(i.span.lo.0, i.span.hi.0)) {
            let line = self.line(i.span);
            self.refs.push((i.sym.to_string(), line, None));
        }
    }

    // a type position (`e: PaymentError`) names it too
    fn visit_ts_type_ref(&mut self, t: &TsTypeRef) {
        match &t.type_name {
            TsEntityName::Ident(i) => self.visit_ident(i),
            TsEntityName::TsQualifiedName(q) => {
                if let TsEntityName::Ident(o) = &q.left {
                    if self.bindings.get(&*o.sym).is_some_and(|b| b.export.is_none()) {
                        let line = self.line(t.span());
                        self.refs.push((format!("{}.{}", o.sym, q.right.sym), line, None));
                    }
                }
            }
        }
        t.type_params.visit_with(self);
    }

    // `<Button />`
    fn visit_jsx_element_name(&mut self, n: &JSXElementName) {
        if let JSXElementName::Ident(i) = n {
            self.visit_ident(i);
        }
    }
}

/// One file: how many imports of a changed package it has, and its uses of what changed. None when it doesn't parse.
fn scan(path: &Path, src: &str, targets: &Targets) -> Option<(usize, Vec<Use>)> {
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
    let mut s = Scan { targets, cm, bindings: HashMap::new(), refs: Vec::new(), imported: Vec::new(), imports: 0, decl_spans: BTreeSet::new() };
    module.visit_with(&mut s);
    Some((s.imports, judge(&s)))
}

/// Each use of a changed export, judged by its change
fn judge(s: &Scan) -> Vec<Use> {
    let mut out: Vec<Use> = Vec::new();
    let mut push = |u: Use| {
        if !out.iter().any(|o| o.line == u.line && o.export == u.export && o.verdict == u.verdict) {
            out.push(u);
        }
    };
    let use_of = |spec: &str, export: &str, line: usize, verdict: &str, note: String| Use { file: String::new(), line, package: spec.to_string(), export: export.to_string(), verdict: verdict.to_string(), note };
    // the references to each changed export: (line, Some(args) for a call)
    let refs_to = |spec: &str, export: &str| -> Vec<(usize, Option<usize>)> {
        let mut v = Vec::new();
        for (name, line, args) in &s.refs {
            let hit = match name.split_once('.') {
                // `ns.Export` through a namespace binding
                Some((ns, e)) => e == export && s.bindings.get(ns).is_some_and(|b| b.export.is_none() && b.spec == spec),
                None => s.bindings.get(name).is_some_and(|b| b.spec == spec && b.export.as_deref() == Some(export)),
            };
            if hit {
                v.push((*line, *args));
            }
        }
        v
    };
    for (spec, changes) in s.targets {
        for c in changes {
            // a member's change: felt where its owner is used
            let (owner, member) = match c.name.split_once('.') {
                Some((o, m)) => (o, Some(m)),
                None => (c.name.as_str(), None),
            };
            let imported_here: Vec<usize> = s.imported.iter().filter(|(sp, e, _)| sp == spec && e == owner).map(|(_, _, l)| *l).collect();
            let refs = refs_to(spec, owner);
            if imported_here.is_empty() && refs.is_empty() {
                continue;
            }
            let reason = c.reason.clone().unwrap_or_else(|| format!("{} {}", c.kind, c.change));
            if c.verdict == REVIEW {
                // where it's used (its import only when nothing uses it past that)
                let lines: Vec<usize> = if refs.is_empty() { imported_here.clone() } else { refs.iter().map(|(l, _)| *l).collect() };
                for l in lines {
                    push(use_of(spec, &c.name, l, "review", reason.clone()));
                }
                continue;
            }
            // breaking
            if c.change == "removed" && member.is_none() {
                for l in imported_here.iter().copied().chain(refs.iter().map(|(l, _)| *l)) {
                    push(use_of(spec, &c.name, l, "breaks", format!("`{}` was removed", c.name)));
                }
                continue;
            }
            // a callable now requiring more arguments: only the calls passing too few break
            let required = c.after.as_deref().and_then(crate::api::required_params);
            if let (Some(req), None) = (required, member) {
                let calls: Vec<(usize, usize)> = refs.iter().filter_map(|(l, a)| a.map(|n| (*l, n))).collect();
                if !calls.is_empty() {
                    for (l, n) in calls.into_iter().filter(|(_, n)| *n < req) {
                        push(use_of(spec, &c.name, l, "breaks", format!("passes {n} argument{}: {reason}", if n == 1 { "" } else { "s" })));
                    }
                    continue;
                }
            }
            // anything else breaking: each use is where it's felt
            let lines: Vec<usize> = if refs.is_empty() { imported_here } else { refs.iter().map(|(l, _)| *l).collect() };
            for l in lines {
                push(use_of(spec, &c.name, l, "breaks", reason.clone()));
            }
        }
    }
    out.sort_by(|a, b| a.line.cmp(&b.line).then(a.export.cmp(&b.export)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(name: &str, change: &str, verdict: &str, after: Option<&str>, reason: &str) -> ApiChange {
        ApiChange { name: name.into(), kind: "function".into(), change: change.into(), before: None, after: after.map(String::from), verdict: verdict.into(), reason: Some(reason.into()), probe: false }
    }

    fn uses(src: &str, file: &str) -> Vec<(usize, String, String)> {
        let mut targets: Targets = HashMap::new();
        targets.insert(
            "@acme/checkout-flow".into(),
            vec![
                change("PaymentError", "removed", BREAKING, None, "export removed"),
                change("retryPayment", "changed", BREAKING, Some("function retryPayment(orderId: string, attempts: number): Promise<boolean>"), "parameter `attempts` is now required"),
            ],
        );
        let (_, u) = scan(Path::new(file), src, &targets).expect("parses");
        u.into_iter().map(|u| (u.line, u.export, u.verdict)).collect()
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
        let mut targets: Targets = HashMap::new();
        targets.insert("@acme/checkout-flow".into(), vec![change("PaymentError", "removed", BREAKING, None, "export removed")]);
        let (imports, u) = scan(Path::new("a.ts"), "import { other } from '@acme/checkout-flow';\nother();\n", &targets).unwrap();
        assert_eq!((imports, u.len()), (1, 0));
    }
}
