//! Go modules as components: until a Go env exists, their install, build and tests are the go command's. A module
//! is a directory with its own `go.mod`; the workspace's modules are its `go.work`'s `use` list, else the root's module
//! and the modules nested under it (Go's own boundaries: `vendor`, `testdata`, `_` and `.` directories aren't looked
//! in). A module's version is its release's git tag, as Go resolves it: `v1.2.0` for the repository's root module,
//! `libs/money/v1.2.0` for one in `libs/money`. Bit's own settings for a module are `go.mod` comments, which the go
//! command keeps: `// bit.name = finance/money`, `// bit.scope = acme.billing`, `// bit.kind = service`,
//! `// bit.test = false`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};

use crate::toolchain::Installed;

pub const GO_MOD: &str = "go.mod";
pub const GO_WORK: &str = "go.work";

// ---- go.mod and go.work ------------------------------------------------------------------------------------------

/// A directive of a go.mod or go.work: its verb (`require`, inside a `require ( … )` block too), its arguments with
/// their byte offsets in the file, and the line's `//` comment.
#[derive(Debug, Clone, PartialEq)]
struct Directive {
    verb: String,
    args: Vec<(usize, String)>,
    comment: String,
}

/// The whitespace-separated fields of `line` (quotes taken off: `"a b"` is one field), each with its offset.
fn fields(line: &str, offset: usize) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b[i] == b'"' || b[i] == b'`' {
            let q = b[i];
            let start = i + 1;
            let mut j = start;
            while j < b.len() && b[j] != q {
                j += if b[j] == b'\\' && q == b'"' { 2 } else { 1 };
            }
            out.push((offset + start, line[start..j.min(b.len())].to_string()));
            i = j + 1;
            continue;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        out.push((offset + start, line[start..i].to_string()));
    }
    out
}

fn directives(src: &str) -> Vec<Directive> {
    let mut out = Vec::new();
    let mut block: Option<String> = None;
    let mut off = 0;
    for raw in src.split_inclusive('\n') {
        let at = off;
        off += raw.len();
        let line = raw.trim_end_matches(['\n', '\r']);
        let (code, comment) = match line.find("//") {
            Some(i) => (&line[..i], line[i + 2..].trim().to_string()),
            None => (line, String::new()),
        };
        let fs = fields(code, at);
        if fs.is_empty() {
            continue;
        }
        if let Some(verb) = &block {
            if fs.len() == 1 && fs[0].1 == ")" {
                block = None;
                continue;
            }
            out.push(Directive {
                verb: verb.clone(),
                args: fs,
                comment,
            });
            continue;
        }
        let verb = fs[0].1.clone();
        // `require (` opens a block (`require(` too)
        if let Some(v) = verb.strip_suffix('(') {
            block = Some(v.to_string());
            continue;
        }
        if fs.len() == 2 && fs[1].1 == "(" {
            block = Some(verb);
            continue;
        }
        out.push(Directive {
            verb,
            args: fs[1..].to_vec(),
            comment,
        });
    }
    out
}

/// A `require`: the module path, its version and the version's byte span (to edit it in place), whether `// indirect`.
#[derive(Debug, Clone, PartialEq)]
pub struct Require {
    pub path: String,
    pub version: String,
    pub span: (usize, usize),
    pub indirect: bool,
}

/// A `replace`: the module (and version) replaced, and its replacement: a local directory (`./x`, `../x`, an absolute
/// path) or another module at a version.
#[derive(Debug, Clone, PartialEq)]
pub struct Replace {
    pub from: String,
    pub to: String,
    pub to_version: Option<String>,
}

impl Replace {
    /// The replacement is a directory on disk.
    pub fn local(&self) -> bool {
        self.to_version.is_none()
            && (self.to.starts_with("./")
                || self.to.starts_with("../")
                || self.to == "."
                || self.to == ".."
                || Path::new(&self.to).is_absolute())
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GoMod {
    pub module: Option<String>,
    /// the `go` directive: the language version the module requires
    pub go: Option<String>,
    pub requires: Vec<Require>,
    pub replaces: Vec<Replace>,
    /// `// bit.<key> = <value>` comments: key → value
    pub bit: Vec<(String, String)>,
}

fn replace_of(args: &[(usize, String)]) -> Option<Replace> {
    let arrow = args.iter().position(|(_, a)| a == "=>")?;
    let from = args.first()?.1.clone();
    let to = args.get(arrow + 1)?.1.clone();
    Some(Replace {
        from,
        to,
        to_version: args.get(arrow + 2).map(|(_, v)| v.clone()),
    })
}

/// `// bit.name = finance/money` (or `bit.name: …`, `bit.name …`) comment lines.
fn bit_comments(src: &str) -> Vec<(String, String)> {
    src.lines()
        .filter_map(|l| l.trim().strip_prefix("//"))
        .filter_map(|c| c.trim().strip_prefix("bit."))
        .filter_map(|rest| {
            let key: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            let value = rest[key.len()..]
                .trim_start()
                .trim_start_matches(['=', ':'])
                .trim()
                .trim_matches(['"', '\''])
                .to_string();
            (!key.is_empty()).then_some((key, value))
        })
        .collect()
}

pub fn parse_go_mod(src: &str) -> GoMod {
    let mut m = GoMod {
        bit: bit_comments(src),
        ..Default::default()
    };
    for d in directives(src) {
        match d.verb.as_str() {
            "module" => m.module = d.args.first().map(|(_, a)| a.clone()),
            "go" => m.go = d.args.first().map(|(_, a)| a.clone()),
            "require" => {
                if let (Some((_, path)), Some((at, version))) = (d.args.first(), d.args.get(1)) {
                    m.requires.push(Require {
                        path: path.clone(),
                        version: version.clone(),
                        span: (*at, at + version.len()),
                        indirect: d.comment.split(';').any(|c| c.trim() == "indirect"),
                    });
                }
            }
            "replace" => m.replaces.extend(replace_of(&d.args)),
            _ => {}
        }
    }
    m
}

pub fn read_go_mod(dir: &Path) -> Option<GoMod> {
    Some(parse_go_mod(
        &std::fs::read_to_string(dir.join(GO_MOD)).ok()?,
    ))
}

/// A go.work: its `go` version, the module directories it `use`s (as written), its replaces.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GoWork {
    pub go: Option<String>,
    pub uses: Vec<String>,
    pub replaces: Vec<Replace>,
}

pub fn parse_go_work(src: &str) -> GoWork {
    let mut w = GoWork::default();
    for d in directives(src) {
        match d.verb.as_str() {
            "go" => w.go = d.args.first().map(|(_, a)| a.clone()),
            "use" => w.uses.extend(d.args.first().map(|(_, a)| a.clone())),
            "replace" => w.replaces.extend(replace_of(&d.args)),
            _ => {}
        }
    }
    w
}

pub fn read_go_work(root: &Path) -> Option<GoWork> {
    Some(parse_go_work(
        &std::fs::read_to_string(root.join(GO_WORK)).ok()?,
    ))
}

// ---- modules ---------------------------------------------------------------------------------------------------

/// `dir` holds a Go module: a go.mod declaring one.
pub fn is_module(dir: &Path) -> bool {
    dir.join(GO_MOD).is_file()
}

/// A directory the go command never looks in for a module's packages: `vendor`, `testdata`, and those starting with
/// `.` or `_`.
pub fn ignored_dir(name: &str) -> bool {
    name == "vendor"
        || name == "testdata"
        || name.starts_with('.')
        || name.starts_with('_')
        || name == "node_modules"
}

/// The modules the workspace declares (workspace-relative directories): its go.work's `use`s; without one, the
/// root's own module and every module nested in the repository (each with its own go.mod).
pub fn declared_modules(root: &Path) -> Vec<String> {
    if let Some(w) = read_go_work(root) {
        let mut out: Vec<String> = w
            .uses
            .iter()
            .map(|u| crate::core_envs::normalize(u))
            .filter(|d| !d.starts_with("..") && is_module(&root.join(d)))
            .collect();
        out.sort();
        out.dedup();
        return out;
    }
    let mut out = Vec::new();
    if is_module(root) {
        out.push(".".to_string());
    }
    out.extend(nested_modules(root));
    out
}

/// The modules under `root` (not `root` itself), workspace-relative, sorted.
pub fn nested_modules(root: &Path) -> Vec<String> {
    let mut out: Vec<String> = ignore::WalkBuilder::new(root)
        .hidden(true)
        .filter_entry(|e| {
            !(e.depth() > 0
                && e.file_type().is_some_and(|t| t.is_dir())
                && ignored_dir(&e.file_name().to_string_lossy()))
        })
        .build()
        .flatten()
        .filter(|e| {
            e.depth() > 1 && e.file_name() == GO_MOD && e.file_type().is_some_and(|t| t.is_file())
        })
        .filter_map(|e| {
            e.path()
                .parent()?
                .strip_prefix(root)
                .ok()
                .map(|r| r.to_string_lossy().replace('\\', "/"))
        })
        .collect();
    out.sort();
    out
}

/// A module path without its major-version suffix: `example.com/money/v2` → `example.com/money`.
pub fn without_major(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((base, last))
            if last.len() > 1
                && last.starts_with('v')
                && last[1..].chars().all(|c| c.is_ascii_digit())
                && last[1..].parse::<u64>().is_ok_and(|n| n >= 2) =>
        {
            base
        }
        _ => path,
    }
}

/// The major version a module path declares: 2 for `…/v2`, else None (v0 or v1).
pub fn path_major(path: &str) -> Option<u64> {
    let stripped = without_major(path);
    (stripped != path)
        .then(|| path[stripped.len() + 2..].parse().ok())
        .flatten()
}

/// The module's name for its id: its module path after the root module's (`github.com/acme/shop/libs/money` →
/// `libs/money` in `github.com/acme/shop`), else its last element - without a major-version suffix either way.
pub fn module_name(root: &Path, module: &str) -> String {
    let own = without_major(module);
    if let Some(root_module) = read_go_mod(root).and_then(|m| m.module) {
        let base = without_major(&root_module);
        if let Some(rest) = own.strip_prefix(base).and_then(|r| r.strip_prefix('/')) {
            return rest.to_string();
        }
    }
    own.rsplit('/').next().unwrap_or(own).to_string()
}

/// Bit's settings for a module (`bit.name`, `bit.scope`, `bit.kind`, `bit.test`): its go.mod's comments.
pub fn bit_setting(dir: &Path, key: &str) -> Option<String> {
    read_go_mod(dir)?
        .bit
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty())
}

/// The module's Go files (relative to it, with their content) outside the directories the go command ignores and the
/// modules nested in it; `with_tests`: its `_test.go` files too.
pub fn go_files(dir: &Path, with_tests: bool) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = ignore::WalkBuilder::new(dir)
        .hidden(true)
        .filter_entry(|e| {
            !(e.depth() > 0
                && e.file_type().is_some_and(|t| t.is_dir())
                && (ignored_dir(&e.file_name().to_string_lossy())
                    || e.path().join(GO_MOD).is_file()))
        })
        .build()
        .flatten()
        .filter(|e| {
            e.file_type().is_some_and(|t| t.is_file())
                && e.path().extension().is_some_and(|x| x == "go")
        })
        .filter(|e| with_tests || !e.file_name().to_string_lossy().ends_with("_test.go"))
        .filter_map(|e| {
            let rel = e
                .path()
                .strip_prefix(dir)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            Some((rel, std::fs::read_to_string(e.path()).ok()?))
        })
        .collect();
    out.sort();
    out
}

/// The module's entry file: a Go file of its root package (`<last element>.go`, `doc.go` first), else the shallowest
/// one (a `cmd/x/main.go`); its go.mod when it has none.
pub fn main_file(dir: &Path) -> String {
    let files = go_files(dir, false);
    let module = read_go_mod(dir).and_then(|m| m.module).unwrap_or_default();
    let leaf = without_major(&module)
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    let root_files: Vec<&String> = files
        .iter()
        .map(|(r, _)| r)
        .filter(|r| !r.contains('/'))
        .collect();
    for preferred in [
        format!("{leaf}.go"),
        "doc.go".to_string(),
        "main.go".to_string(),
    ] {
        if let Some(f) = root_files.iter().find(|f| ***f == preferred) {
            return (*f).clone();
        }
    }
    if let Some(f) = root_files.first() {
        return (*f).clone();
    }
    files
        .iter()
        .map(|(r, _)| r)
        .min_by_key(|r| (r.matches('/').count(), (*r).clone()))
        .cloned()
        .unwrap_or_else(|| GO_MOD.into())
}

/// Go source without its comments (strings, raw strings and runes kept).
pub fn strip_comments(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b'"' | b'\'' => {
                out.push(c);
                i += 1;
                while i < b.len() && b[i] != c && b[i] != b'\n' {
                    if b[i] == b'\\' && i + 1 < b.len() {
                        out.push(b[i]);
                        i += 1;
                    }
                    out.push(b[i]);
                    i += 1;
                }
                if i < b.len() {
                    out.push(b[i]);
                    i += 1;
                }
            }
            b'`' => {
                out.push(c);
                i += 1;
                while i < b.len() && b[i] != b'`' {
                    out.push(b[i]);
                    i += 1;
                }
                if i < b.len() {
                    out.push(b[i]);
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    if b[i] == b'\n' {
                        out.push(b'\n');
                    }
                    i += 1;
                }
                i += 2;
                // (a comment between tokens separates them)
                out.push(b' ');
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// The package a Go file declares (`package money`).
pub fn package_clause(src: &str) -> Option<String> {
    strip_comments(src)
        .lines()
        .map(str::trim)
        .find_map(|l| {
            l.strip_prefix("package ")
                .map(|p| p.trim().trim_end_matches(';').to_string())
        })
        .filter(|p| !p.is_empty())
}

/// The import paths a Go file imports: `import "fmt"`, `import m "example.com/money"`, `import ( … )` blocks.
pub fn imported_paths(src: &str) -> Vec<String> {
    let code = strip_comments(src);
    let mut out = Vec::new();
    let mut in_block = false;
    for line in code.lines().map(str::trim) {
        if in_block {
            if line.starts_with(')') {
                in_block = false;
                continue;
            }
            out.extend(line.split(';').filter_map(last_quoted));
            continue;
        }
        if ["func ", "func(", "type ", "var ", "const "]
            .iter()
            .any(|k| line.starts_with(k))
        {
            break;
        }
        let Some(rest) = line.strip_prefix("import") else {
            continue;
        };
        let rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix('(') {
            in_block = true;
            let after = after.trim();
            if let Some(close) = after.find(')') {
                out.extend(after[..close].split(';').filter_map(last_quoted));
                in_block = false;
            } else {
                out.extend(after.split(';').filter_map(last_quoted));
            }
        } else if rest.len() < line.len() - "import".len()
            || rest.starts_with('"')
            || rest.starts_with('`')
        {
            out.extend(last_quoted(rest));
        }
    }
    out
}

/// The last `"…"` or `` `…` `` string in `s`.
fn last_quoted(s: &str) -> Option<String> {
    let s = s.trim();
    let q = s.chars().last().filter(|c| *c == '"' || *c == '`')?;
    let body = &s[..s.len() - 1];
    let start = body.rfind(q)?;
    Some(body[start + 1..].to_string()).filter(|p| !p.is_empty())
}

/// The import paths of the module's packages (each directory with a non-test Go file outside `package main`): what
/// other modules import of it.
pub fn packages(dir: &Path) -> Vec<String> {
    packages_in(dir, &go_files(dir, false))
}

/// [`packages`] of the module's non-test files, already read.
pub fn packages_in(dir: &Path, files: &[(String, String)]) -> Vec<String> {
    let Some(module) = read_go_mod(dir).and_then(|m| m.module) else {
        return Vec::new();
    };
    let mut out: Vec<String> = files
        .iter()
        .filter(|(_, src)| package_clause(src).is_some_and(|p| p != "main"))
        .map(|(rel, _)| match rel.rsplit_once('/') {
            Some((d, _)) => format!("{module}/{d}"),
            None => module.clone(),
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Whether the module has a `main` package (a command): at its root, or anywhere in it (`cmd/x`).
pub fn has_main(dir: &Path) -> Option<String> {
    main_dir(&go_files(dir, false))
}

/// The directory of the first main package among a module's non-test files (`.` at its root).
fn main_dir(files: &[(String, String)]) -> Option<String> {
    files
        .iter()
        .find(|(_, src)| package_clause(src).as_deref() == Some("main"))
        .map(|(rel, _)| {
            rel.rsplit_once('/')
                .map(|(d, _)| d.to_string())
                .unwrap_or_else(|| ".".into())
        })
}

/// The server frameworks that make a module with a main package a service.
pub const GO_SERVERS: &[&str] = &[
    "github.com/gin-gonic/gin",
    "github.com/labstack/echo",
    "github.com/gofiber/fiber",
    "github.com/go-chi/chi",
    "github.com/gorilla/mux",
    "google.golang.org/grpc",
    "connectrpc.com/connect",
    "github.com/grpc-ecosystem/grpc-gateway",
    "github.com/julienschmidt/httprouter",
    "github.com/valyala/fasthttp",
    "github.com/beego/beego",
    "github.com/go-kratos/kratos",
];

/// What makes the module a service or an app, if anything: (`service` | `app`, why). A server needs a main package
/// to run in: a library depending on a framework (middleware) isn't one.
pub fn kind_signal(dir: &Path) -> Option<(&'static str, String)> {
    kind_signal_in(dir, &go_files(dir, false))
}

/// [`kind_signal`] of the module's non-test files, already read.
pub fn kind_signal_in(dir: &Path, files: &[(String, String)]) -> Option<(&'static str, String)> {
    let main = main_dir(files)?;
    let m = read_go_mod(dir).unwrap_or_default();
    if let Some(r) = m.requires.iter().filter(|r| !r.indirect).find(|r| {
        GO_SERVERS
            .iter()
            .any(|s| without_major(&r.path) == *s || r.path.starts_with(&format!("{s}/")))
    }) {
        return Some((
            crate::units::SERVICE,
            format!("a main package, depends on {}", r.path),
        ));
    }
    let serves = files.iter().any(|(_, src)| {
        package_clause(src).as_deref() == Some("main")
            && (src.contains("ListenAndServe") || src.contains(".Serve("))
    });
    if serves {
        return Some((
            crate::units::SERVICE,
            "a main package serving HTTP (ListenAndServe)".into(),
        ));
    }
    Some((
        crate::units::APP,
        if main == "." {
            "a main package".to_string()
        } else {
            format!("a main package ({main})")
        },
    ))
}

// ---- versions --------------------------------------------------------------------------------------------------

/// The repository's git tags, read once per repository and process: (its top-level directory, the tags).
fn repo_tags(dir: &Path) -> Option<(PathBuf, std::sync::Arc<Vec<String>>)> {
    type Cache = HashMap<PathBuf, (PathBuf, std::sync::Arc<Vec<String>>)>;
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
    let key = crate::platform::Canonical::canonical(dir).unwrap_or_else(|_| dir.to_path_buf());
    if let Some(v) = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .get(&key)
    {
        return Some(v.clone());
    }
    let top = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let top = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim());
    let top = crate::platform::Canonical::canonical(top.as_path()).unwrap_or(top);
    let tags = Command::new("git")
        .arg("-C")
        .arg(&top)
        .args(["tag", "--list"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let tags: Vec<String> = String::from_utf8_lossy(&tags.stdout)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let v = (top, std::sync::Arc::new(tags));
    CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert(key, v.clone());
    Some(v)
}

/// The tag prefix of the module in `dir`: its directory in the repository, as Go names its releases (`libs/money/`;
/// the repository's root module: none).
pub fn tag_prefix(dir: &Path) -> Option<String> {
    let (top, _) = repo_tags(dir)?;
    let abs = crate::platform::Canonical::canonical(dir).ok()?;
    let rel = abs
        .strip_prefix(&top)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    Some(if rel.is_empty() {
        String::new()
    } else {
        format!("{rel}/")
    })
}

/// The newest release among `tags` for a module whose tags start with `prefix` (`libs/money/v1.2.0`): the highest
/// release, else the highest pre-release - of the major version its path says (`/v2`: 2.x), as Go picks it.
pub fn latest_tag(tags: &[String], prefix: &str, major: Option<u64>) -> Option<String> {
    let versions: Vec<crate::semver::Semver> = tags
        .iter()
        .filter_map(|t| t.strip_prefix(prefix)?.strip_prefix('v'))
        .filter(|v| !v.contains('/'))
        .filter_map(crate::semver::Semver::parse)
        .filter(|v| match major {
            Some(m) => v.major == m,
            None => v.major < 2,
        })
        .collect();
    let best = versions
        .iter()
        .filter(|v| v.pre.is_empty())
        .max()
        .or_else(|| versions.iter().max())?;
    Some(best.to_string())
}

/// The version of the module in `dir`: its newest release tag in the repository. None before its first release.
pub fn module_version(dir: &Path) -> Option<String> {
    let module = read_go_mod(dir)?.module?;
    let (_, tags) = repo_tags(dir)?;
    latest_tag(&tags, &tag_prefix(dir)?, path_major(&module))
}

/// The go command's version (`1.22.4`), once per process.
pub fn go_version() -> Option<String> {
    static V: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        let go = crate::platform::which("go")?;
        let out = Command::new(go)
            .args(["env", "GOVERSION"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        let v = String::from_utf8_lossy(&out.stdout)
            .trim()
            .trim_start_matches("go")
            .to_string();
        (!v.is_empty()).then_some(v)
    })
    .clone()
}

/// `1.22.4` > `1.22` > `1.9`: Go versions compared by their numbers.
fn go_version_key(v: &str) -> Vec<u64> {
    v.trim_start_matches("go")
        .split(['.', '-', 'r'])
        .map(|p| {
            p.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0)
        })
        .collect()
}

// ---- the go command --------------------------------------------------------------------------------------------

fn go(dir: &Path) -> Result<Command> {
    let program = crate::platform::which("go")
        .context("go isn't installed (install Go from https://go.dev/dl)")?;
    let mut cmd = Command::new(program);
    cmd.current_dir(dir).stdin(Stdio::null());
    Ok(cmd)
}

/// What the modules' dependencies are: their go.mod and go.sum files, and the workspace's go.work.
fn install_fingerprint(root: &Path, dirs: &[String]) -> String {
    let mut dirs = dirs.to_vec();
    dirs.sort();
    let mut buf = String::from("v1\n");
    let files = [root.join(GO_WORK), root.join("go.work.sum")]
        .into_iter()
        .chain(
            dirs.iter()
                .flat_map(|d| [root.join(d).join(GO_MOD), root.join(d).join("go.sum")]),
        );
    for f in files {
        if let Ok(s) = std::fs::read_to_string(&f) {
            buf.push_str(&f.to_string_lossy());
            buf.push('\n');
            buf.push_str(&s);
        }
    }
    crate::hash::sha1_hex(buf.as_bytes())
}

/// Download the modules' dependencies into Go's module cache - what their packages and tests import, as the go command
/// resolves it (`go list -deps -test ./...` in each: a require the go.work or a replace points at a workspace module
/// isn't fetched, as `go mod download` would) - skipped when their go.mod and go.sum files didn't change since the last
/// time (`stamp`).
pub fn install(root: &Path, dirs: &[String], stamp: &Path, force: bool) -> Result<Installed> {
    let fingerprint = install_fingerprint(root, dirs);
    if !force && std::fs::read_to_string(stamp).is_ok_and(|s| s.trim() == fingerprint) {
        return Ok(Installed::UpToDate);
    }
    let mut ok = true;
    for d in dirs {
        ok &= go(&root.join(d))?
            .args(["list", "-deps", "-test", "./..."])
            .stdout(Stdio::null())
            .status()
            .context("running go list")?
            .success();
    }
    if !ok {
        return Ok(Installed::Failed);
    }
    if let Some(d) = stamp.parent() {
        std::fs::create_dir_all(d)?;
    }
    let _ = std::fs::write(stamp, &fingerprint);
    Ok(Installed::Done)
}

/// Run, its output on the terminal (stderr: bitx's stdout stays its own): whether it succeeded.
fn run_shown(cmd: &mut Command, what: &str) -> Result<bool> {
    let out = cmd.output().with_context(|| format!("running {what}"))?;
    eprint!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(out.status.success())
}

/// Compile each module's packages (`go build ./...` in it): the modules that failed. A command's binary goes to a
/// directory of its own, thrown away (`go build` of a single main package writes it into the module otherwise).
pub fn compile(root: &Path, dirs: &[String]) -> Result<Vec<String>> {
    let scratch =
        std::env::temp_dir().join(format!("bitx-go-build-{}", uuid::Uuid::new_v4().simple()));
    let mut failed = Vec::new();
    for d in dirs {
        let mut cmd = go(&root.join(d))?;
        cmd.arg("build");
        // (`-o <dir>/` fails a module with no main package: nothing would be written for it anyway)
        if has_main(&root.join(d)).is_some() {
            std::fs::create_dir_all(&scratch)?;
            let mut o = scratch.to_string_lossy().to_string();
            o.push(std::path::MAIN_SEPARATOR);
            cmd.args(["-o", &o]);
        }
        if !run_shown(cmd.arg("./..."), "go build")? {
            failed.push(d.clone());
        }
    }
    let _ = std::fs::remove_dir_all(&scratch);
    Ok(failed)
}

/// Go's test files
pub const TEST_PATTERNS: &[&str] = &["**/*_test.go"];

/// Run each module's tests (`go test ./...` in it). `Ok(true)` when they all passed.
pub fn test(root: &Path, dirs: &[String]) -> Result<bool> {
    let mut ok = true;
    for d in dirs {
        let mut cmd = go(&root.join(d))?;
        cmd.args(["test", "./..."]);
        ok &= crate::test_runner::exec(&mut cmd)
            .context("running go test")?
            .success();
    }
    Ok(ok)
}

/// The workspace modules the module in `dir` (workspace-relative) requires, transitively, itself included: what an
/// isolated build of it needs beside it.
fn closure(root: &Path, dir: &str) -> Vec<String> {
    let by_path: HashMap<String, String> = declared_modules(root)
        .into_iter()
        .filter_map(|d| Some((read_go_mod(&root.join(&d))?.module?, d)))
        .collect();
    let mut out: Vec<String> = Vec::new();
    let mut todo = vec![crate::core_envs::normalize(dir)];
    while let Some(d) = todo.pop() {
        if out.contains(&d) {
            continue;
        }
        let m = read_go_mod(&root.join(&d)).unwrap_or_default();
        for r in &m.requires {
            if let Some(dep) = by_path.get(&r.path) {
                todo.push(dep.clone());
            }
        }
        for r in m.replaces.iter().filter(|r| r.local()) {
            todo.push(crate::core_envs::normalize(&format!("{d}/{}", r.to)));
        }
        out.push(d);
    }
    out
}

/// An isolated build: the module built with only the workspace modules it requires beside it (a go.work of its own,
/// in `out`), its commands' binaries (its main packages') written into `out/<name>`.
pub fn build(root: &Path, dir: &str, out: &Path, name: &str) -> Result<bool> {
    let modules = closure(root, dir);
    let go_line = modules
        .iter()
        .filter_map(|d| read_go_mod(&root.join(d))?.go)
        .chain(read_go_work(root).and_then(|w| w.go))
        .max_by_key(|v| go_version_key(v));
    let mut work = format!("go {}\n\nuse (\n", go_line.unwrap_or_else(|| "1.21".into()));
    for d in &modules {
        let abs = crate::platform::Canonical::canonical(root.join(d).as_path())
            .unwrap_or_else(|_| root.join(d));
        work.push_str(&format!(
            "\t\"{}\"\n",
            abs.to_string_lossy().replace('\\', "/")
        ));
    }
    work.push_str(")\n");
    let ws_dir = out.join(".go-workspace").join(name.replace('/', "-"));
    std::fs::create_dir_all(&ws_dir)?;
    let work_file = ws_dir.join(GO_WORK);
    std::fs::write(&work_file, work)?;
    let mut cmd = go(&root.join(dir))?;
    cmd.arg("build").env("GOWORK", &work_file);
    // (`-o <dir>/` fails a module with no main package: nothing to write)
    if has_main(&root.join(dir)).is_some() {
        let bin = out.join(name);
        std::fs::create_dir_all(&bin)?;
        let mut o = bin.to_string_lossy().to_string();
        o.push(std::path::MAIN_SEPARATOR);
        cmd.args(["-o", &o]);
    }
    run_shown(cmd.arg("./..."), "go build")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_go_mod_reads_its_module_requires_and_replaces() {
        let src = "// bit.kind = service\n// bit.name: finance/money\nmodule github.com/acme/shop/billing // the billing service\n\ngo 1.22\n\nrequire github.com/acme/shop/money v0.3.1\n\nrequire (\n\tgithub.com/gin-gonic/gin v1.10.0\n\t\"golang.org/x/text\" v0.14.0 // indirect\n)\n\nreplace github.com/acme/shop/money => ../money\nreplace (\n\texample.com/old v1.0.0 => example.com/new v1.1.0\n)\n";
        let m = parse_go_mod(src);
        assert_eq!(m.module.as_deref(), Some("github.com/acme/shop/billing"));
        assert_eq!(m.go.as_deref(), Some("1.22"));
        let paths: Vec<(&str, &str, bool)> = m
            .requires
            .iter()
            .map(|r| (r.path.as_str(), r.version.as_str(), r.indirect))
            .collect();
        assert_eq!(
            paths,
            vec![
                ("github.com/acme/shop/money", "v0.3.1", false),
                ("github.com/gin-gonic/gin", "v1.10.0", false),
                ("golang.org/x/text", "v0.14.0", true)
            ]
        );
        let money = &m.requires[0];
        assert_eq!(&src[money.span.0..money.span.1], "v0.3.1");
        assert_eq!(m.replaces.len(), 2);
        assert!(m.replaces[0].local() && m.replaces[0].to == "../money");
        assert!(!m.replaces[1].local() && m.replaces[1].to_version.as_deref() == Some("v1.1.0"));
        assert_eq!(
            m.bit,
            vec![
                ("kind".to_string(), "service".to_string()),
                ("name".to_string(), "finance/money".to_string())
            ]
        );
    }

    #[test]
    fn a_go_work_lists_its_modules() {
        let w = parse_go_work("go 1.23.0\n\nuse (\n\t.\n\t./libs/money // money\n\t./services/billing\n)\nuse ./tools\n");
        assert_eq!(w.go.as_deref(), Some("1.23.0"));
        assert_eq!(
            w.uses,
            vec![".", "./libs/money", "./services/billing", "./tools"]
        );
    }

    #[test]
    fn module_paths_major_versions_and_names() {
        assert_eq!(without_major("example.com/money/v2"), "example.com/money");
        assert_eq!(
            without_major("example.com/money/v1"),
            "example.com/money/v1"
        );
        assert_eq!(without_major("gopkg.in/yaml.v3"), "gopkg.in/yaml.v3");
        assert_eq!(path_major("example.com/money/v3"), Some(3));
        assert_eq!(path_major("example.com/money"), None);
        let tags: Vec<String> = [
            "v0.9.0",
            "v1.0.0",
            "v1.2.0-rc.1",
            "libs/money/v0.1.0",
            "libs/money/v0.2.0",
            "libs/money/v2.0.0",
            "libs/moneyx/v9.0.0",
            "libs/money/v0.3.0-beta",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(latest_tag(&tags, "", None).as_deref(), Some("1.0.0"));
        assert_eq!(
            latest_tag(&tags, "libs/money/", None).as_deref(),
            Some("0.2.0")
        );
        assert_eq!(
            latest_tag(&tags, "libs/money/", Some(2)).as_deref(),
            Some("2.0.0")
        );
        assert_eq!(latest_tag(&tags, "libs/tax/", None), None);
    }

    #[test]
    fn imports_and_package_clauses_are_read() {
        let src = "// Copyright\n/* package fake */\n//go:build linux\n\npackage billing\n\nimport \"fmt\"\nimport m \"github.com/acme/shop/money\"\n\nimport (\n\t\"strings\" // why\n\t_ \"embed\"\n\tfx \"github.com/acme/shop/money/fx\"\n\t/* \"commented/out\" */\n)\n\nimport `raw/path`\n\nfunc F() { _ = \"import \\\"not/this\\\"\" }\n";
        assert_eq!(package_clause(src).as_deref(), Some("billing"));
        assert_eq!(
            imported_paths(src),
            vec![
                "fmt",
                "github.com/acme/shop/money",
                "strings",
                "embed",
                "github.com/acme/shop/money/fx",
                "raw/path"
            ]
        );
        assert_eq!(
            imported_paths("package x\nimport (\"a\"; \"b\")\n"),
            vec!["a", "b"]
        );
    }

    #[test]
    fn modules_are_found_from_go_work_or_nested_go_mods() {
        let d = std::env::temp_dir().join(format!("bitx-go-{}", uuid::Uuid::new_v4().simple()));
        let w = |rel: &str, src: &str| {
            let p = d.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        };
        w("go.mod", "module github.com/acme/shop\n\ngo 1.22\n");
        w(
            "libs/money/go.mod",
            "module github.com/acme/shop/libs/money/v2\n\ngo 1.22\n",
        );
        w("libs/money/money.go", "package money\n");
        w("libs/money/fx/fx.go", "package fx\n");
        w("libs/money/fx/fx_test.go", "package fx\n");
        w("libs/money/cmd/tool/main.go", "package main\n");
        w("libs/money/testdata/go.mod", "module fixture\n");
        w("vendor/x/go.mod", "module x\n");
        w("_old/go.mod", "module old\n");
        assert_eq!(declared_modules(&d), vec![".", "libs/money"]);
        assert_eq!(
            module_name(&d, "github.com/acme/shop/libs/money/v2"),
            "libs/money"
        );
        assert_eq!(module_name(&d, "example.com/tax"), "tax");
        let money = d.join("libs/money");
        assert_eq!(main_file(&money), "money.go");
        assert_eq!(
            packages(&money),
            vec![
                "github.com/acme/shop/libs/money/v2",
                "github.com/acme/shop/libs/money/v2/fx"
            ]
        );
        assert_eq!(
            has_main(&money).as_deref(),
            Some("libs/money/cmd/tool").map(|_| "cmd/tool")
        );
        // the root module's files aren't the nested module's
        assert!(go_files(&d, true).is_empty());
        w("go.work", "go 1.22\n\nuse ./libs/money\n");
        assert_eq!(declared_modules(&d), vec!["libs/money"]);
        std::fs::remove_dir_all(&d).ok();
    }
}
