//! Java (and Kotlin) modules as components: until a Java env exists, their install, build and tests are the
//! workspace's own build tool's - Maven (`pom.xml` `<modules>`) or Gradle (`settings.gradle(.kts)` `include`),
//! through the repo's wrapper (`./mvnw`, `./gradlew`) when it has one. A module is a directory with its own build
//! file; a Maven parent (`<packaging>pom</packaging>`) or a Gradle root that includes others is the workspace, not
//! a component. Bit's own settings for a module: Maven `<properties>` `bit.name` / `bit.scope` / `bit.kind`,
//! Gradle `gradle.properties` (same keys).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};

use crate::toolchain::Installed;

pub const POM: &str = "pom.xml";
const GRADLE_BUILD: &[&str] = &["build.gradle.kts", "build.gradle"];
const GRADLE_SETTINGS: &[&str] = &["settings.gradle.kts", "settings.gradle"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildTool {
    Maven,
    Gradle,
}

// ---- pom.xml ---------------------------------------------------------------------------------------------------

/// A text value of a pom.xml and its byte span (to edit it in place).
#[derive(Debug, Clone, PartialEq)]
pub struct Spanned {
    pub value: String,
    pub span: (usize, usize),
}

#[derive(Debug, Clone, Default)]
pub struct Pom {
    pub group_id: Option<String>,
    pub artifact_id: Option<String>,
    /// the project's own `<version>` (None: inherited from its parent)
    pub version: Option<Spanned>,
    /// its `<parent>`'s version: its own when it declares none
    pub parent_version: Option<String>,
    /// its `<parent>`'s groupId and artifactId, and its version's span
    pub parent_group_id: Option<String>,
    pub parent_artifact_id: Option<String>,
    pub parent_version_span: Option<Spanned>,
    pub packaging: String,
    /// the project's own `<name>` and `<description>` (not its parent's)
    pub name: Option<String>,
    pub description: Option<String>,
    pub modules: Vec<String>,
    /// `<properties>`: name → value
    pub properties: Vec<(String, String)>,
    /// the project's `<dependency>`s and its dependencyManagement's (not a plugin's, nor one inside a plugin's
    /// configuration): artifactId, its literal `<version>` if any
    pub dependencies: Vec<(String, Option<Spanned>)>,
    /// what the module depends on (its own `<dependencies>`, not dependencyManagement): artifactId, whether only its
    /// tests do (`<scope>test</scope>`)
    pub depends_on: Vec<(String, bool)>,
    /// the build plugins' artifactIds
    pub plugins: Vec<String>,
}

fn child<'a, 'i>(n: roxmltree::Node<'a, 'i>, name: &str) -> Option<roxmltree::Node<'a, 'i>> {
    n.children().find(|c| c.is_element() && c.tag_name().name() == name)
}

fn text_of(n: Option<roxmltree::Node>) -> Option<String> {
    n.and_then(|n| n.text()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// The span of an element's text (its first text node), trimmed.
fn spanned(n: Option<roxmltree::Node>, src: &str) -> Option<Spanned> {
    let t = n?.first_child().filter(|c| c.is_text())?;
    let r = t.range();
    let raw = &src[r.clone()];
    let lead = raw.len() - raw.trim_start().len();
    let value = raw.trim();
    (!value.is_empty()).then(|| Spanned { value: value.to_string(), span: (r.start + lead, r.start + lead + value.len()) })
}

/// The `<dependency>` elements of a node's `<dependencies>`.
fn deps_of<'a, 'i>(n: Option<roxmltree::Node<'a, 'i>>) -> Vec<roxmltree::Node<'a, 'i>> {
    n.and_then(|n| child(n, "dependencies")).map(|ds| ds.children().filter(|c| c.is_element() && c.tag_name().name() == "dependency").collect()).unwrap_or_default()
}

pub fn parse_pom(src: &str) -> Option<Pom> {
    let doc = roxmltree::Document::parse(src).ok()?;
    let project = doc.root_element();
    if project.tag_name().name() != "project" {
        return None;
    }
    let mut pom = Pom {
        group_id: text_of(child(project, "groupId")).or_else(|| text_of(child(project, "parent").and_then(|p| child(p, "groupId")))),
        artifact_id: text_of(child(project, "artifactId")),
        version: spanned(child(project, "version"), src),
        parent_version: text_of(child(project, "parent").and_then(|p| child(p, "version"))),
        parent_group_id: text_of(child(project, "parent").and_then(|p| child(p, "groupId"))),
        parent_artifact_id: text_of(child(project, "parent").and_then(|p| child(p, "artifactId"))),
        parent_version_span: spanned(child(project, "parent").and_then(|p| child(p, "version")), src),
        packaging: text_of(child(project, "packaging")).unwrap_or_else(|| "jar".into()),
        name: text_of(child(project, "name")),
        description: text_of(child(project, "description")),
        ..Default::default()
    };
    if let Some(m) = child(project, "modules") {
        pom.modules = m.children().filter(|c| c.is_element() && c.tag_name().name() == "module").filter_map(|c| text_of(Some(c))).collect();
    }
    if let Some(p) = child(project, "properties") {
        pom.properties = p.children().filter(|c| c.is_element()).map(|c| (c.tag_name().name().to_string(), text_of(Some(c)).unwrap_or_default())).collect();
    }
    let own = deps_of(Some(project));
    let managed = deps_of(child(project, "dependencyManagement"));
    for d in own.iter().chain(managed.iter()) {
        if let Some(a) = text_of(child(*d, "artifactId")) {
            pom.dependencies.push((a, spanned(child(*d, "version"), src).filter(|v| !v.value.contains("${"))));
        }
    }
    for d in &own {
        if let Some(a) = text_of(child(*d, "artifactId")) {
            pom.depends_on.push((a, text_of(child(*d, "scope")).as_deref() == Some("test")));
        }
    }
    pom.plugins = project.descendants().filter(|d| d.is_element() && d.tag_name().name() == "plugin").filter_map(|p| text_of(child(p, "artifactId"))).collect();
    Some(pom)
}

/// A pom's dependencies with a literal `<version>` - its own and its dependencyManagement's, not a plugin's - by their
/// coordinates: (groupId - the pom's own for `${project.groupId}` -, artifactId, the version and its span).
pub fn pom_dependency_versions(src: &str) -> Vec<(String, String, Spanned)> {
    let Ok(doc) = roxmltree::Document::parse(src) else { return Vec::new() };
    let project = doc.root_element();
    let own_group = text_of(child(project, "groupId")).or_else(|| text_of(child(project, "parent").and_then(|p| child(p, "groupId")))).unwrap_or_default();
    deps_of(Some(project))
        .into_iter()
        .chain(deps_of(child(project, "dependencyManagement")))
        .filter_map(|d| {
            let g = text_of(child(d, "groupId")).map(|g| if matches!(g.as_str(), "${project.groupId}" | "${groupId}") { own_group.clone() } else { g }).unwrap_or_default();
            let v = spanned(child(d, "version"), src).filter(|v| !v.value.contains("${"))?;
            Some((g, text_of(child(d, "artifactId"))?, v))
        })
        .collect()
}

pub fn read_pom(dir: &Path) -> Option<Pom> {
    parse_pom(&std::fs::read_to_string(dir.join(POM)).ok()?)
}

// ---- Gradle ----------------------------------------------------------------------------------------------------

pub fn gradle_build_file(dir: &Path) -> Option<PathBuf> {
    GRADLE_BUILD.iter().map(|f| dir.join(f)).find(|p| p.is_file())
}

fn gradle_settings(dir: &Path) -> Option<String> {
    GRADLE_SETTINGS.iter().find_map(|f| std::fs::read_to_string(dir.join(f)).ok())
}

/// The projects a settings.gradle(.kts) includes, as directories: `include("app", ":libs:money")` → `app`,
/// `libs/money` (the default project directories, or the `projectDir` the settings give them). An `include` inside
/// an `if` / `else` block depends on the build's environment and isn't counted (`components` globs add them).
pub fn gradle_includes(settings: &str) -> Vec<String> {
    gradle_projects(settings).into_iter().map(|p| p.dir).collect()
}

/// A project a Gradle build includes: its path (`libs/money` for `:libs:money`, after the settings rename it) and
/// its directory.
#[derive(Debug, Clone, PartialEq)]
pub struct GradleProject {
    pub path: String,
    pub dir: String,
}

/// The projects the settings include, with `project(":x").name = "y"` renames and `project(":x").projectDir =
/// file("dir")` directories applied.
pub fn gradle_projects(settings: &str) -> Vec<GradleProject> {
    let code = unconditional(&strip_comments(settings));
    let mut out: Vec<GradleProject> = Vec::new();
    let mut rest = code.as_str();
    while let Some(i) = rest.find("include") {
        let before_ok = i == 0 || !rest[..i].chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.');
        let after = &rest[i + "include".len()..];
        rest = after;
        let after_ok = after.starts_with(['(', ' ', '\t']);
        if !before_ok || !after_ok {
            continue;
        }
        // the arguments: to the closing paren, else the end of the line - and the next ones while a line ends with
        // a comma (Groovy's `include 'a',\n    'b'`)
        let args = match after.trim_start().strip_prefix('(') {
            Some(a) => a[..a.find(')').unwrap_or(a.len())].to_string(),
            None => {
                let mut lines = Vec::new();
                for l in after.lines() {
                    lines.push(l);
                    if !l.trim_end().ends_with(',') {
                        break;
                    }
                }
                lines.join("\n")
            }
        };
        for p in quoted(&args) {
            let p = p.trim_start_matches(':').replace(':', "/");
            if !p.is_empty() && !out.iter().any(|x| x.path == p) {
                out.push(GradleProject { dir: p.clone(), path: p });
            }
        }
    }
    // `project(":x").projectDir = file("dir")` / `new File(...)`, then `project(":x").name = "y"`
    for (target, prop, value) in project_assignments(&code) {
        let Some(proj) = out.iter_mut().find(|x| x.path == target) else { continue };
        match prop.as_str() {
            "projectDir" => {
                if let Some(d) = quoted(&value).into_iter().next() {
                    proj.dir = normalize(&d);
                }
            }
            "name" => {
                if let Some(n) = quoted(&value).into_iter().next() {
                    proj.path = match proj.path.rsplit_once('/') {
                        Some((parent, _)) => format!("{parent}/{n}"),
                        None => n,
                    };
                }
            }
            _ => {}
        }
    }
    out
}

/// Gradle source without `//` and `/* */` comments (a `//` inside a string, like a URL, stays).
fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let b = src.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            out.push(c as char);
            if c == b'\\' && i + 1 < b.len() {
                out.push(b[i + 1] as char);
                i += 2;
                continue;
            }
            if c == q || c == b'\n' {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                if b[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i += 2;
            continue;
        }
        if c == b'"' || c == b'\'' {
            quote = Some(c);
        }
        out.push(c as char);
        i += 1;
    }
    out
}

/// The source with the bodies of `if (…) { … }` and `else { … }` blocks blanked out.
fn unconditional(code: &str) -> String {
    let b = code.as_bytes();
    let mut out = code.as_bytes().to_vec();
    // each open brace: whether its block is conditional
    let mut stack: Vec<bool> = Vec::new();
    for i in 0..b.len() {
        match b[i] {
            b'{' => {
                let head = &code[..i];
                let conditional = stack.last().copied().unwrap_or(false) || block_is_conditional(head);
                stack.push(conditional);
            }
            b'}' => {
                stack.pop();
            }
            c if stack.last().copied().unwrap_or(false) && c != b'\n' => out[i] = b' ',
            _ => {}
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| code.to_string())
}

/// Whether the block opening after `head` belongs to an `if (…)` or an `else`.
fn block_is_conditional(head: &str) -> bool {
    let h = head.trim_end();
    if h.ends_with("else") {
        return true;
    }
    // `if (…)`: back over the balanced parentheses, then the keyword
    let Some(stripped) = h.strip_suffix(')') else { return false };
    let mut depth = 1;
    let mut start = None;
    for (i, c) in stripped.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' => {
                depth -= 1;
                if depth == 0 {
                    start = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(start) = start else { return false };
    let before = stripped[..start].trim_end();
    before.ends_with("if") && !before[..before.len() - 2].chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// The `{ … }` blocks of Gradle source: (open, close, the header before the brace - from the statement's start).
fn gradle_blocks(src: &str) -> Vec<(usize, usize, String)> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut quote: Option<u8> = None;
    for i in 0..b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == q && (i == 0 || b[i - 1] != b'\\') {
                quote = None;
            }
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'{' => {
                let start = src[..i].rfind(['\n', ';', '{', '}']).map(|j| j + 1).unwrap_or(0);
                stack.push((i, src[start..i].trim().to_string()));
            }
            b'}' => {
                if let Some((open, header)) = stack.pop() {
                    out.push((open, i, header));
                }
            }
            _ => {}
        }
    }
    out
}

/// The quoted strings in `s`.
fn quoted(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut s = s;
    while let Some(q) = s.find(['"', '\'']) {
        let quote = s.as_bytes()[q] as char;
        let Some(len) = s[q + 1..].find(quote) else { break };
        out.push(s[q + 1..q + 1 + len].to_string());
        s = &s[q + len + 2..];
    }
    out
}

/// `project(":x").<prop> = <value>` assignments: (`x` as a path, prop, the value to the end of the line).
fn project_assignments(code: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for line in code.lines() {
        let mut rest = line;
        while let Some(i) = rest.find("project(") {
            let after = &rest[i + "project(".len()..];
            rest = after;
            let Some(close) = after.find(')') else { break };
            let Some(target) = quoted(&after[..close]).into_iter().next() else { continue };
            let tail = after[close + 1..].trim_start();
            let Some(tail) = tail.strip_prefix('.') else { continue };
            let prop: String = tail.chars().take_while(|c| c.is_alphanumeric()).collect();
            let Some(value) = tail[prop.len()..].trim_start().strip_prefix('=') else { continue };
            out.push((target.trim_start_matches(':').replace(':', "/"), prop, value.trim().to_string()));
        }
    }
    out
}

/// The projects a Gradle build file depends on, as directories: `project(":libs:money")` → `libs/money`, and the
/// type-safe `projects.libs.money` (its accessors are the project names, camel-cased: matched loosely), through the
/// settings' renames and project directories. A project the root build configures (`project(':clients') { … }`,
/// Kafka's) depends on what that block names too.
pub fn gradle_project_refs(dir: &Path) -> Vec<(String, bool)> {
    let own = gradle_build_file(dir).and_then(|p| std::fs::read_to_string(p).ok()).map(|s| strip_comments(&s));
    let settings_dir = std::iter::successors(Some(dir), |d| d.parent()).find(|d| gradle_settings(d).is_some());
    let projects = settings_dir.and_then(gradle_settings).map(|s| gradle_projects(&s)).unwrap_or_default();
    let mut out: Vec<(String, bool)> = Vec::new();
    if let Some(src) = &own {
        project_refs_in(src, &projects, &mut out);
    }
    // the block the root build file configures this project in
    if let Some(root) = settings_dir.filter(|r| !same_path(r, dir)) {
        let rel = dir.strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        let path = projects.iter().find(|p| p.dir == rel).map(|p| p.path.clone()).unwrap_or(rel);
        if let Some(root_src) = gradle_build_file(root).and_then(|p| std::fs::read_to_string(p).ok()).map(|s| strip_comments(&s)) {
            for block in project_blocks(&root_src, &path) {
                project_refs_in(block, &projects, &mut out);
            }
        }
    }
    out
}

/// Every project a Gradle build file names, as directories - `project(":x")` wherever it is (a dependency, a
/// `project(":x") { … }` block, a task's `from(project(":x"))`) and `projects.x` accessors: what Gradle must find in the
/// settings to configure that script.
pub fn gradle_projects_named(dir: &Path) -> Vec<String> {
    let Some(src) = gradle_build_file(dir).and_then(|p| std::fs::read_to_string(p).ok()).map(|s| strip_comments(&s)) else { return Vec::new() };
    let settings_dir = std::iter::successors(Some(dir), |d| d.parent()).find(|d| gradle_settings(d).is_some());
    let projects = settings_dir.and_then(gradle_settings).map(|s| gradle_projects(&s)).unwrap_or_default();
    let dir_of = |path: &str| projects.iter().find(|p| p.path == path).map(|p| p.dir.clone()).unwrap_or_else(|| path.to_string());
    let mut out: Vec<String> = Vec::new();
    // `project(":x")`, `project(path: ":x")` / `project(path = ":x")`, `findProject(":x")`, `evaluationDependsOn(":x")`
    for call in ["project(", "findProject(", "evaluationDependsOn("] {
        let mut at = 0;
        while let Some(i) = src[at..].find(call) {
            at += i + call.len();
            let mut after = src[at..].trim_start();
            if let Some(r) = after.strip_prefix("path") {
                let r = r.trim_start();
                after = r.strip_prefix(':').or_else(|| r.strip_prefix('=')).map(str::trim_start).unwrap_or(after);
            }
            let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { continue };
            let Some(end) = after[1..].find(quote) else { continue };
            let d = dir_of(&after[1..1 + end].trim_start_matches(':').replace(':', "/"));
            if !d.is_empty() && !out.contains(&d) {
                out.push(d);
            }
        }
    }
    let key = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase();
    let mut at = 0;
    while let Some(i) = src[at..].find("projects.") {
        at += i + "projects.".len();
        let path: String = src[at..].chars().take_while(|c| c.is_alphanumeric() || *c == '.' || *c == '_').collect();
        let wanted: Vec<String> = path.split('.').map(key).collect();
        if let Some(p) = projects.iter().find(|p| p.path.split('/').map(key).collect::<Vec<_>>() == wanted) {
            if !out.contains(&p.dir) {
                out.push(p.dir.clone());
            }
        }
    }
    out
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || std::fs::canonicalize(a).ok() == std::fs::canonicalize(b).ok()
}

/// The bodies of `project(':<path>') { … }` blocks in a build file (`path` as `libs/money`).
fn project_blocks<'a>(src: &'a str, path: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(i) = src[at..].find("project(") {
        let start = at + i + "project(".len();
        at = start;
        let Some(close) = src[start..].find(')') else { break };
        let Some(target) = quoted(&src[start..start + close]).into_iter().next() else { continue };
        if target.trim_start_matches(':').replace(':', "/") != path {
            continue;
        }
        let after = &src[start + close + 1..];
        let Some(body) = after.trim_start().strip_prefix('{') else { continue };
        let body_start = src.len() - body.len();
        let mut depth = 1;
        let mut end = None;
        for (j, c) in body.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(j);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end.unwrap_or(body.len());
        out.push(&src[body_start..body_start + end]);
        at = body_start + end;
    }
    out
}

/// Whether the Gradle project in `dir` depends on a published artifact of the build's own group (Kafka's upgrade
/// tests on `org.apache.kafka:kafka-streams:2.2.0`): the classes it imports from the workspace's packages come from
/// that release, not the workspace's modules. Coordinates written out (`"g:a:v"`) or through a catalog alias
/// (`libs.kafkaStreams_22`, defined in gradle/libs.versions.toml or a Groovy map under gradle/).
pub fn uses_own_published_artifact(dir: &Path) -> bool {
    let Some(root) = std::iter::successors(Some(dir), |d| d.parent()).find(|d| gradle_settings(d).is_some()) else { return false };
    let Some(group) = gradle_group(root) else { return false };
    let mut srcs: Vec<String> = gradle_build_file(dir).and_then(|p| std::fs::read_to_string(p).ok()).map(|s| strip_comments(&s)).into_iter().collect();
    if !same_path(root, dir) {
        let rel = dir.strip_prefix(root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        let projects = gradle_settings(root).map(|s| gradle_projects(&s)).unwrap_or_default();
        let path = projects.iter().find(|p| p.dir == rel).map(|p| p.path.clone()).unwrap_or(rel);
        if let Some(root_src) = gradle_build_file(root).and_then(|p| std::fs::read_to_string(p).ok()).map(|s| strip_comments(&s)) {
            srcs.extend(project_blocks(&root_src, &path).into_iter().map(String::from));
        }
    }
    let prefix = format!("{group}:");
    let catalogs: Vec<String> = std::fs::read_dir(root.join("gradle"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "toml" || x == "gradle" || x == "kts"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .collect();
    let alias_coordinate = |alias: &str| -> bool {
        // `kafkaStreams_22: "g:a:$v"`, `kafka-streams-22 = "g:a:v"`, `x = { module = "g:a" }`, `{ group = "g", … }`
        let key = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase();
        let wanted = key(alias);
        catalogs.iter().flat_map(|c| c.lines()).any(|l| {
            let t = l.trim_start();
            let name: String = t.chars().take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.')).collect();
            !name.is_empty() && key(&name) == wanted && (t.contains(&format!("\"{prefix}")) || t.contains(&format!("'{prefix}")) || t.contains(&format!("group = \"{group}\"")))
        })
    };
    srcs.iter().any(|src| {
        gradle_blocks(src).iter().filter(|(_, _, h)| h.ends_with("dependencies")).any(|(open, close, _)| {
            let body = &src[open + 1..*close];
            body.contains(&format!("\"{prefix}")) || body.contains(&format!("'{prefix}")) || {
                let mut found = false;
                let mut at = 0;
                while let Some(i) = body[at..].find("libs.") {
                    let start = at + i + "libs.".len();
                    at = start;
                    let alias: String = body[start..].chars().take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '.')).collect();
                    if alias_coordinate(&alias) {
                        found = true;
                        break;
                    }
                }
                found
            }
        })
    })
}

/// The build's group: gradle.properties' `group=`, else the root build file's `group = "…"` (a dotted one: not a
/// task's group).
fn gradle_group(root: &Path) -> Option<String> {
    properties_file(root).into_iter().find(|(k, _)| k == "group").map(|(_, v)| v).filter(|v| !v.is_empty()).or_else(|| {
        let src = gradle_build_file(root).and_then(|p| std::fs::read_to_string(p).ok())?;
        src.lines().filter_map(|l| l.trim_start().strip_prefix("group")).filter_map(|r| quoted(r).into_iter().next()).find(|g| g.contains('.'))
    })
}

/// The project references in Gradle source's `dependencies { … }` blocks (not a task's `from(project(':x').jar)`),
/// as directories, added to `out` with whether only tests use them: a `test…` / `…Test…` configuration
/// (`testImplementation`, `androidTestImplementation`, `testFixturesApi`) or source set (Kotlin's `jvmTest { … }`).
fn project_refs_in(src: &str, projects: &[GradleProject], out: &mut Vec<(String, bool)>) {
    let dir_of = |path: &str| projects.iter().find(|p| p.path == path).map(|p| p.dir.clone()).unwrap_or_else(|| path.to_string());
    let blocks = gradle_blocks(src);
    let mut add = |dir: String, at: usize| {
        if dir.is_empty() {
            return;
        }
        let enclosing: Vec<&str> = blocks.iter().filter(|(open, close, _)| *open < at && at < *close).map(|(_, _, h)| h.as_str()).collect();
        if !enclosing.iter().any(|h| h.rsplit(|c: char| !(c.is_alphanumeric() || c == '_')).find(|w| !w.is_empty()) == Some("dependencies")) {
            return;
        }
        let line_start = src[..at].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let config: String = src[line_start..at].trim_start().chars().take_while(|c| c.is_alphanumeric()).collect();
        // (a `project(':x') { … }` block's own header names the project, not a source set)
        let dev = std::iter::once(config.as_str()).chain(enclosing.iter().copied().filter(|h| !h.trim_start().starts_with("project("))).any(|h| h.to_ascii_lowercase().contains("test"));
        match out.iter_mut().find(|(d, _)| *d == dir) {
            Some(e) => e.1 &= dev,
            None => out.push((dir, dev)),
        }
    };
    let mut at = 0;
    while let Some(i) = src[at..].find("project(") {
        let ref_at = at + i;
        at = ref_at + "project(".len();
        let after = src[at..].trim_start();
        let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else { continue };
        let Some(end) = after[1..].find(quote) else { continue };
        add(dir_of(&after[1..1 + end].trim_start_matches(':').replace(':', "/")), ref_at);
    }
    // `projects.libs.money` (Gradle's type-safe project accessors): resolved against the settings' projects
    let key = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_ascii_lowercase();
    let mut at = 0;
    while let Some(i) = src[at..].find("projects.") {
        let ref_at = at + i;
        at = ref_at + "projects.".len();
        let path: String = src[at..].chars().take_while(|c| c.is_alphanumeric() || *c == '.' || *c == '_').collect();
        let wanted: Vec<String> = path.split('.').map(key).collect();
        if let Some(p) = projects.iter().find(|p| p.path.split('/').map(key).collect::<Vec<_>>() == wanted) {
            add(p.dir.clone(), ref_at);
        }
    }
}

/// The package a Java or Kotlin file declares (`package com.acme.money;`).
pub fn declared_package(src: &str) -> Option<String> {
    src.lines().map(str::trim).find_map(|l| l.strip_prefix("package ")).map(|p| p.trim_end_matches(';').trim().to_string()).filter(|p| !p.is_empty())
}

/// What a Java or Kotlin file imports: `import com.acme.money.Money;`, `import static a.B.c;` (→ `a.B.c`),
/// `import com.acme.money.*`.
pub fn imported_names(src: &str) -> Vec<String> {
    src.lines()
        .map(str::trim)
        .filter_map(|l| l.strip_prefix("import "))
        .map(|rest| rest.trim_start_matches("static ").split(" as ").next().unwrap_or("").trim_end_matches(';').trim().to_string())
        .filter(|n| !n.is_empty())
        .collect()
}

/// `rootProject.name = "x"` in a settings file
fn gradle_root_name(settings: &str) -> Option<String> {
    let line = settings.lines().find(|l| l.trim_start().starts_with("rootProject.name"))?;
    let q = line.find(['"', '\''])?;
    let quote = line.as_bytes()[q] as char;
    let end = line[q + 1..].find(quote)?;
    Some(line[q + 1..q + 1 + end].to_string())
}

/// `key=value` lines of a gradle.properties
fn properties_file(dir: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(dir.join("gradle.properties"))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
        .collect()
}

/// A top-level `version = "1.2.0"` (or `version '1.2.0'`) in a Gradle build file: the version and its span.
pub fn gradle_version(src: &str) -> Option<Spanned> {
    let mut off = 0;
    for line in src.split_inclusive('\n') {
        let at = off;
        off += line.len();
        let Some(rest) = line.strip_prefix("version") else { continue };
        if !rest.starts_with([' ', '=', '\t']) {
            continue;
        }
        let q = rest.find(['"', '\''])?;
        let quote = rest.as_bytes()[q] as char;
        let end = rest[q + 1..].find(quote)?;
        let start = at + "version".len() + q + 1;
        return Some(Spanned { value: rest[q + 1..q + 1 + end].to_string(), span: (start, start + end) });
    }
    None
}

/// The version a Gradle root build file sets for every project: `version = "1.15.2"` in an `allprojects { }` or
/// `subprojects { }` block (moshi's), not in a nested block of it.
pub fn gradle_shared_version(src: &str) -> Option<String> {
    let mut depth = 0usize;
    // the depth the current allprojects/subprojects block's body is at
    let mut shared: Option<usize> = None;
    for line in src.lines() {
        let t = line.trim();
        if shared.is_none() && depth == 0 && ["allprojects", "subprojects"].iter().any(|b| t.strip_prefix(b).is_some_and(|r| r.trim_start().starts_with('{'))) {
            shared = Some(1);
            // (a one-line block, `allprojects { version = "1.0" }`: the statements after its brace)
            let body = t.split_once('{').map(|(_, b)| b).unwrap_or_default();
            let body = body.split('}').next().unwrap_or_default();
            if let Some(v) = body.split(';').find_map(|st| gradle_version(st.trim())) {
                return Some(v.value);
            }
        } else if shared == Some(depth) {
            if let Some(v) = gradle_version(t) {
                return Some(v.value);
            }
        }
        for c in t.chars() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth = depth.saturating_sub(1);
                    if shared.is_some_and(|s| depth < s) {
                        shared = None;
                    }
                }
                _ => {}
            }
        }
    }
    None
}

// ---- modules ---------------------------------------------------------------------------------------------------

/// The workspace's build tool: its root's build file.
pub fn root_tool(root: &Path) -> Option<BuildTool> {
    if root.join(POM).is_file() {
        Some(BuildTool::Maven)
    } else if gradle_settings(root).is_some() || gradle_build_file(root).is_some() {
        Some(BuildTool::Gradle)
    } else {
        None
    }
}

/// `dir` holds a module: its own build file (not a Maven parent, not a Gradle root including others), or a Gradle
/// build includes it - a project the root build file configures (`project(':clients') { … }`) has none of its own.
pub fn is_module(dir: &Path) -> bool {
    if let Some(pom) = read_pom(dir) {
        return pom.packaging != "pom";
    }
    if gradle_build_file(dir).is_some() {
        return gradle_settings(dir).is_none_or(|s| gradle_includes(&s).is_empty());
    }
    included_by_gradle(dir)
}

/// Whether a settings.gradle(.kts) above `dir` includes it (settings parsed once per file and change).
fn included_by_gradle(dir: &Path) -> bool {
    type Cache = std::collections::HashMap<PathBuf, (Option<std::time::SystemTime>, Vec<String>)>;
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
    let Ok(abs) = std::fs::canonicalize(dir) else { return false };
    for anc in abs.ancestors().skip(1) {
        let Some(file) = GRADLE_SETTINGS.iter().map(|f| anc.join(f)).find(|p| p.is_file()) else { continue };
        let mtime = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        let mut cache = CACHE.get_or_init(Default::default).lock().unwrap();
        let dirs = match cache.get(&file).filter(|(t, _)| *t == mtime) {
            Some((_, d)) => d.clone(),
            None => {
                let d = std::fs::read_to_string(&file).map(|s| gradle_includes(&s)).unwrap_or_default();
                cache.insert(file.clone(), (mtime, d.clone()));
                d
            }
        };
        let Ok(rel) = abs.strip_prefix(anc) else { return false };
        let rel = rel.to_string_lossy().replace('\\', "/");
        return dirs.iter().any(|d| *d == rel);
    }
    false
}

/// The modules the workspace's build declares (workspace-relative directories): Maven's `<modules>`, through
/// nested parents; Gradle's `include`s. None without a multi-module build.
pub fn declared_modules(root: &Path) -> Option<Vec<String>> {
    if let Some(pom) = read_pom(root) {
        if pom.modules.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        let mut todo: Vec<String> = pom.modules.clone();
        while let Some(m) = todo.pop() {
            let dir = normalize(&m);
            if out.contains(&dir) || dir.is_empty() {
                continue;
            }
            match read_pom(&root.join(&dir)) {
                Some(p) if p.packaging == "pom" => todo.extend(p.modules.iter().map(|c| format!("{dir}/{c}"))),
                Some(_) => out.push(dir),
                None => {}
            }
        }
        out.sort();
        return Some(out);
    }
    let includes = gradle_includes(&gradle_settings(root)?);
    (!includes.is_empty()).then_some(includes)
}

/// `a/./b/../c/` → `a/c`
fn normalize(p: &str) -> String {
    let p = p.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for s in p.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// What the module in `dir` says about itself: its pom's `<description>` - inherited from its parent poms (by
/// `<relativePath>`) when it has none, as Maven inherits it - else its Gradle build file's top-level
/// `description = "…"`; neither has keywords. Its `${…}` are resolved from the module (`project.name`,
/// `project.artifactId`, `project.groupId`) and the poms' properties; a description still naming one isn't recorded.
pub fn module_about(dir: &Path) -> crate::core_envs::About {
    let description = match read_pom(dir) {
        Some(p) => pom_description(dir, p),
        None => gradle_build_file(dir).and_then(|f| std::fs::read_to_string(f).ok()).and_then(|src| gradle_description(&src)),
    };
    crate::core_envs::About::new(description.as_deref(), Vec::new())
}

/// The module's description with what it inherits and its placeholders resolved ([`module_about`]).
fn pom_description(dir: &Path, own: Pom) -> Option<String> {
    let mut chain: Vec<Pom> = Vec::new();
    let mut at = dir.to_path_buf();
    let mut pom = own;
    // (a bounded walk: a relativePath pointing back at a child would loop)
    for _ in 0..10 {
        let src = std::fs::read_to_string(at.join(POM)).ok();
        chain.push(pom);
        if chain.last().is_some_and(|p| p.description.is_some()) {
            break;
        }
        let Some(rel) = src.as_deref().and_then(parent_relative_path) else { break };
        let target = at.join(&rel);
        at = if target.extension().is_some_and(|e| e == "xml") { target.parent().map(Path::to_path_buf).unwrap_or_default() } else { target };
        let Some(next) = read_pom(&at) else { break };
        pom = next;
    }
    let mut value = chain.iter().find_map(|p| p.description.clone())?;
    let module = &chain[0];
    for _ in 0..5 {
        let Some(start) = value.find("${") else { break };
        let Some(len) = value[start..].find('}') else { break };
        let key = &value[start + 2..start + len];
        let found = match key {
            "project.name" | "pom.name" => module.name.clone().or_else(|| module.artifact_id.clone()),
            "project.artifactId" | "pom.artifactId" => module.artifact_id.clone(),
            "project.groupId" | "pom.groupId" => module.group_id.clone(),
            k => chain.iter().find_map(|p| p.properties.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())),
        };
        let Some(v) = found else { break };
        value.replace_range(start..start + len + 1, &v);
    }
    (!value.contains("${")).then_some(value)
}

/// A Gradle build's own `description = "…"` (Groovy's `description '…'` too), at the top level: not a task's or a
/// subproject block's.
fn gradle_description(src: &str) -> Option<String> {
    let code = strip_comments(src);
    let mut depth = 0i32;
    for line in code.lines() {
        let t = line.trim();
        if depth == 0 {
            if let Some(rest) = t.strip_prefix("description").filter(|r| r.trim_start().starts_with(['=', '"', '\''])) {
                let rest = rest.trim_start().trim_start_matches('=').trim_start();
                if rest.starts_with(['"', '\'']) {
                    return quoted(rest).into_iter().next();
                }
            }
        }
        depth += t.matches('{').count() as i32 - t.matches('}').count() as i32;
    }
    None
}

/// What the module in `dir` is published as: its pom's artifactId; a Gradle project's `archivesName` (its build file,
/// or the root build's `project(':x') { … }` block - Kafka's `kafka-clients`), else its project path after the
/// settings' renames (`connect/json`, OkHttp's `logging-interceptor`; the root: rootProject.name). None when it has
/// no build file the settings name.
pub fn package_name_of(root: &Path, dir: &Path) -> Option<String> {
    if let Some(a) = read_pom(dir).and_then(|p| p.artifact_id) {
        return Some(a);
    }
    let settings_dir = std::iter::successors(Some(dir), |d| d.parent()).find(|d| gradle_settings(d).is_some())?;
    let settings = gradle_settings(settings_dir)?;
    if same_path(settings_dir, dir) {
        return gradle_root_name(&settings);
    }
    let rel = dir.strip_prefix(settings_dir).ok()?.to_string_lossy().replace('\\', "/");
    let path = gradle_projects(&settings).into_iter().find(|p| p.dir == rel).map(|p| p.path).unwrap_or_else(|| rel.clone());
    let mut srcs: Vec<String> = gradle_build_file(dir).and_then(|p| std::fs::read_to_string(p).ok()).map(|s| strip_comments(&s)).into_iter().collect();
    if let Some(root_src) = gradle_build_file(settings_dir).and_then(|p| std::fs::read_to_string(p).ok()).map(|s| strip_comments(&s)) {
        srcs.extend(project_blocks(&root_src, &path).into_iter().map(String::from));
    }
    let archives = srcs.iter().find_map(|s| {
        s.lines().find_map(|l| {
            let t = l.trim_start();
            let rest = t.strip_prefix("archivesName").or_else(|| t.strip_prefix("archivesBaseName")).or_else(|| t.strip_prefix("base.archivesName"))?;
            let rest = rest.trim_start();
            if !(rest.starts_with('=') || rest.starts_with(".set(") || rest.starts_with('(')) {
                return None;
            }
            quoted(rest).into_iter().next().filter(|n| !n.contains('$'))
        })
    });
    let _ = root;
    Some(archives.unwrap_or(path))
}

/// A Gradle project's group: its build file's `group = "…"`, else the root's (gradle.properties `group=`, the root
/// build file).
pub fn gradle_group_of(root: &Path, dir: &Path) -> Option<String> {
    let own = gradle_build_file(dir).and_then(|p| std::fs::read_to_string(p).ok()).and_then(|src| {
        src.lines().filter_map(|l| l.trim_start().strip_prefix("group")).filter(|r| r.trim_start().starts_with('=') || r.starts_with(' ')).find_map(|r| quoted(r).into_iter().next())
    });
    own.or_else(|| gradle_group(std::iter::successors(Some(dir), |d| d.parent()).find(|d| gradle_settings(d).is_some()).unwrap_or(root)))
}

/// The repositories a module deploys to: a pom's `distributionManagement` (`repository` and `snapshotRepository`,
/// its own or its parents' up the repository), a Gradle build's `publishing { repositories { maven { url … } } }`.
pub fn deploy_repositories(root: &Path, dir: &Path) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    if read_pom(dir).is_some() {
        for d in dir.ancestors().take_while(|d| d.starts_with(root)) {
            let Ok(src) = std::fs::read_to_string(d.join(POM)) else { continue };
            let Ok(doc) = roxmltree::Document::parse(&src) else { continue };
            let Some(dm) = child(doc.root_element(), "distributionManagement") else { continue };
            for kind in ["repository", "snapshotRepository"] {
                if let Some(r) = child(dm, kind) {
                    if let Some(url) = text_of(child(r, "url")) {
                        out.push(serde_json::json!({ "name": text_of(child(r, "id")).unwrap_or_default(), "url": url }));
                    }
                }
            }
            if !out.is_empty() {
                break;
            }
        }
        return out;
    }
    let Some(src) = gradle_build_file(dir).and_then(|p| std::fs::read_to_string(p).ok()).map(|s| strip_comments(&s)) else { return out };
    for (open, close, header) in gradle_blocks(&src) {
        if header.trim() != "repositories" || !gradle_blocks(&src).iter().any(|(o, c, h)| *o < open && close < *c && h.trim() == "publishing") {
            continue;
        }
        let body = &src[open + 1..close];
        for line in body.lines().filter(|l| l.contains("url")) {
            if let Some(url) = quoted(line).into_iter().next().filter(|u| u.contains("://")) {
                out.push(serde_json::json!({ "name": "", "url": url }));
            }
        }
    }
    out
}

/// The module's name for its id: the root module's artifactId / rootProject.name; any other's, its directory.
pub fn root_module_name(root: &Path) -> Option<String> {
    read_pom(root).and_then(|p| p.artifact_id).or_else(|| gradle_settings(root).as_deref().and_then(gradle_root_name))
}

/// A root that is only a Java build - an aggregator pom (`<packaging>pom</packaging>`) or Gradle settings including
/// projects - and no module of its own: its files (the root pom, `.mvn`, settings, build-logic, shared templates) are
/// the workspace-root component its modules build with.
pub fn is_aggregator_root(root: &Path) -> bool {
    root_tool(root).is_some() && !is_module(root)
}

/// The main file of a root Java build: its pom, else its Gradle settings.
pub fn root_build_file(root: &Path) -> String {
    if root.join(POM).is_file() {
        return POM.into();
    }
    GRADLE_SETTINGS.iter().find(|f| root.join(f).is_file()).map(|f| f.to_string()).unwrap_or_else(|| POM.into())
}

/// Bit's settings for a module (`bit.name`, `bit.scope`, `bit.kind`): Maven `<properties>`, else gradle.properties.
pub fn bit_setting(dir: &Path, key: &str) -> Option<String> {
    let key = format!("bit.{key}");
    let props = read_pom(dir).map(|p| p.properties).unwrap_or_else(|| properties_file(dir));
    props.into_iter().find(|(k, _)| *k == key).map(|(_, v)| v).filter(|v| !v.is_empty())
}

/// The module's entry file: the shallowest source under src/main (java, kotlin, scala), a class with `main` first
/// among equals; else under src/test; else its build file.
pub fn main_file(dir: &Path) -> String {
    // (Scala's too, and a module of only tests - an integration-tests project - is its tests)
    let roots = [("src/main/java", "java"), ("src/main/kotlin", "kt"), ("src/main/scala", "scala"), ("src/test/java", "java"), ("src/test/kotlin", "kt"), ("src/test/scala", "scala")];
    for (base, ext) in roots {
        let mut found: Vec<(usize, bool, String)> = ignore::WalkBuilder::new(dir.join(base))
            .max_depth(Some(12))
            .build()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == ext))
            .filter_map(|e| {
                let rel = e.path().strip_prefix(dir).ok()?.to_string_lossy().replace('\\', "/");
                let has_main = std::fs::read_to_string(e.path()).is_ok_and(|s| s.contains("static void main") || s.contains("fun main("));
                Some((rel.matches('/').count(), !has_main, rel))
            })
            .collect();
        found.sort();
        if let Some((_, _, rel)) = found.into_iter().next() {
            return rel;
        }
    }
    if dir.join(POM).is_file() {
        return POM.into();
    }
    gradle_build_file(dir).and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string())).unwrap_or_else(|| POM.into())
}

/// The version a module declares: its pom's own `<version>`, its Gradle build file's `version`, its
/// gradle.properties' (then the root's: shared by every module).
pub fn module_version(root: &Path, dir: &Path) -> Option<String> {
    if let Some(pom) = read_pom(dir) {
        let v = pom.version.map(|v| v.value).or(pom.parent_version)?;
        return Some(interpolate(&v, root, dir)).filter(|v| !v.contains("${"));
    }
    let build = gradle_build_file(dir).and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    gradle_version(&build).map(|v| v.value).or_else(|| {
        // (`VERSION_NAME`: what the common Gradle publishing plugin reads, and builds set their version from)
        let prop = |d: &Path| {
            let props = properties_file(d);
            ["version", "VERSION_NAME"].iter().find_map(|key| props.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()))
        };
        prop(dir).or_else(|| prop(root))
    })
    // the root build script's own, then the one version the build's convention plugins set (okhttp's
    // `version = "5.6.0-SNAPSHOT"` in build-logic's base conventions)
    // (and what its allprojects / subprojects block sets: moshi's `allprojects { version = "1.15.2" }`)
    .or_else(|| {
        let b = gradle_build_file(root).filter(|_| !same_path(root, dir)).and_then(|p| std::fs::read_to_string(p).ok())?;
        gradle_version(&b).map(|v| v.value).or_else(|| gradle_shared_version(&b))
    })
    .or_else(|| convention_version(root))
}

/// The version the convention plugins of a Gradle build's included builds (and buildSrc) set at their top level, when
/// they agree on one.
fn convention_version(root: &Path) -> Option<String> {
    let mut dirs: Vec<PathBuf> = included_builds(&gradle_settings(root)?).into_iter().map(|d| root.join(d)).collect();
    dirs.push(root.join("buildSrc"));
    let mut found: Vec<String> = Vec::new();
    for d in dirs.into_iter().filter(|d| d.is_dir() && d.starts_with(root)) {
        let walk = ignore::WalkBuilder::new(d.join("src")).max_depth(Some(8)).build();
        for e in walk.flatten() {
            let name = e.file_name().to_string_lossy();
            if !(name.ends_with(".gradle.kts") || name.ends_with(".gradle")) {
                continue;
            }
            if let Some(v) = std::fs::read_to_string(e.path()).ok().and_then(|s| gradle_version(&s)) {
                if !found.contains(&v.value) {
                    found.push(v.value);
                }
            }
        }
    }
    (found.len() == 1).then(|| found.remove(0))
}

/// A pom value with its `${property}`s from the module's pom and the poms above it to the workspace root (Maven's
/// CI-friendly `${revision}${changelist}`, Jenkins'); one no pom sets stays.
fn interpolate(value: &str, root: &Path, dir: &Path) -> String {
    let poms: Vec<Pom> = dir.ancestors().take_while(|d| d.starts_with(root)).filter_map(read_pom).collect();
    let mut out = value.to_string();
    // (a property's value may name another)
    for _ in 0..5 {
        let Some(start) = out.find("${") else { break };
        let Some(len) = out[start..].find('}') else { break };
        let key = out[start + 2..start + len].to_string();
        let found = match key.as_str() {
            "project.version" | "pom.version" => None,
            k => poms.iter().find_map(|p| p.properties.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())),
        };
        let Some(v) = found else { break };
        out.replace_range(start..start + len + 1, &v);
    }
    out
}

/// Generated directories: build output, Gradle's caches.
pub fn generated_dir(name: &str) -> bool {
    matches!(name, "target" | "build" | ".gradle" | ".kotlin")
}

/// The service frameworks and packaging that make a module a service or an app (for its kind)
pub const JAVA_SERVERS: &[&str] = &[
    "spring-boot-starter-web", "spring-boot-starter-webflux", "quarkus-rest", "quarkus-resteasy", "quarkus-resteasy-reactive", "micronaut-http-server-netty", "ktor-server-core",
    "ktor-server-netty", "dropwizard-core", "javalin", "helidon-webserver", "vertx-web", "grpc-netty", "grpc-netty-shaded",
];
const APP_PLUGINS: &[&str] = &["spring-boot-maven-plugin", "maven-shade-plugin", "maven-assembly-plugin", "exec-maven-plugin", "jib-maven-plugin"];

/// What makes the module a service or an app, if anything: (`service` | `app`, why).
pub fn kind_signal(dir: &Path) -> Option<(&'static str, String)> {
    if let Some(pom) = read_pom(dir) {
        if let Some((a, _)) = pom.depends_on.iter().find(|(a, test)| !test && JAVA_SERVERS.contains(&a.as_str())) {
            return Some((crate::units::SERVICE, format!("depends on {a}")));
        }
        // a web archive deploys to a servlet container
        if matches!(pom.packaging.as_str(), "war" | "ear") {
            return Some((crate::units::SERVICE, format!("packaged as a {}", pom.packaging)));
        }
        if let Some(p) = pom.plugins.iter().find(|p| APP_PLUGINS.contains(&p.as_str())) {
            return Some((crate::units::APP, format!("builds with {p}")));
        }
        return None;
    }
    let build = gradle_build_file(dir).and_then(|p| std::fs::read_to_string(p).ok())?;
    if let Some(s) = JAVA_SERVERS.iter().find(|s| build.contains(*s)) {
        return Some((crate::units::SERVICE, format!("depends on {s}")));
    }
    let plugins = gradle_plugins(&build);
    if let Some(p) = ["war", "ear"].into_iter().find(|p| plugins.iter().any(|x| x == p)) {
        return Some((crate::units::SERVICE, format!("applies the {p} plugin")));
    }
    let plugin = ["org.springframework.boot", "application"].into_iter().find(|p| plugins.iter().any(|x| x == p));
    if let Some(p) = plugin {
        return Some((crate::units::APP, format!("applies the {p} plugin")));
    }
    // (`application { mainClass = … }` configures the plugin, applied some other way)
    build.lines().any(|l| l.trim_start().starts_with("application {") || l.trim_start().starts_with("application{")).then(|| (crate::units::APP, "configures an application (mainClass)".to_string()))
}

/// The plugins a Gradle build file applies: its `plugins { }` block's ids (`id("x")`, `id 'x'`, `` `java-library` ``,
/// a bare `application`, `kotlin("jvm")` as `kotlin.jvm`), and `apply plugin: 'x'`.
fn gradle_plugins(build: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(start) = build.find("plugins").and_then(|i| build[i..].find('{').map(|j| i + j + 1)) {
        let mut depth = 1;
        let end = build[start..].char_indices().find_map(|(i, c)| {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(start + i)
        });
        let block = &build[start..end.unwrap_or(build.len())];
        for stmt in block.split(['\n', ';']).map(str::trim).filter(|s| !s.is_empty()) {
            let quoted = |s: &str| s.find(['"', '\'']).and_then(|q| s[q + 1..].find(['"', '\'']).map(|e| s[q + 1..q + 1 + e].to_string()));
            if let Some(rest) = stmt.strip_prefix("id") {
                if let Some(id) = quoted(rest) {
                    out.push(id);
                }
            } else if let Some(rest) = stmt.strip_prefix("kotlin(") {
                if let Some(id) = quoted(rest) {
                    out.push(format!("kotlin.{id}"));
                }
            } else {
                // `java-library` (backticked) or a bare core plugin name
                let word: String = stmt.trim_matches('`').chars().take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '.').collect();
                if !word.is_empty() {
                    out.push(word);
                }
            }
        }
    }
    for l in build.lines() {
        if let Some(rest) = l.trim().strip_prefix("apply plugin:") {
            out.push(rest.trim().trim_matches(['"', '\'', ' ']).to_string());
        }
    }
    out
}

// ---- the build tool --------------------------------------------------------------------------------------------

/// A module's main source sets: `src/main`, and Kotlin Multiplatform's `src/<target>Main` (`commonMain`, `jvmMain`,
/// `androidMain`, …) - not its tests'.
pub fn main_source_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir.join("src"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| e.file_name().to_str().is_some_and(|n| n == "main" || (n.ends_with("Main") && n.len() > 4)))
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// A source file's directory under its source root, as a package path: `src/jvmMain/kotlin/okhttp3/tls/X.kt` →
/// `okhttp3/tls`.
pub fn source_package_dir(file: &str) -> String {
    let dir = file.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let parts: Vec<&str> = dir.split('/').collect();
    match parts.as_slice() {
        ["src", _set, lang, rest @ ..] if matches!(*lang, "java" | "kotlin") => rest.join("/"),
        ["src", _set, rest @ ..] => rest.join("/"),
        _ => dir.to_string(),
    }
}

/// Where the Gradle wrapper says which Gradle builds the repository.
const GRADLE_WRAPPER_PROPERTIES: &str = "gradle/wrapper/gradle-wrapper.properties";

/// The `distributionUrl` of the build's wrapper properties: `…/gradle-9.5.1-bin.zip`.
fn wrapper_distribution(root: &Path) -> Option<String> {
    let src = std::fs::read_to_string(root.join(GRADLE_WRAPPER_PROPERTIES)).ok()?;
    let url = src.lines().find_map(|l| l.trim().strip_prefix("distributionUrl")?.trim_start().strip_prefix('=').map(|v| v.trim().replace("\\:", ":")))?;
    url.ends_with(".zip").then_some(url)
}

/// The Gradle the build's wrapper properties pin, when the repository's wrapper script isn't there (an imported
/// build, one sign lays out): that distribution's `gradle` in Gradle's user home, where any wrapper run put it, else
/// the script of a wrapper the installed Gradle makes for that distribution (`gradle wrapper
/// --gradle-distribution-url`) in bitx's cache, outside the workspace - it downloads the distribution into Gradle's
/// user home as any wrapper does, and runs it on the build in its working directory. None without wrapper properties or a way to that version: the
/// installed Gradle builds it then.
fn wrapper_gradle(root: &Path) -> Option<PathBuf> {
    let url = wrapper_distribution(root)?;
    let file = url.rsplit('/').next()?;
    let stem = file.strip_suffix(".zip")?;
    // gradle-9.5.1-bin → gradle-9.5.1
    let home_dir = stem.strip_suffix("-bin").or_else(|| stem.strip_suffix("-all")).unwrap_or(stem);
    let user_home = std::env::var_os("GRADLE_USER_HOME").map(PathBuf::from).unwrap_or_else(|| crate::platform::home_dir().join(".gradle"));
    let exe = if cfg!(windows) { "gradle.bat" } else { "gradle" };
    for e in std::fs::read_dir(user_home.join("wrapper").join("dists").join(stem)).into_iter().flatten().flatten() {
        let g = e.path().join(home_dir).join("bin").join(exe);
        if g.is_file() {
            return Some(g);
        }
    }
    let sum = std::fs::read_to_string(root.join(GRADLE_WRAPPER_PROPERTIES)).ok().and_then(|s| s.lines().find_map(|l| l.trim().strip_prefix("distributionSha256Sum")?.trim_start().strip_prefix('=').map(|v| v.trim().to_string())));
    // (made in bitx's own cache, one per distribution - never in the workspace: the script runs Gradle on the build in
    // its working directory, the workspace)
    use sha2::Digest;
    let key: String = sha2::Sha256::digest(format!("{url}\n{}", sum.as_deref().unwrap_or("")).as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect();
    let dir = crate::platform::bitx_dir().join("cache").join("gradle-wrapper").join(format!("{home_dir}-{key}"));
    let script = dir.join(if cfg!(windows) { "gradlew.bat" } else { "gradlew" });
    if script.is_file() && dir.join("gradle/wrapper/gradle-wrapper.jar").is_file() {
        return Some(script);
    }
    let installed = crate::platform::which("gradle")?;
    // (made in a folder of its own, then renamed into place: two builds making it at once never see half of one)
    let tmp = dir.with_file_name(format!("{}.tmp-{}", dir.file_name()?.to_string_lossy(), uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&tmp).ok()?;
    std::fs::write(tmp.join("settings.gradle.kts"), "rootProject.name = \"bitx-gradle-wrapper\"\n").ok()?;
    let mut c = Command::new(installed);
    c.current_dir(&tmp).args(["-q", "--console=plain"]).args(NO_DAEMON).args(["wrapper", "--gradle-distribution-url", &url]);
    if let Some(s) = &sum {
        c.args(["--gradle-distribution-sha256-sum", s]);
    }
    let made = match run(&mut c, "gradle wrapper", Echo::Quiet) {
        Ok((true, _)) => true,
        Ok((false, out)) => {
            crate::progress::log(&format!("java: making a wrapper for {url} failed (the installed Gradle builds instead):\n{out}"));
            false
        }
        Err(e) => {
            crate::progress::log(&format!("java: making a wrapper for {url}: {e:#}"));
            false
        }
    };
    let _ = std::fs::remove_dir_all(tmp.join(".gradle"));
    if made && std::fs::rename(&tmp, &dir).is_err() {
        // (another build put one there first: that one)
        let _ = std::fs::remove_dir_all(&tmp);
    } else if !made {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    (script.is_file() && dir.join("gradle/wrapper/gradle-wrapper.jar").is_file()).then_some(script)
}

/// The build tool's command at `root`: its wrapper when the repo has one, else the installed tool.
fn tool(root: &Path, t: BuildTool) -> Result<Command> {
    let (wrapper, name) = match t {
        BuildTool::Maven => (if cfg!(windows) { "mvnw.cmd" } else { "mvnw" }, "mvn"),
        BuildTool::Gradle => (if cfg!(windows) { "gradlew.bat" } else { "gradlew" }, "gradle"),
    };
    let w = root.join(wrapper);
    // (no wrapper script, but the wrapper's properties - an imported build's, a signed one's: the Gradle version the
    // repository builds with - that version, from Gradle's own distributions)
    let pinned = if t == BuildTool::Gradle && !w.is_file() { wrapper_gradle(root) } else { None };
    let mut cmd = if let Some(g) = pinned {
        Command::new(g)
    } else if w.is_file() {
        // (a wrapper checked out without its executable bit - from a version, or a zip - runs through sh)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if std::fs::metadata(&w).is_ok_and(|m| m.permissions().mode() & 0o111 == 0) {
                let mut c = Command::new("sh");
                c.arg(&w);
                c
            } else {
                Command::new(&w)
            }
        }
        #[cfg(not(unix))]
        Command::new(&w)
    } else {
        Command::new(crate::platform::which(name).ok_or_else(|| anyhow::anyhow!(crate::tools::missing(if t == BuildTool::Maven { crate::tools::Tool::Maven } else { crate::tools::Tool::Gradle }, &format!("building with {name}"))))?)
    };
    // (no JDK check of bitx's own: Maven and Gradle find theirs - Homebrew's keg-only openjdk through its own
    // wrapper, with no JAVA_HOME and only macOS's /usr/bin/java stub on PATH)
    cmd.current_dir(root).stdin(Stdio::null());
    match t {
        BuildTool::Maven => cmd.args(["-B", "-q"]),
        BuildTool::Gradle => cmd.args(["-q", "--console=plain"]).args(NO_DAEMON),
    };
    Ok(cmd)
}

/// Gradle's daemon kept out on Windows: there the daemon a run starts inherits the run's handles - its output pipes,
/// so whoever reads them (bitx, or what reads bitx's output) never sees them close - and keeps holding the build's
/// directories after it, so a build's scratch copy can't be renamed or removed. A daemon-less run (or the single-use
/// daemon one starts for the build's JVM settings) exits with its build. Unix keeps the daemon: it detaches there.
const NO_DAEMON: &[&str] = if cfg!(windows) { &["--no-daemon"] } else { &[] };

/// What of the build tool's output goes to bitx's stderr as it comes (it's always kept)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Echo {
    Quiet,
    Stderr,
    All,
    /// all of it but its `[ERROR]` lines (a step whose failure bitx tells in its own words)
    AllButErrors,
}

/// How long one run of the build tool may take: `BITX_BUILD_TOOL_TIMEOUT` - minutes, or with a unit (`90s`, `10m`);
/// `0` waits forever - else 60 minutes.
fn tool_timeout() -> Option<std::time::Duration> {
    crate::env_aspects::parse_timeout(std::env::var("BITX_BUILD_TOOL_TIMEOUT").ok().as_deref(), std::time::Duration::from_secs(60 * 60))
}

/// Runs the build tool: (succeeded, its output - stdout, then stderr). No terminal input, its output through pipes of
/// bitx's own (never bitx's handles: a process it leaves running would hold them past bitx's exit), done when the
/// process exits - not when its pipes close, which a daemon it started can hold open. Stopped, with everything it
/// started, after [`tool_timeout`]: an error with the output it gave until then.
pub fn run(cmd: &mut Command, what: &str, echo: Echo) -> Result<(bool, String)> {
    run_within(cmd, what, echo, tool_timeout())
}

fn run_within(cmd: &mut Command, what: &str, echo: Echo, limit: Option<std::time::Duration>) -> Result<(bool, String)> {
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    crate::platform::keep_std_handles_from_children();
    crate::children::own_tree(cmd);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = crate::diag::proc::spawn(cmd).with_context(|| format!("running {what}"))?;
    crate::children::register_tree(&child);
    let tracked = crate::diag::proc::track(cmd, child.id());
    // (the echo is its own thread, fed through a channel: a bitx stderr nobody reads can stall it, never the readers -
    // the child's pipes are always drained and what's kept is always all of it)
    let (echo_tx, echo_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let echoer = (echo != Echo::Quiet).then(|| {
        std::thread::spawn(move || {
            let mut stderr = std::io::stderr();
            for chunk in echo_rx {
                let _ = stderr.write_all(&chunk);
            }
        })
    });
    let read = |mut r: Box<dyn Read + Send>, show: bool| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let into = buf.clone();
        let tx = show.then(|| echo_tx.clone());
        // (filtered: echoed a whole line at a time, Maven's [ERROR] lines held back - bitx says what failed itself)
        let filter = echo == Echo::AllButErrors;
        let handle = std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            let mut line: Vec<u8> = Vec::new();
            let send = |l: Vec<u8>| {
                if let Some(tx) = &tx {
                    if !(filter && l.starts_with(b"[ERROR]")) {
                        let _ = tx.send(l);
                    }
                }
            };
            while let Ok(n) = r.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                into.lock().unwrap_or_else(|p| p.into_inner()).extend_from_slice(&chunk[..n]);
                if !filter {
                    send(chunk[..n].to_vec());
                    continue;
                }
                for &b in &chunk[..n] {
                    line.push(b);
                    if b == b'\n' {
                        send(std::mem::take(&mut line));
                    }
                }
            }
            if !line.is_empty() {
                send(line);
            }
        });
        (buf, handle)
    };
    let out = child.stdout.take().map(|o| read(Box::new(o), matches!(echo, Echo::All | Echo::AllButErrors)));
    let err = child.stderr.take().map(|e| read(Box::new(e), echo != Echo::Quiet));
    drop(echo_tx);
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {}
            Err(e) => {
                crate::children::kill_tree(&mut child);
                crate::children::unregister_tree(child.id());
                return Err(e).with_context(|| format!("waiting for {what}"));
            }
        }
        if limit.is_some_and(|l| started.elapsed() >= l) {
            crate::children::kill_tree(&mut child);
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    crate::children::unregister_tree(child.id());
    // (what it left running - a daemon - may hold the pipes: what's been read a moment after it exited is its output)
    let grace = Instant::now();
    while [&out, &err].iter().any(|r| r.as_ref().is_some_and(|(_, h)| !h.is_finished())) && grace.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    // (the echo catches up before bitx says more - for a moment: a stalled stderr waits for no one)
    if let Some(echoer) = &echoer {
        let readers_done = [&out, &err].iter().all(|r| r.as_ref().is_none_or(|(_, h)| h.is_finished()));
        let grace = Instant::now();
        while readers_done && !echoer.is_finished() && grace.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    type Reader = Option<(Arc<Mutex<Vec<u8>>>, std::thread::JoinHandle<()>)>;
    let take = |r: &Reader| r.as_ref().map(|(b, _)| b.lock().unwrap_or_else(|p| p.into_inner()).clone()).unwrap_or_default();
    let (stdout, stderr) = (take(&out), take(&err));
    let text = format!("{}{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    // (in a build: what it showed on the terminal is the running task's output - its log too)
    match echo {
        Echo::All | Echo::AllButErrors => crate::build_output::log(&text),
        Echo::Stderr => crate::build_output::log(&String::from_utf8_lossy(&stderr)),
        Echo::Quiet => {}
    }
    match status {
        Some(st) => {
            tracked.finish_output(&st, &stderr);
            Ok((st.success(), text))
        }
        None => {
            tracked.stopped();
            let secs = limit.unwrap_or_default().as_secs();
            crate::progress::log_file(&format!("{what}: timed out after {secs}s: killed"));
            let tail: Vec<&str> = text.lines().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect();
            let tail = if tail.is_empty() { " (it printed nothing)".to_string() } else { format!(", its last output:\n{}", tail.join("\n")) };
            anyhow::bail!("{what} didn't finish within {secs}s: stopped with what it started (BITX_BUILD_TOOL_TIMEOUT sets the limit){tail}")
        }
    }
}

/// Gradle's path of the project at `dir`: `libs/money` → `:libs:money` (the root: no path).
fn gradle_path(dir: &str) -> String {
    if dir == "." { String::new() } else { format!(":{}", dir.replace('/', ":")) }
}

/// The Gradle tasks `task` of the projects at `dirs`, by the paths the build's settings give them (a project
/// included as `:moshi` with its `projectDir` elsewhere - an imported one - is `:moshi`, not its folder's path).
fn gradle_tasks(root: &Path, dirs: &[String], task: &str) -> Vec<String> {
    let projects = gradle_settings(root).map(|s| gradle_projects(&s)).unwrap_or_default();
    let path_of = |d: &String| {
        let d = normalize(d);
        match projects.iter().find(|p| normalize(&p.dir) == d) {
            Some(p) => format!(":{}", p.path.replace('/', ":")),
            None => gradle_path(&d),
        }
    };
    dirs.iter().map(|d| format!("{}:{task}", path_of(d))).map(|t| t.trim_start_matches(':').to_string()).map(|t| if t.contains(':') { format!(":{t}") } else { t }).collect()
}

/// Maven's `-pl` list: each module (`dirs`, from the build's root) by its coordinates ([`maven_selector`]).
fn maven_projects(root: &Path, dirs: &[String]) -> String {
    dirs.iter().map(|d| maven_selector(root, d)).collect::<Vec<_>>().join(",")
}

/// A module's `-pl` selector: `groupId:artifactId` from its pom (the parent's groupId when it has none) - not its
/// path. Maven matches a path selector against the modules' paths as it resolved them, and on Windows it
/// canonicalizes a module's path (a short `RUNNER~1` folder name expanded) but not the reactor's folder the selector
/// is read from: a relative path there selects nothing ("Could not find the selected project in the reactor"). The
/// path (with forward slashes) only when the pom's coordinates can't be read as they are.
pub fn maven_selector(root: &Path, dir: &str) -> String {
    let src = std::fs::read_to_string(root.join(dir).join(POM)).ok();
    maven_selector_of(src.as_deref(), dir)
}

fn maven_selector_of(pom: Option<&str>, dir: &str) -> String {
    let path = || {
        let d = dir.replace('\\', "/");
        let d = d.trim_start_matches("./").trim_end_matches('/');
        if d.is_empty() { ".".to_string() } else { d.to_string() }
    };
    let Some(doc) = pom.and_then(|s| roxmltree::Document::parse(s).ok()) else { return path() };
    let project = doc.root_element();
    let plain = |v: Option<String>| v.filter(|v| !v.contains("${"));
    let Some(artifact) = plain(text_of(child(project, "artifactId"))) else { return path() };
    match plain(text_of(child(project, "groupId")).or_else(|| child(project, "parent").and_then(|p| text_of(child(p, "groupId"))))) {
        Some(group) => format!("{group}:{artifact}"),
        None => format!(":{artifact}"),
    }
}

/// Run, its output on the terminal (stderr: bitx's stdout stays its own) and kept: (succeeded, output).
fn run_kept(cmd: &mut Command, what: &str) -> Result<(bool, String)> {
    run(cmd, what, Echo::All)
}

/// The modules (of `dirs`) a failed run's output names a file of; all of them when it names none.
fn failed_modules(root: &Path, output: &str, dirs: &[String]) -> Vec<String> {
    let roots: Vec<String> = [root.to_path_buf(), crate::platform::Canonical::canonical(root).unwrap_or_else(|_| root.to_path_buf())]
        .iter()
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .collect();
    let mut failed: Vec<String> = Vec::new();
    for line in output.lines().map(|l| l.replace('\\', "/")) {
        for r in &roots {
            let Some(at) = line.find(r.as_str()) else { continue };
            let rel = line[at + r.len()..].trim_start_matches('/');
            let owner = dirs.iter().filter(|d| d.as_str() == "." || rel.starts_with(&format!("{d}/"))).max_by_key(|d| if d.as_str() == "." { 0 } else { d.len() + 1 });
            if let Some(d) = owner.filter(|d| !failed.contains(d)) {
                failed.push(d.clone());
            }
        }
    }
    if failed.is_empty() {
        return dirs.to_vec();
    }
    failed
}

/// What the modules' dependencies are: their build files (and the root's)
fn install_fingerprint(root: &Path, dirs: &[String]) -> String {
    let mut dirs = dirs.to_vec();
    dirs.sort();
    let mut buf = String::from("v1\n");
    let files = |d: &Path| -> Vec<PathBuf> { [POM, "build.gradle.kts", "build.gradle", "settings.gradle.kts", "settings.gradle", "gradle.properties"].iter().map(|f| d.join(f)).collect() };
    for f in files(root).into_iter().chain(dirs.iter().flat_map(|d| files(&root.join(d)))) {
        if let Ok(s) = std::fs::read_to_string(&f) {
            buf.push_str(&f.to_string_lossy());
            buf.push('\n');
            buf.push_str(&s);
        }
    }
    crate::hash::sha1_hex(buf.as_bytes())
}

/// Get the modules' dependencies into the build tool's cache (Maven: `dependency:go-offline`, the reactor's own
/// modules aside; Gradle: each module's `dependencies`), skipped when the build files didn't change since the last
/// time (`stamp`).
pub fn install(root: &Path, dirs: &[String], stamp: &Path, force: bool) -> Result<Installed> {
    let Some(t) = root_tool(root) else { anyhow::bail!("no pom.xml or Gradle build at the workspace root") };
    let fingerprint = install_fingerprint(root, dirs);
    if !force && std::fs::read_to_string(stamp).is_ok_and(|s| s.trim() == fingerprint) {
        return Ok(Installed::UpToDate);
    }
    let mut cmd = tool(root, t)?;
    let echo = match t {
        // (its downloads shown as they come - a first one can take minutes - but not its [ERROR] lines: a prefetch
        // that doesn't complete is a note)
        BuildTool::Maven => {
            cmd.args(["dependency:go-offline"]);
            Echo::AllButErrors
        }
        // (the dependency reports themselves aren't wanted, the downloads are)
        BuildTool::Gradle => {
            cmd.args(gradle_tasks(root, dirs, "dependencies"));
            Echo::Stderr
        }
    };
    let (ok, text) = run(&mut cmd, "the build tool", echo)?;
    if !ok && t == BuildTool::Maven {
        crate::progress::log(&format!("java install: mvn dependency:go-offline failed:\n{}", text.lines().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n")));
        // (what it couldn't get, when Maven says: `com.sun:tools:jar:0`, not the goal's full name)
        let why = text.lines().find_map(|l| l.strip_prefix("[ERROR] ").map(str::trim).filter(|l| !l.is_empty())).map(|l| {
            let l = l.split(" -> [Help").next().unwrap_or(l);
            let l = match l.split_once("could not be resolved: ") {
                Some((_, rest)) => format!("couldn't resolve {}", rest.split(": Could not").next().unwrap_or(rest).trim_end_matches(':')),
                None => l.to_string(),
            };
            if l.chars().count() > 160 { format!(" ({}…)", l.chars().take(160).collect::<String>()) } else { format!(" ({l})") }
        });
        // (Maven's go-offline asks the repositories for the reactor's own modules - a multi-module build's
        // SNAPSHOT siblings aren't published anywhere - and resolves every profile's dependencies: the prefetch
        // fails where the build itself resolves them. Compile resolves what it needs, and reports a dependency
        // that really is missing)
        eprintln!(" · Maven's dependency prefetch (go-offline) didn't complete{} - compile resolves what it needs and says what's missing", why.unwrap_or_default());
        return Ok(Installed::Done);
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

/// Compile the modules' main sources (with the workspace modules they depend on): the modules that failed.
pub fn compile(root: &Path, dirs: &[String]) -> Result<Vec<String>> {
    let Some(t) = root_tool(root) else { anyhow::bail!("no pom.xml or Gradle build at the workspace root") };
    let mut cmd = tool(root, t)?;
    match t {
        BuildTool::Maven => cmd.args(["-DskipTests", "compile", "-am", "-pl"]).arg(maven_projects(root, dirs)),
        BuildTool::Gradle => cmd.args(gradle_tasks(root, dirs, "classes")),
    };
    let (ok, out) = run_kept(&mut cmd, "the build tool")?;
    Ok(if ok { Vec::new() } else { failed_modules(root, &out, dirs) })
}

/// Surefire's and Gradle's test classes
pub const TEST_PATTERNS: &[&str] = bitx_env_java::TEST_PATTERNS;

/// Run the modules' tests (Maven: with the modules they depend on built first). `Ok(true)` when they passed.
pub fn test(root: &Path, dirs: &[String]) -> Result<bool> {
    let Some(t) = root_tool(root) else { anyhow::bail!("no pom.xml or Gradle build at the workspace root") };
    let mut cmd = tool(root, t)?;
    match t {
        BuildTool::Maven => cmd.args(["test", "-Dsurefire.failIfNoSpecifiedTests=false", "-am", "-pl"]).arg(maven_projects(root, dirs)),
        BuildTool::Gradle => cmd.args(gradle_tasks(root, dirs, "test")),
    };
    // (its output streamed: test reports are long)
    Ok(run(&mut cmd, "the build tool", Echo::All)?.0)
}

/// An isolated build: the module's jar (its build tool's `package` / `jar`), copied into `out`.
pub fn jar(root: &Path, dir: &str, out: &Path) -> Result<bool> {
    let Some(t) = root_tool(root) else { anyhow::bail!("no pom.xml or Gradle build at the workspace root") };
    let mut cmd = tool(root, t)?;
    let built = match t {
        BuildTool::Maven => {
            cmd.args(["-DskipTests", "package", "-am", "-pl"]).arg(maven_projects(root, &[dir.to_string()]));
            "target"
        }
        BuildTool::Gradle => {
            cmd.args(gradle_tasks(root, &[dir.to_string()], "jar"));
            "build/libs"
        }
    };
    // (only the jars this build makes: those an earlier build left there - a SNAPSHOT jar of a `gradle test`, another
    // version's - removed first, so the build tool writes its own anew and nothing else is collected)
    for e in std::fs::read_dir(root.join(dir).join(built)).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().ends_with(".jar") && e.path().is_file() {
            let _ = std::fs::remove_file(e.path());
        }
    }
    let (ok, _) = run_kept(&mut cmd, "the build tool")?;
    if !ok {
        return Ok(false);
    }
    std::fs::create_dir_all(out)?;
    let names: Vec<String> = std::fs::read_dir(root.join(dir).join(built)).into_iter().flatten().flatten().filter(|e| e.path().is_file()).map(|e| e.file_name().to_string_lossy().to_string()).collect();
    let Some(name) = main_jar(&names, &jar_bases(&root.join(dir), t)) else { return Ok(false) };
    std::fs::copy(root.join(dir).join(built).join(&name), out.join(&name))?;
    Ok(true)
}

/// The names a module's main jar is made of, without `-<version>.jar`: Maven's artifactId, or its `<finalName>` whole
/// (`<finalName>.jar`, `${project.artifactId}` and `${project.version}` filled in); Gradle's `archivesName` /
/// `archivesBaseName`, else the project's folder name.
fn jar_bases(dir: &Path, t: BuildTool) -> Vec<String> {
    let mut out = Vec::new();
    match t {
        BuildTool::Maven => {
            let Ok(src) = std::fs::read_to_string(dir.join(POM)) else { return out };
            let Some(pom) = parse_pom(&src) else { return out };
            let build = project_build(&strip_comments(&src)).unwrap_or_default();
            if let (Some(artifact), Some(i)) = (pom.artifact_id.clone(), build.find("<finalName>")) {
                let rest = &build[i + "<finalName>".len()..];
                let version = pom.version.as_ref().map(|v| v.value.clone()).or(pom.parent_version.clone()).unwrap_or_default();
                let name = rest[..rest.find('<').unwrap_or(rest.len())].trim().replace("${project.artifactId}", &artifact).replace("${artifactId}", &artifact).replace("${project.version}", &version).replace("${version}", &version);
                if !name.is_empty() && !name.contains("${") {
                    out.push(format!("={name}"));
                }
            }
            out.extend(pom.artifact_id);
        }
        BuildTool::Gradle => {
            if let Some(code) = gradle_build_file(dir).and_then(|f| std::fs::read_to_string(f).ok()).map(|c| strip_comments(&c)) {
                for key in ["archivesName", "archivesBaseName"] {
                    let mut rest = code.as_str();
                    while let Some(i) = rest.find(key) {
                        let line = rest[i + key.len()..].lines().next().unwrap_or_default();
                        rest = &rest[i + key.len()..];
                        if let Some(v) = quoted(line).into_iter().next() {
                            out.push(v);
                        }
                    }
                }
            }
            if let Some(n) = dir.file_name() {
                out.push(n.to_string_lossy().to_string());
            }
        }
    }
    out
}

/// A pom's own `<build>` (not a profile's), without its plugins' (`<plugins>`, `<pluginManagement>`): what a
/// `<finalName>` directly in it is read from.
fn project_build(code: &str) -> Option<String> {
    let cut = |s: &str, tag: &str| -> String {
        let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
        let mut out = s.to_string();
        while let Some(a) = out.find(&open) {
            let b = out[a..].find(&close).map(|b| a + b + close.len()).unwrap_or(out.len());
            out.replace_range(a..b, "");
        }
        out
    };
    let code = cut(code, "profiles");
    let a = code.find("<build>")? + "<build>".len();
    let b = code[a..].find("</build>").map(|b| a + b).unwrap_or(code.len());
    Some(cut(&cut(&code[a..b], "pluginManagement"), "plugins"))
}

/// The module's own jar among those its build wrote: its main artifact's, `<base>-<version>.jar` for the first of
/// `bases` ([`jar_bases`]; `=name`: exactly `name.jar`) that names one, the shortest of those - a jar with a classifier
/// (`-all` of a shadow or shaded jar attached beside the main one, Spring Boot's `-plain`) is the main one's name and
/// more - and the shaded one where maven-shade-plugin replaces the main jar; else the shortest name of them all. Never
/// maven-shade-plugin's `original-*.jar` (the jar before shading), nor a jar of sources, javadoc, tests or test
/// fixtures.
fn main_jar(names: &[String], bases: &[String]) -> Option<String> {
    let other = ["-sources.jar", "-javadoc.jar", "-tests.jar", "-test.jar", "-test-sources.jar", "-test-javadoc.jar", "-test-fixtures.jar"];
    let jars: Vec<&String> = names.iter().filter(|n| n.ends_with(".jar") && !n.starts_with("original-") && !other.iter().any(|o| n.ends_with(o))).collect();
    let shortest = |v: Vec<&String>| v.into_iter().min_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b))).cloned();
    for base in bases {
        if let Some(exact) = base.strip_prefix('=') {
            if let Some(j) = jars.iter().find(|j| j.as_str() == format!("{exact}.jar")) {
                return Some((*j).clone());
            }
            continue;
        }
        let prefix = format!("{base}-");
        let of: Vec<&String> = jars.iter().copied().filter(|j| j.strip_prefix(&prefix).is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))).collect();
        if !of.is_empty() {
            return shortest(of);
        }
    }
    shortest(jars)
}

/// A Maven build's poms as its components' versions have them, where they don't already (`versions`: each component's
/// folder in the build at `root` and its version; a snap's hash isn't a Maven version and is left out): each module's
/// own `<version>` (added when it inherited another), its `<parent><version>` when the parent is one of them, and the
/// `<version>` of its dependencies on them (`${project.version}` too) - so a module tagged apart from the parent it takes
/// its version from builds a jar of its tagged version. (pom path relative to `root`, its content) for each pom that
/// changes; empty when every pom has its versions already.
pub fn maven_overlay(root: &Path, versions: &[(String, String)]) -> Vec<(String, String)> {
    // (every module's pom is edited - one snapped too, its dependencies on the others - but only a version is given)
    let dirs: Vec<String> = versions.iter().map(|(d, _)| normalize(d)).collect();
    let versions: Vec<(String, String)> = versions.iter().filter(|(_, v)| crate::semver::Semver::parse(v).is_some()).map(|(d, v)| (normalize(d), v.clone())).collect();
    // every module's coordinates (groupId - its parent's when it has none - and artifactId) and the version it ends up
    // with (its component's, else what its pom gives it now)
    let final_of: Vec<(String, String, String, String)> = dirs
        .iter()
        .filter_map(|d| {
            let pom = read_pom(&root.join(d))?;
            let v = versions.iter().find(|(x, _)| x == d).map(|(_, v)| v.clone()).or_else(|| module_version(root, &root.join(d)))?;
            Some((d.clone(), pom.group_id.unwrap_or_default(), pom.artifact_id?, v))
        })
        .collect();
    let version_of = |g: &str, a: &str| final_of.iter().find(|(_, fg, fa, _)| fg == g && fa == a).map(|(_, _, _, v)| v.clone());
    // (pom, its edits; whether any changes a version - only `${project.version}` made literal isn't a reason to copy)
    let mut all: Vec<(String, String, Vec<(usize, usize, String)>)> = Vec::new();
    let mut needed = false;
    for (dir, group, _, target) in &final_of {
        let rel = if dir == "." || dir.is_empty() { POM.to_string() } else { format!("{dir}/{POM}") };
        let Ok(src) = std::fs::read_to_string(root.join(&rel)) else { continue };
        let Ok(doc) = roxmltree::Document::parse(&src) else { continue };
        let project = doc.root_element();
        let mut edits: Vec<(usize, usize, String)> = Vec::new();
        let parent = child(project, "parent");
        let parent_target = parent.and_then(|p| Some((text_of(child(p, "groupId"))?, text_of(child(p, "artifactId"))?))).and_then(|(g, a)| version_of(&g, &a));
        if let (Some(t), Some(sp)) = (&parent_target, spanned(parent.and_then(|p| child(p, "version")), &src)) {
            if sp.value != *t {
                edits.push((sp.span.0, sp.span.1, t.clone()));
                needed = true;
            }
        }
        match spanned(child(project, "version"), &src) {
            Some(sp) if sp.value != *target => {
                edits.push((sp.span.0, sp.span.1, target.clone()));
                needed = true;
            }
            Some(_) => {}
            None => {
                let inherited = parent_target.clone().or_else(|| text_of(parent.and_then(|p| child(p, "version"))));
                if inherited.as_deref() != Some(target.as_str()) {
                    // (after its artifactId: where a pom has its version)
                    let Some(at) = child(project, "artifactId").map(|n| n.range().end) else { continue };
                    edits.push((at, at, format!("<version>{target}</version>")));
                    needed = true;
                }
            }
        }
        // its dependencies on the components - in dependencyManagement too, which the modules inheriting it interpolate
        // in their own context (`${project.version}` there is each module's version, not this one's): literal versions
        for d in deps_of(Some(project)).into_iter().chain(deps_of(child(project, "dependencyManagement"))) {
            let dep_group = text_of(child(d, "groupId")).map(|g| if matches!(g.as_str(), "${project.groupId}" | "${groupId}") { group.clone() } else { g }).unwrap_or_default();
            let Some(t) = text_of(child(d, "artifactId")).and_then(|a| version_of(&dep_group, &a)) else { continue };
            if let Some(sp) = spanned(child(d, "version"), &src) {
                let own = matches!(sp.value.as_str(), "${project.version}" | "${version}");
                if own {
                    edits.push((sp.span.0, sp.span.1, t.clone()));
                    needed |= t != *target;
                } else if sp.value != t {
                    edits.push((sp.span.0, sp.span.1, t));
                    needed = true;
                }
            }
        }
        all.push((rel, src, edits));
    }
    if !needed {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (rel, src, mut edits) in all {
        if edits.is_empty() {
            continue;
        }
        edits.sort_by(|a, b| b.0.cmp(&a.0));
        let mut text = src;
        for (a, b, t) in edits {
            text.replace_range(a..b, &t);
        }
        out.push((rel, text));
    }
    out
}

/// A copy of a Maven build with its poms at its components' versions ([`maven_overlay`]), for the jars of its modules:
/// made once per build, removed when dropped (on every path, an error's too). It keeps the rewritten poms out of the
/// workspace - the build's own poms are never written - not what the build does: a plugin writing outside its module
/// (or through a link the copy keeps, out of the build) writes there as it would in place. None when the poms have the
/// versions already: the build builds in place.
pub struct VersionedBuild {
    pub dir: PathBuf,
}

impl VersionedBuild {
    /// The copy at `scratch` of the build at `root`, when its poms need the versions: its files - a link to a file or
    /// folder inside the build copied as what it points at, a link out of the build kept a link to where it points (what
    /// it points at is not copied, and a build following it reads and writes there) - with the poms rewritten in the
    /// copy, never through a link: a pom behind a link out of the build fails the copy.
    pub fn of(root: &Path, versions: &[(String, String)], scratch: &Path) -> Result<Option<VersionedBuild>> {
        if root_tool(root) != Some(BuildTool::Maven) {
            return Ok(None);
        }
        let overlay = maven_overlay(root, versions);
        if overlay.is_empty() {
            return Ok(None);
        }
        let _ = std::fs::remove_dir_all(scratch);
        let copy = VersionedBuild { dir: scratch.to_path_buf() };
        let mut seen = Vec::new();
        let real_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        copy_build_tree(root, scratch, &real_root, &mut seen, 0)?;
        for (rel, text) in &overlay {
            let p = scratch.join(rel);
            // (a pom in the copy is a file of its own: never written through a link - its own or a folder's above it)
            let mut at = scratch.to_path_buf();
            for part in Path::new(rel).components() {
                at.push(part);
                if std::fs::symlink_metadata(&at).map(|m| m.file_type().is_symlink()).unwrap_or(false) {
                    anyhow::bail!("{rel} in the build's copy is behind a link out of the build: not written through");
                }
            }
            std::fs::write(&p, text)?;
        }
        Ok(Some(copy))
    }
}

impl Drop for VersionedBuild {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The build's tree for a build in a copy: its files - a symlinked file or folder inside the build copied as what it
/// points at, a link out of the build (or to a folder above it) kept a link, to where it points - but VCS data,
/// installed packages and bitx's own folders anywhere, and a module's outputs (`target`, `build`, `.gradle`, `.idea`
/// next to its pom or build script, not a package or resource folder of those names). `root`: the build's real path;
/// `seen`: the folders being copied above this one, by their real paths (a link back up isn't followed again; a folder
/// reached twice through links is copied at both places).
fn copy_build_tree(from: &Path, to: &Path, root: &Path, seen: &mut Vec<PathBuf>, depth: usize) -> Result<()> {
    let real = std::fs::canonicalize(from).unwrap_or_else(|_| from.to_path_buf());
    if depth > 64 || seen.contains(&real) {
        return Ok(());
    }
    seen.push(real);
    std::fs::create_dir_all(to)?;
    let module_root = from.join(POM).is_file() || gradle_build_file(from).is_some() || gradle_settings(from).is_some();
    for e in std::fs::read_dir(from)?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if matches!(name.as_str(), ".git" | "node_modules" | ".bit" | ".bitx-core-build") || (module_root && matches!(name.as_str(), "target" | "build" | ".gradle" | ".idea")) {
            continue;
        }
        let path = e.path();
        let dest = to.join(&name);
        let Ok(own) = std::fs::symlink_metadata(&path) else { continue };
        if own.file_type().is_symlink() {
            match std::fs::canonicalize(&path) {
                Ok(target) if target.starts_with(root) => {}
                // (out of the build, or dangling: a link in the copy too, never what it points at copied)
                target => {
                    let to_link = match target {
                        Ok(t) => t,
                        Err(_) => std::fs::read_link(&path)?,
                    };
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(&to_link, &dest)?;
                    #[cfg(not(unix))]
                    let _ = to_link;
                    continue;
                }
            }
        }
        // (std::fs::metadata follows a link inside the build: what it points at is copied)
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.is_dir() {
            copy_build_tree(&path, &dest, root, seen, depth + 1)?;
        } else if meta.is_file() {
            std::fs::copy(&path, &dest)?;
        }
    }
    seen.pop();
    Ok(())
}

/// The builds Gradle settings include (`includeBuild("build-logic")`, `includeBuild 'plugins'`), by their paths.
fn included_builds(settings: &str) -> Vec<String> {
    let code = strip_comments(settings);
    let mut out = Vec::new();
    let mut rest = code.as_str();
    while let Some(i) = rest.find("includeBuild") {
        let after = &rest[i + "includeBuild".len()..];
        rest = after;
        let args: String = match after.trim_start().strip_prefix('(') {
            Some(a) => a[..a.find(')').unwrap_or(a.len())].to_string(),
            None => after.lines().next().unwrap_or_default().to_string(),
        };
        if let Some(p) = quoted(&args).into_iter().next() {
            let p = normalize(&p);
            if !p.is_empty() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// The build tool's command at `root` (its wrapper first), for a command bitx runs on a module's behalf.
pub fn command(root: &Path, t: BuildTool) -> Result<Command> {
    tool(root, t)
}

/// Gradle task paths for `dirs` (relative to the build root).
pub fn tasks(root: &Path, dirs: &[String], task: &str) -> Vec<String> {
    gradle_tasks(root, dirs, task)
}

/// Whether a Gradle project applies (or configures) the application plugin: `gradle run` runs it.
pub fn applies_application(dir: &Path) -> bool {
    let Some(build) = gradle_build_file(dir).and_then(|p| std::fs::read_to_string(p).ok()) else { return false };
    gradle_plugins(&build).iter().any(|p| p == "application" || p == "org.springframework.boot") || build.lines().any(|l| l.trim_start().starts_with("application {") || l.trim_start().starts_with("application{"))
}

/// The module's main class (`com.acme.Cli`; a Kotlin file's top-level `main`: `com.acme.CliKt`), from its main file.
pub fn main_class(dir: &Path) -> Option<String> {
    let main = main_file(dir);
    let src = std::fs::read_to_string(dir.join(&main)).ok()?;
    if !(src.contains("static void main(") || src.contains("fun main(")) {
        return None;
    }
    let stem = main.rsplit('/').next()?.rsplit_once('.')?.0.to_string();
    let class = if main.ends_with(".kt") { format!("{stem}Kt") } else { stem };
    Some(match declared_package(&src) {
        Some(pkg) if !pkg.is_empty() => format!("{pkg}.{class}"),
        _ => class,
    })
}

/// The build a module builds through: the workspace root's when it has one (a pom or a Gradle build), else the
/// nearest Gradle settings above the module, else its topmost pom - a Java build in a folder of a polyglot repository
/// (`backend/`), or a sign's layout of one (`repo/`).
pub fn build_root(ws_root: &Path, module: &Path) -> Option<PathBuf> {
    if root_tool(ws_root).is_some() {
        return Some(ws_root.to_path_buf());
    }
    let mut topmost = None;
    for anc in module.ancestors() {
        if same_path(anc, ws_root) || !anc.starts_with(ws_root) {
            break;
        }
        if gradle_settings(anc).is_some() {
            return Some(anc.to_path_buf());
        }
        if anc.join(POM).is_file() {
            topmost = Some(anc.to_path_buf());
        }
    }
    topmost
}

/// The modules (`dirs`, from the workspace root) by the build each builds through: (its root, the modules' paths
/// from it, their paths from the workspace root).
pub fn by_build_root(ws_root: &Path, dirs: &[String]) -> Vec<(PathBuf, Vec<String>, Vec<String>)> {
    let mut out: Vec<(PathBuf, Vec<String>, Vec<String>)> = Vec::new();
    for d in dirs {
        let abs = ws_root.join(d);
        let Some(root) = build_root(ws_root, &abs) else { continue };
        let rel = abs.strip_prefix(&root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        let rel = if rel.is_empty() { ".".to_string() } else { rel };
        match out.iter_mut().find(|(r, _, _)| *r == root) {
            Some((_, rels, origs)) => {
                rels.push(rel);
                origs.push(d.clone());
            }
            None => out.push((root, vec![rel], vec![d.clone()])),
        }
    }
    out
}

/// A pom's `<parent><relativePath>` (Maven's default `../pom.xml`; an empty one: none in the repository), when it
/// has a parent.
fn parent_relative_path(src: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(src).ok()?;
    let parent = child(doc.root_element(), "parent")?;
    match child(parent, "relativePath") {
        Some(n) => Some(n.text().unwrap_or_default().trim().to_string()).filter(|p| !p.is_empty()),
        None => Some("../pom.xml".into()),
    }
}

/// A file no version records as it is (`rel` from a build's root): Gradle's `gradle.properties` - where a build keeps
/// its signing and publishing passwords; a graph records only what [`public_properties`] keeps of the root one - and
/// anything in a `.gradle` folder (Gradle's project cache, `~/.gradle`).
pub fn private_build_file(rel: &str) -> bool {
    let rel = rel.replace('\\', "/");
    rel.split('/').any(|s| s == ".gradle") || rel.rsplit('/').next() == Some("gradle.properties")
}

/// A gradle.properties as a version may record it: only the keys the build's recorded scripts (`scripts`: the root and
/// included builds' build scripts, settings and build logic sources) read ([`script_reads`]) - and a few
/// settings any build may take (`org.gradle.caching` / `parallel` / `configuration-cache` / `daemon`, `kotlin.*`,
/// `android.*` but `android.injected.*`, `VERSION_NAME`, `GROUP`, `POM_*`). Of those, never a key that may name a
/// secret (a password, token, key, credential, signing or store setting ...) nor a value that looks like one (a URL with
/// a user and password or a token query, a `-D...password=` JVM argument, a known token's prefix, a long random
/// string); never `org.gradle.java.home` (a machine's path) and `org.gradle.jvmargs` only when its value passes.
/// Comments are dropped (they may say anything). None when nothing is left.
pub fn public_properties(src: &str, scripts: &[(String, String)]) -> Option<String> {
    let mut out = String::new();
    for entry in properties_entries(src) {
        if property_recordable(&entry.key, &entry.value, scripts) {
            out.push_str(&entry.raw);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// A gradle.properties entry: its key and value as Java reads them (escapes decoded, continuation lines joined), and
/// its lines as written.
struct PropertyEntry {
    key: String,
    value: String,
    raw: String,
}

/// The entries of a Java properties file (comments and blank lines skipped).
fn properties_entries(src: &str) -> Vec<PropertyEntry> {
    let mut out = Vec::new();
    let mut lines = src.split_inclusive('\n').peekable();
    while let Some(first) = lines.next() {
        let t = first.trim_start_matches([' ', '\t', '\x0c']);
        if t.trim().is_empty() || t.starts_with('#') || t.starts_with('!') {
            continue;
        }
        // a logical line: continued while it ends with an odd number of backslashes
        let mut raw = first.to_string();
        let mut logical = t.trim_end_matches(['\r', '\n']).to_string();
        let continues = |s: &str| s.chars().rev().take_while(|c| *c == '\\').count() % 2 == 1;
        while continues(&logical) {
            logical.pop();
            let Some(next) = lines.next() else { break };
            raw.push_str(next);
            logical.push_str(next.trim_start_matches([' ', '\t', '\x0c']).trim_end_matches(['\r', '\n']));
        }
        if !raw.ends_with('\n') {
            raw.push('\n');
        }
        let (key, rest) = unescape_until_separator(&logical);
        let rest = rest.trim_start_matches([' ', '\t', '\x0c']);
        let rest = rest.strip_prefix(['=', ':']).unwrap_or(rest).trim_start_matches([' ', '\t', '\x0c']);
        let value = unescape_all(rest);
        out.push(PropertyEntry { key, value, raw });
    }
    out
}

/// A properties key: decoded up to its first unescaped separator (`=`, `:` or whitespace); the rest of the line.
fn unescape_until_separator(s: &str) -> (String, &str) {
    let mut key = String::new();
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        match c {
            '\\' => {
                let Some((_, e)) = it.next() else { break };
                match e {
                    'u' => {
                        let hex: String = (0..4).filter_map(|_| it.next().map(|(_, h)| h)).collect();
                        if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                            key.push(ch);
                        }
                    }
                    't' => key.push('\t'),
                    'n' => key.push('\n'),
                    'r' => key.push('\r'),
                    'f' => key.push('\x0c'),
                    other => key.push(other),
                }
            }
            '=' | ':' | ' ' | '\t' | '\x0c' => return (key, &s[i..]),
            c => key.push(c),
        }
    }
    (key, "")
}

/// A properties value, its escapes decoded.
fn unescape_all(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('u') => {
                let hex: String = it.by_ref().take(4).collect();
                if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                }
            }
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

/// Whether a gradle.properties entry may be recorded ([`public_properties`]).
fn property_recordable(key: &str, value: &str, scripts: &[(String, String)]) -> bool {
    if key.is_empty() || key == "org.gradle.java.home" || secret_key(key) || secret_value(value) {
        return false;
    }
    let fixed = matches!(key, "org.gradle.caching" | "org.gradle.parallel" | "org.gradle.configuration-cache" | "org.gradle.daemon" | "org.gradle.jvmargs" | "VERSION_NAME" | "GROUP")
        || key.starts_with("kotlin.")
        || key.starts_with("POM_")
        || (key.starts_with("android.") && !key.starts_with("android.injected."));
    fixed || scripts.iter().filter(|(name, _)| build_logic_file(name)).any(|(name, src)| script_reads(src, key, name.ends_with(".gradle") || name.ends_with(".groovy")))
}

/// Whether a recorded root build file is build logic that may read a project property: a build script or settings
/// (`*.gradle`, `*.gradle.kts`), or a Kotlin / Groovy source of buildSrc or an included build - never a README, a
/// version catalog or a resource.
fn build_logic_file(name: &str) -> bool {
    name.ends_with(".gradle") || name.ends_with(".gradle.kts") || ((name.ends_with(".kt") || name.ends_with(".groovy")) && name.contains('/'))
}

/// Whether a build script reads the property `key`, in a reading context: `property("X")`, `findProperty("X")`,
/// `providers.gradleProperty("X")`, `hasProperty("X")`, `getProperty("X")`, `extra["X"]` / `ext["X"]` /
/// `properties["X"]`, `project.X` / `rootProject.X`, a Kotlin delegate (`val X: String by project`, `by extra`,
/// `by rootProject`, `by settings`), and in Groovy `$X` / `${X}` and a bare name ([`groovy_bare_read`]).
fn script_reads(src: &str, key: &str, groovy: bool) -> bool {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    const CALLS: &[&str] = &["property(", "findProperty(", "gradleProperty(", "hasProperty(", "getProperty(", "extra[", "ext[", "properties[", "extra.get(", "ext.get("];
    for q in ['"', '\''] {
        let needle = format!("{q}{key}{q}");
        let mut from = 0;
        while let Some(i) = src[from..].find(&needle).map(|i| i + from) {
            from = i + needle.len();
            let before = src[..i].trim_end();
            if CALLS.iter().any(|c| before.ends_with(c)) {
                return true;
            }
        }
    }
    if !key.chars().all(|c| ident(c) || c == '.') {
        return false;
    }
    // Kotlin delegates: the property's name is the val's
    for line in src.lines() {
        let l = line.trim();
        if !["by project", "by extra", "by rootProject", "by settings"].iter().any(|d| l.contains(d)) {
            continue;
        }
        if let Some(rest) = l.split("val ").nth(1) {
            let name: String = rest.chars().take_while(|c| ident(*c)).collect();
            if name == key {
                return true;
            }
        }
    }
    let mut from = 0;
    while let Some(i) = src[from..].find(key).map(|i| i + from) {
        from = i + key.len();
        if src[i + key.len()..].chars().next().is_some_and(|c| ident(c) || c == '.') {
            continue;
        }
        let before = &src[..i];
        if before.ends_with("project.") && !before.trim_end_matches("project.").ends_with(|c: char| ident(c)) {
            return true;
        }
        if before.ends_with("rootProject.") {
            return true;
        }
        if groovy && (before.ends_with("${") || (before.ends_with('$') && !before.ends_with("\\$"))) {
            return true;
        }
    }
    groovy && groovy_bare_read(src, key)
}

/// Whether a Groovy script reads the project property `key` by its bare name (`versionCode VERSION_CODE`,
/// `compileSdkVersion COMPILE_SDK`, `version = VERSION_NAME`): a plain identifier, a whole word outside strings and
/// comments, not a member (`x.KEY`), a declaration (`def KEY`, `String KEY`), an assignment to it (`KEY = `), a call
/// (`KEY(`) or a block (`KEY {`).
fn groovy_bare_read(src: &str, key: &str) -> bool {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if !key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') || !key.chars().all(ident) {
        return false;
    }
    let code = groovy_code(src);
    let mut from = 0;
    while let Some(i) = code[from..].find(key).map(|i| i + from) {
        from = i + key.len();
        let (before, after) = (&code[..i], &code[i + key.len()..]);
        if before.ends_with(ident) || after.starts_with(ident) {
            continue;
        }
        let prev = before.trim_end();
        if prev.ends_with('.') || prev.ends_with('$') {
            continue;
        }
        let prev_word: String = prev.chars().rev().take_while(|c| ident(*c)).collect::<Vec<_>>().into_iter().rev().collect();
        let declares = matches!(prev_word.as_str(), "def" | "var" | "final" | "static" | "private" | "public" | "protected" | "int" | "long" | "short" | "byte" | "float" | "double" | "boolean" | "char" | "void")
            || prev_word.starts_with(|c: char| c.is_ascii_uppercase());
        if declares {
            continue;
        }
        let next = after.trim_start();
        if (next.starts_with('=') && !next.starts_with("==")) || next.starts_with('(') || next.starts_with('{') {
            continue;
        }
        return true;
    }
    false
}

/// A Groovy script with its comments and string literals blanked (their length kept).
fn groovy_code(src: &str) -> String {
    let b: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < b.len() {
        let rest = |i: usize, n: usize| b[i..].iter().take(n).collect::<String>();
        if rest(i, 2) == "//" {
            while i < b.len() && b[i] != '\n' {
                out.push(' ');
                i += 1;
            }
        } else if rest(i, 2) == "/*" {
            while i < b.len() && rest(i, 2) != "*/" {
                out.push(if b[i] == '\n' { '\n' } else { ' ' });
                i += 1;
            }
            for _ in 0..2.min(b.len() - i) {
                out.push(' ');
                i += 1;
            }
        } else if b[i] == '"' || b[i] == '\'' {
            let q = b[i];
            let triple = rest(i, 3) == q.to_string().repeat(3);
            let close = if triple { q.to_string().repeat(3) } else { q.to_string() };
            let open = close.chars().count();
            for _ in 0..open {
                out.push(' ');
                i += 1;
            }
            while i < b.len() && !(b[i..].iter().take(open).collect::<String>() == close) {
                if b[i] == '\\' && i + 1 < b.len() {
                    out.push_str("  ");
                    i += 2;
                    continue;
                }
                if b[i] == '\n' && !triple {
                    break;
                }
                out.push(if b[i] == '\n' { '\n' } else { ' ' });
                i += 1;
            }
            for _ in 0..open.min(b.len() - i) {
                out.push(' ');
                i += 1;
            }
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// Whether a properties key may name a secret: by its words (`GH_PAT`, `githubPat`, `gpr.pat`, `mavenPw`), or by a
/// word it contains anywhere (`ossrhPassword`, `RELEASE_STORE_FILE`).
fn secret_key(key: &str) -> bool {
    const ANYWHERE: &[&str] = &[
        "pass", "pwd", "secret", "token", "credential", "cred", "auth", "login", "user", "private", "cert", "ossrh", "sonatype", "mavencentral", "nexus", "repository", "bearer", "jwt", "dsn",
        "webhook", "cookie", "session", "salt", "hmac", "seed", "store", "sign", "apikey", "access", "connection",
    ];
    const WORDS: &[&str] = &["pat", "pw", "key", "keys", "otp", "pin"];
    let lower = key.to_ascii_lowercase();
    if ANYWHERE.iter().any(|s| lower.contains(s)) {
        return true;
    }
    // words: split on punctuation and camelCase
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in key.chars() {
        if !c.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words.iter().any(|w| WORDS.contains(&w.as_str()) || w.starts_with("key"))
}

/// Whether a properties value looks like a secret: a URL with any user info or a token in its query, a webhook or
/// error-reporting endpoint, a JVM argument setting a password, token, secret, key or user, a known token's prefix (in
/// any segment of a URL or path), a private key, a UUID, or a long random string.
fn secret_value(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    // any user info in a URL (`scheme://user:password@host`, `https://<token>@github.com`, Sentry's `<key>@...`)
    let mut rest = value;
    while let Some(i) = rest.find("://") {
        let after = &rest[i + 3..];
        let auth = &after[..after.find(['/', ' ', '\t', '?', '#']).unwrap_or(after.len())];
        if auth.rfind('@').is_some_and(|at| at > 0) {
            return true;
        }
        rest = after;
    }
    // a webhook or error-reporting endpoint carries its secret in its path
    for host in ["hooks.slack.com/", "discord.com/api/webhooks/", "discordapp.com/api/webhooks/", "ingest.sentry.io", "webhook.office.com/", "chat.googleapis.com/"] {
        if lower.contains(host) {
            return true;
        }
    }
    for q in ["token=", "access_token=", "key=", "apikey=", "api_key=", "secret=", "password=", "passwd=", "auth=", "sig=", "signature="] {
        if lower.contains(&format!("?{q}")) || lower.contains(&format!("&{q}")) {
            return true;
        }
    }
    // `-Dsigning.password=...`
    for arg in lower.split_whitespace() {
        if let Some(def) = arg.strip_prefix("-d") {
            let name = def.split('=').next().unwrap_or_default();
            let words: Vec<&str> = name.split(|c: char| !c.is_ascii_alphanumeric()).collect();
            if def.contains('=') && (["pass", "pwd", "token", "secret", "key", "cred", "auth", "user"].iter().any(|s| name.contains(s)) || words.contains(&"pw")) {
                return true;
            }
        }
    }
    const PREFIXES: &[&str] = &[
        "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "glpat-", "gldt-", "glptt-", "akia", "asia", "agpa", "aroa", "xoxb-", "xoxp-", "xoxa-", "xoxs-", "xoxe-", "xapp-", "npm_", "sk-",
        "sk_live_", "sk_test_", "rk_live_", "rk_test_", "pk_live_", "whsec_", "aiza", "ya29", "gocspx-", "apa91b", "dop_v1_", "doo_v1_", "hf_", "pypi-", "shpat_", "shpss_", "pul-", "glsa_",
        "nrak-", "sg.", "sq0atp-", "sq0csp-", "ntn_", "secret_", "lin_api_", "atatt", "dckr_pat_", "sntrys_", "figd_", "pat-na1-",
    ];
    if lower.contains("-----begin") || value.split_whitespace().any(|t| t.starts_with("SG.") && t.len() > 40) {
        return true;
    }
    // a JWT (`eyJ….….…`) anywhere, and base64 runs - `+`, `/` and `=` are a token's characters there (an Azure storage
    // key, AWS's secret access key): a random-looking run of 20+ is a key
    if jwt_like(value) || base64_runs(value).iter().any(|r| base64_secret(r)) {
        return true;
    }
    // every token - and every segment of a URL or path - checked
    let tokens = value.split(|c: char| c.is_whitespace() || matches!(c, '=' | ',' | ';' | '"' | '\'' | '(' | ')'));
    for tok in tokens {
        let segments = std::iter::once(tok).chain(tok.split(['/', ':', '@', '.', '?', '&', '#']));
        for seg in segments.filter(|s| !s.is_empty()) {
            let t = seg.to_ascii_lowercase();
            if PREFIXES.iter().any(|p| t.starts_with(p) && seg.len() >= p.len() + 8) || (t.starts_with("eyj") && seg.len() >= 20) {
                return true;
            }
            if random_string(seg) {
                return true;
            }
        }
        if uuid_like(tok) {
            return true;
        }
    }
    false
}

/// Whether a string holds a JWT: `eyJ` then three base64url parts separated by dots.
fn jwt_like(s: &str) -> bool {
    let mut at = 0;
    while let Some(i) = s[at..].find("eyJ") {
        let start = at + i;
        at = start + 3;
        let tok: String = s[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '=')).collect();
        let parts: Vec<&str> = tok.split('.').collect();
        if parts.len() >= 3 && parts[0].len() >= 10 && parts[1].len() >= 4 {
            return true;
        }
    }
    false
}

/// The runs of base64 (and base64url) characters in a string, 20 long or more, with their `=` padding.
fn base64_runs(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        let body = cur.trim_end_matches('=');
        if body.len() >= 20 && cur.len() - body.len() <= 2 {
            out.push(cur.clone());
        }
        cur.clear();
    };
    for c in s.chars() {
        let pad = c == '=' && !cur.is_empty() && cur.trim_end_matches('=').len() >= 20;
        if c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '_' | '-') && !cur.ends_with('=') || pad {
            cur.push(c);
        } else {
            flush(&mut cur, &mut out);
        }
    }
    flush(&mut cur, &mut out);
    out
}

/// A base64 run that is a key: upper case, lower case and digits mixed - a random key's, never a path of words
/// (`org/gradle/api`), a package name or a version - with base64's own marks (`+`, padding); or, without them, at a
/// random string's entropy: a run split by `/`s judged whole unless it's a path ([`path_like`]), and in a path each part
/// 20+ long that is neither a word nor a name ([`name_like`]); one without a `/` when 32+ long (`Kotlin2JsCompilerPlugin`,
/// `MyCompanyAndroidSDK2024` are names). When in doubt it's a secret: a dropped key breaks a build with a note naming
/// it, a recorded one leaks.
fn base64_secret(run: &str) -> bool {
    let body = run.trim_end_matches('=');
    let mixed = |t: &str| t.chars().any(|c| c.is_ascii_uppercase()) && t.chars().any(|c| c.is_ascii_lowercase()) && t.chars().any(|c| c.is_ascii_digit());
    if !mixed(body) {
        return false;
    }
    if body.contains('+') || run.ends_with('=') {
        return true;
    }
    let entropy = |t: &str| -> f64 {
        let mut counts = std::collections::HashMap::new();
        for c in t.chars() {
            *counts.entry(c).or_insert(0usize) += 1;
        }
        let n = t.len() as f64;
        counts.values().map(|&k| { let p = k as f64 / n; -p * p.log2() }).sum()
    };
    if !body.contains('/') {
        return body.len() >= 32 && entropy(body) >= 3.5;
    }
    if !path_like(body) {
        return entropy(body) >= 3.5;
    }
    body.split('/').any(|p| p.len() >= 20 && !path_word(p) && !name_like(p) && mixed(p) && entropy(p) >= 3.5)
}

/// A word of a path: lower case, capitalised or camel case (`kotlin`, `JetBrains`), or a name of such words and digits
/// joined by `-`, `_` or `.` (`Java_Temurin-Hotspot_jdk`) - never mixed case with digits (`Ab3dE7fGh1jK2LmN`) nor case
/// changing at random (`wJalrXUtnFEMI`).
fn path_word(p: &str) -> bool {
    // (`Jet`, `Brains`: a capital then lower case, or lower case alone)
    let humps = |w: &str| -> bool {
        let b = w.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i].is_ascii_uppercase() {
                i += 1;
            }
            let start = i;
            while i < b.len() && b[i].is_ascii_lowercase() {
                i += 1;
            }
            if i == start {
                return false;
            }
        }
        !b.is_empty()
    };
    let piece = |p: &str| !p.is_empty() && (p.chars().all(|c| c.is_ascii_digit()) || humps(p));
    if p.contains(['-', '_', '.']) { p.split(['-', '_', '.']).filter(|x| !x.is_empty()).all(piece) } else { humps(p) }
}

/// A name of words, acronyms and numbers run together (`MyCompanyAndroidSDK2024`, `Kotlin2JsCompilerPlugin`): its runs
/// - a capitalised or lower-case word, an acronym, a number - 3.5 characters long or more on average, where a random
/// string's change class every one or two characters.
fn name_like(p: &str) -> bool {
    let b: Vec<u8> = p.bytes().filter(|c| c.is_ascii_alphanumeric()).collect();
    let (mut runs, mut i) = (0usize, 0usize);
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_digit() {
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
        } else if c.is_ascii_lowercase() {
            while i < b.len() && b[i].is_ascii_lowercase() {
                i += 1;
            }
        } else {
            let start = i;
            while i < b.len() && b[i].is_ascii_uppercase() {
                i += 1;
            }
            // (`SDKVersion`: the acronym, then `Version` - its capital starts the word)
            if i < b.len() && b[i].is_ascii_lowercase() {
                if i - start > 1 {
                    runs += 1;
                }
                while i < b.len() && b[i].is_ascii_lowercase() {
                    i += 1;
                }
            }
        }
        runs += 1;
    }
    runs > 0 && b.len() as f64 / runs as f64 >= 3.5
}

/// Whether a run split by `/`s is a path: of its parts 4+ long, at least as many words ([`path_word`]) as not.
fn path_like(run: &str) -> bool {
    let long: Vec<&str> = run.split('/').filter(|p| p.len() >= 4).collect();
    let words = long.iter().filter(|p| path_word(p)).count();
    words > 0 && words * 2 >= long.len()
}

/// Whether a string holds a UUID (`8-4-4-4-12` hex digits): the form of many API keys.
fn uuid_like(s: &str) -> bool {
    let b = s.as_bytes();
    (0..b.len().saturating_sub(35)).any(|i| {
        let w = &s[i..i + 36];
        w.char_indices().all(|(j, c)| if matches!(j, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
    })
}

/// A long string of random-looking characters: 32+ hex digits; or 24+ of `[A-Za-z0-9_-]` of at least two kinds (upper
/// case, lower case, digits, `_` / `-`), with a digit unless 32+ long, at a high entropy for its alphabet.
fn random_string(tok: &str) -> bool {
    let t = tok.trim_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'));
    if t.len() < 24 || !t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return false;
    }
    // 32+ hex digits: a key, whatever its entropy (a random 32-digit one can repeat enough to look low)
    let hex = t.chars().all(|c| c.is_ascii_hexdigit());
    if hex && t.len() >= 32 {
        return true;
    }
    let classes = [t.chars().any(|c| c.is_ascii_uppercase()), t.chars().any(|c| c.is_ascii_lowercase()), t.chars().any(|c| c.is_ascii_digit()), t.chars().any(|c| c == '_' || c == '-')];
    // (a digit, or a long one: words joined - `HeapDumpOnOutOfMemoryError`, `kotlin-gradle-plugin-api` - aren't keys)
    if classes.iter().filter(|c| **c).count() < 2 || !(classes[2] || t.len() >= 32) {
        return false;
    }
    let mut counts = std::collections::HashMap::new();
    for c in t.chars() {
        *counts.entry(c).or_insert(0usize) += 1;
    }
    let n = t.len() as f64;
    let entropy: f64 = counts
        .values()
        .map(|&k| {
            let p = k as f64 / n;
            -p * p.log2()
        })
        .sum();
    // (the threshold scaled to the alphabet: hex digits and base32 can't reach a 62-letter one's)
    let base32 = t.chars().all(|c| c.is_ascii_uppercase() || ('2'..='7').contains(&c)) || t.chars().all(|c| c.is_ascii_lowercase() || ('2'..='7').contains(&c));
    let threshold = if hex { 3.0 } else if base32 { 3.2 } else { 3.5 };
    entropy >= threshold
}

/// Which of a build's root files a version may record: inside the root (a symlink's target too), never a private
/// one ([`private_build_file`]), Gradle's user home or a file the workspace ignores - by the rules its file listing
/// applies, in a git repository or not (the root .bitignore / .gitignore, `ignoredFiles`, Bit's own lists), and by
/// each folder's own .bitignore / .gitignore between the root and the file.
struct BuildFileFilter {
    root: PathBuf,
    root_c: PathBuf,
    ignore: Option<crate::workspace::files::WorkspaceIgnore>,
    gradle_home: Option<PathBuf>,
}

impl BuildFileFilter {
    fn new(root: &Path) -> Self {
        let gradle_home = std::env::var_os("GRADLE_USER_HOME").map(PathBuf::from).unwrap_or_else(|| crate::platform::home_dir().join(".gradle"));
        Self {
            root: root.to_path_buf(),
            root_c: root.canonicalize().unwrap_or_else(|_| root.to_path_buf()),
            // (rules it can't read: nothing is recorded - the workspace's file listing fails on them too)
            ignore: crate::workspace::files::WorkspaceIgnore::new(root, false).ok(),
            gradle_home: gradle_home.canonicalize().ok(),
        }
    }

    /// `path`'s key (its path from the root) when a version may record it.
    fn key(&self, path: &Path) -> Option<String> {
        self.key_of(path, false)
    }

    /// The root gradle.properties' key, when a version may record what [`public_properties`] keeps of it: as any root
    /// build file's (inside the root - a symlink's target too - never in Gradle's user home, not ignored).
    fn root_properties_key(&self) -> Option<String> {
        self.key_of(&self.root.join("gradle.properties"), true).filter(|k| k == "gradle.properties")
    }

    fn key_of(&self, path: &Path, root_properties: bool) -> Option<String> {
        let rel = path.strip_prefix(&self.root).ok()?.to_string_lossy().replace('\\', "/");
        let canonical = path.canonicalize().ok()?;
        let private = private_build_file(&rel) && !(root_properties && rel == "gradle.properties");
        if rel.is_empty() || private || !canonical.starts_with(&self.root_c) || self.gradle_home.as_ref().is_some_and(|h| canonical.starts_with(h)) {
            return None;
        }
        if self.ignore.as_ref().is_none_or(|i| i.is_ignored(&rel)) {
            return None;
        }
        // (the folders' own ignore files, as a component's: its .bitignore, else its .gitignore)
        let mut d = path.parent();
        while let Some(dir) = d {
            if dir == self.root || !dir.starts_with(&self.root) {
                break;
            }
            let own = [".bitignore", ".gitignore"].iter().map(|f| dir.join(f)).find(|p| p.is_file());
            if let Some(own) = own {
                let mut b = ignore::gitignore::GitignoreBuilder::new(dir);
                if b.add(&own).is_some() {
                    return None;
                }
                let Ok(g) = b.build() else { return None };
                if g.matched_path_or_any_parents(path.strip_prefix(dir).ok()?, false).is_ignore() {
                    return None;
                }
            }
            d = dir.parent();
        }
        Some(rel)
    }
}

/// The root gradle.properties as a version records it ([`public_properties`]): what the recorded root files
/// (`recorded`) and the build scripts of the modules laid out (`modules`: their folders) read. None when it may not be
/// recorded or nothing is left.
fn root_properties(root: &Path, filter: &BuildFileFilter, recorded: &[(String, String)], modules: &[&str]) -> Option<(String, String)> {
    let key = filter.root_properties_key()?;
    let src = std::fs::read_to_string(root.join(&key)).ok()?;
    let mut scripts: Vec<(String, String)> = recorded.iter().filter(|(k, _)| *k != key).cloned().collect();
    scripts.extend(module_scripts(root, modules, &|_| None));
    // (the scripts the root build applies - `apply from: 'gradle/publish.gradle'` - read them too)
    let applied: Vec<String> = scripts.iter().filter(|(k, _)| !k.contains('/')).flat_map(|(_, src)| applied_scripts(src)).collect();
    for rel in applied {
        let path = root.join(&rel);
        if let (Some(k), Ok(src)) = (filter.key(&path), std::fs::read_to_string(&path)) {
            if !scripts.iter().any(|(s, _)| *s == k) {
                scripts.push((k, src));
            }
        }
    }
    public_properties(&src, &scripts).map(|p| (key, p))
}

/// The local scripts a build script applies: `apply from: 'x.gradle'`, `apply(from = "x.gradle.kts")` (not a URL).
fn applied_scripts(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(i) = rest.find("from") {
        let after = rest[i + 4..].trim_start();
        let before = rest[..i].trim_end();
        rest = &rest[i + 4..];
        if !(before.ends_with("apply") || before.ends_with("apply(")) {
            continue;
        }
        let Some(mut v) = after.strip_prefix(':').or_else(|| after.strip_prefix('=')).map(str::trim_start) else { continue };
        // (`file("…")`, `rootProject.file("…")`, `project.file("…")`: the same path)
        for f in ["rootProject.file(", "project.file(", "file("] {
            if let Some(r) = v.strip_prefix(f) {
                v = r.trim_start();
                break;
            }
        }
        let Some(q) = v.chars().next().filter(|c| *c == '"' || *c == '\'') else { continue };
        let Some(end) = v[1..].find(q) else { continue };
        let mut p = &v[1..1 + end];
        // (`$rootDir/gradle/x.gradle`: from the root, where these scripts are)
        for root_ref in ["${rootDir}/", "$rootDir/", "${rootProject.projectDir}/", "$rootProject.projectDir/", "${project.rootDir}/", "$project.rootDir/"] {
            if let Some(r) = p.strip_prefix(root_ref) {
                p = r;
                break;
            }
        }
        if !p.contains("://") && !p.contains('$') && (p.ends_with(".gradle") || p.ends_with(".gradle.kts")) {
            out.push(normalize(p));
        }
    }
    out
}

/// The build scripts of the modules at `dirs` (not the root's), by their paths from the root: as `edited` has them,
/// else as they are.
fn module_scripts(root: &Path, dirs: &[&str], edited: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for d in dirs.iter().map(|d| normalize(d)).filter(|d| !d.is_empty() && d != ".") {
        let Some(file) = gradle_build_file(&root.join(&d)) else { continue };
        let key = format!("{d}/{}", file.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default());
        if let Some(src) = edited(&key).or_else(|| std::fs::read_to_string(&file).ok()) {
            out.push((key, src));
        }
    }
    out
}

/// The build files a module needs from outside its own directory, by their paths from the root: Maven's poms from
/// the root down to the module and its `<parent>` chain (by relativePath); Gradle's settings, root build script and
/// version catalogs, its included builds' files, and of the root gradle.properties only what [`public_properties`]
/// keeps (never another gradle.properties). Never a file the workspace ignores ([`BuildFileFilter`]): the graph is
/// uploaded with the version.
pub fn root_build_files(root: &Path, dir: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let filter = BuildFileFilter::new(root);
    let add = |out: &mut Vec<(String, String)>, path: &Path| {
        if let Some(r) = filter.key(path) {
            if !out.iter().any(|(k, _)| *k == r) {
                if let Ok(src) = std::fs::read_to_string(path) {
                    out.push((r, src));
                }
            }
        }
    };
    match root_tool(root) {
        Some(BuildTool::Maven) => {
            let module = root.join(dir);
            // the poms above the module, up to the root
            let mut a = module.parent();
            while let Some(d) = a {
                if d.join(POM).is_file() {
                    add(&mut out, &d.join(POM));
                }
                if same_path(d, root) {
                    break;
                }
                a = d.parent();
            }
            // its parent chain, wherever relativePath puts it in the repository
            let mut pom = module.join(POM);
            for _ in 0..16 {
                let Some(rp) = std::fs::read_to_string(&pom).ok().and_then(|s| parent_relative_path(&s)) else { break };
                let target = pom.parent().unwrap_or(root).join(&rp);
                let target = if target.is_dir() { target.join(POM) } else { target };
                let Ok(target) = target.canonicalize() else { break };
                if !target.starts_with(root.canonicalize().unwrap_or(root.to_path_buf())) || !target.is_file() {
                    break;
                }
                // (by its path under the root as given: the filter keys paths from it)
                let root_c = root.canonicalize().unwrap_or(root.to_path_buf());
                if let Ok(r) = target.strip_prefix(&root_c) {
                    add(&mut out, &root.join(r));
                }
                pom = target;
            }
        }
        Some(BuildTool::Gradle) => {
            for f in ["settings.gradle.kts", "settings.gradle", "build.gradle.kts", "build.gradle"] {
                if root.join(f).is_file() {
                    add(&mut out, &root.join(f));
                }
            }
            for e in std::fs::read_dir(root.join("gradle")).into_iter().flatten().flatten() {
                if e.file_name().to_string_lossy().ends_with(".versions.toml") {
                    add(&mut out, &e.path());
                }
            }
            // the Gradle version the build's wrapper runs: where it's laid out or imported, the same one builds it
            add(&mut out, &root.join(GRADLE_WRAPPER_PROPERTIES));
            // the builds the settings include (`includeBuild("build-logic")`: convention plugins) and buildSrc:
            // every file of theirs but their outputs
            let settings = gradle_settings(root).unwrap_or_default();
            let mut included: Vec<String> = included_builds(&settings);
            if root.join("buildSrc").is_dir() {
                included.push("buildSrc".into());
            }
            for inc in included {
                let dir = root.join(&inc);
                if !dir.is_dir() || !dir.starts_with(root) {
                    continue;
                }
                // (their .gitignore files outside a git repository too; the filter applies the workspace's rules)
                let walk = ignore::WalkBuilder::new(&dir).hidden(true).git_ignore(true).require_git(false).max_depth(Some(16)).filter_entry(|e| !matches!(e.file_name().to_str(), Some("build" | ".gradle" | "out" | "target"))).build();
                for e in walk.flatten().filter(|e| e.file_type().is_some_and(|t| t.is_file())) {
                    if e.metadata().is_ok_and(|m| m.len() <= 512 * 1024) {
                        add(&mut out, e.path());
                    }
                }
            }
            // the root gradle.properties: only what the scripts recorded read, never what may be a secret
            // ([`public_properties`]) - a file of the root as any other (not a symlink out of it, not in Gradle's
            // user home, not ignored), and no other gradle.properties
            if let Some(public) = root_properties(root, &filter, &out, &[dir]) {
                out.push(public);
            }
        }
        None => {}
    }
    out.sort();
    out
}

/// A Java module's bitx graph (schema `bitx/1`): its directory in the build, the workspace modules it builds with -
/// each `id@version` at its directory - and the root build files it needs ([`root_build_files`]). `bitx sign` lays
/// them out as they are in the repository and builds the module with its own build tool. (Maven and Gradle have no
/// lock: external dependencies resolve from the poms' and build scripts' versions, as the repository's build does.)
pub fn version_graph(root: &Path, dir: &str, id: &str, deps: &[(String, String)]) -> Option<Vec<u8>> {
    // (the root build files of every module it lays out: a dependency under another folder needs that folder's pom)
    let mut files = root_build_files(root, dir);
    for (_, d) in deps.iter().filter(|(_, d)| d != "." ) {
        for f in root_build_files(root, d) {
            if !files.iter().any(|(k, _)| *k == f.0) {
                files.push(f);
            }
        }
    }
    // (the root gradle.properties: what any module laid out reads of it)
    if files.iter().any(|(k, _)| k == "gradle.properties") {
        files.retain(|(k, _)| k != "gradle.properties");
        let dirs: Vec<&str> = std::iter::once(dir).chain(deps.iter().map(|(_, d)| d.as_str())).collect();
        if let Some(p) = root_properties(root, &BuildFileFilter::new(root), &files, &dirs) {
            files.push(p);
        }
    }
    files.sort();
    if files.is_empty() {
        return None;
    }
    let mut packages = serde_json::Map::new();
    let edges: Vec<serde_json::Value> = deps.iter().map(|(_, d)| serde_json::json!({ "id": format!("module:{d}") })).collect();
    packages.insert(format!("module:{dir}"), serde_json::json!({ "component": id, "dir": dir, "dependencies": edges }));
    for (dep, d) in deps {
        packages.insert(format!("module:{d}"), serde_json::json!({ "component": dep, "dir": d }));
    }
    let workspace: serde_json::Map<String, serde_json::Value> = files.into_iter().map(|(k, v)| (k, serde_json::Value::String(v))).collect();
    let graph = serde_json::json!({ "schemaVersion": "bitx/1", "root": format!("module:{dir}"), "packages": packages, "workspace": workspace });
    serde_json::to_vec(&crate::toolchain::canonical(graph)).ok()
}

/// A Java version graph ([`version_graph`]) with its root build files as `edited` has them (a tag's manifest edits,
/// by their keys from `root`), gradle.properties as [`public_properties`] keeps it as ever.
pub fn with_edited_root_files(bytes: Vec<u8>, root: &Path, edited: &dyn Fn(&str) -> Option<String>) -> Vec<u8> {
    let Ok(mut g) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return bytes };
    let mut changed = false;
    // (the scripts as recorded and the laid-out modules' as the tag writes them: what gradle.properties keeps is what
    // they read)
    let mut scripts: Vec<(String, String)> = g["workspace"].as_object().into_iter().flatten().filter(|(k, _)| *k != "gradle.properties").filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect();
    let dirs: Vec<String> = g["packages"].as_object().into_iter().flatten().filter_map(|(_, n)| n["dir"].as_str().map(String::from)).collect();
    scripts.extend(module_scripts(root, &dirs.iter().map(String::as_str).collect::<Vec<_>>(), edited));
    if let Some(files) = g["workspace"].as_object_mut() {
        for (key, v) in files.iter_mut() {
            let Some(new) = edited(key) else { continue };
            let new = if key == "gradle.properties" { public_properties(&new, &scripts).unwrap_or_default() } else { new };
            if v.as_str() != Some(new.as_str()) {
                *v = serde_json::Value::String(new);
                changed = true;
            }
        }
    }
    if !changed {
        return bytes;
    }
    serde_json::to_vec(&crate::toolchain::canonical(g)).unwrap_or(bytes)
}

/// A path a version's graph names, as one that stays inside the folder it's laid out in: relative, `/`-separated,
/// with no `..`, no root and no drive. None for anything else - a Version is data from a scope, and sign writes
/// where it says (Ripple runs it on a CI host).
pub fn contained_path(rel: &str) -> Option<String> {
    let rel = rel.replace('\\', "/");
    if rel.is_empty() || rel.starts_with('/') || rel.contains(':') {
        return None;
    }
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.iter().any(|p| *p == "..") {
        return None;
    }
    Some(if parts.is_empty() { ".".into() } else { parts.join("/") })
}

/// The root build files a Java graph recorded, written into `root` (a sign's workspace, the modules laid out where
/// they are in their repository): each pom's `<module>`s and the Gradle settings' includes kept to the modules that
/// are there, so the build tool builds them and nothing it doesn't have.
pub fn lay_out_root(root: &Path, files: &[(String, String)]) -> Result<()> {
    // (only paths inside the layout: a graph's keys are a scope's data)
    let files: Vec<(String, String)> = files
        .iter()
        .map(|(rel, src)| contained_path(rel).filter(|r| r != ".").map(|r| (r, src.clone())).ok_or_else(|| anyhow::anyhow!("the version's build files name a path outside its layout: {rel}")))
        .collect::<Result<_>>()?;
    let files = &files;
    // (every file first: a pom keeps a module when the module's pom is there - an intermediate one written here too)
    for (rel, src) in files {
        let path = root.join(rel);
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(&path, src)?;
    }
    for (rel, src) in files {
        let path = root.join(rel);
        let dir = path.parent().unwrap_or(root).to_path_buf();
        let name = rel.rsplit('/').next().unwrap_or(rel);
        if name == POM {
            std::fs::write(&path, keep_present_modules(src, &dir))?;
        } else if name.starts_with("settings.gradle") && !rel.contains('/') {
            std::fs::write(&path, keep_present_projects(src, root))?;
        }
    }
    Ok(())
}

/// A pom with only the `<module>` entries whose directory (or pom) is under `dir`.
fn keep_present_modules(src: &str, dir: &Path) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(i) = rest.find("<module>") {
        let Some(j) = rest[i..].find("</module>").map(|j| i + j + "</module>".len()) else { break };
        let module = rest[i + "<module>".len()..j - "</module>".len()].trim();
        out.push_str(&rest[..i]);
        let target = dir.join(module);
        if (target.is_dir() && target.join(POM).is_file()) || (target.is_file() && module.ends_with(".xml")) {
            out.push_str(&rest[i..j]);
        }
        rest = &rest[j..];
    }
    out.push_str(rest);
    out
}

/// Gradle settings with their includes (and the projects' `projectDir` / `name` assignments) replaced by the
/// projects whose directories are under `root`: everything else the settings configure (plugin management,
/// repositories, version catalogs) stays.
fn keep_present_projects(src: &str, root: &Path) -> String {
    let kept: Vec<GradleProject> = gradle_projects(src).into_iter().filter(|p| root.join(&p.dir).is_dir()).collect();
    let mut out = String::new();
    let mut skipping_parens = false;
    let mut skipping_commas = false;
    for line in src.lines() {
        let t = line.trim_start();
        if skipping_parens {
            skipping_parens = !line.contains(')');
            continue;
        }
        if skipping_commas {
            skipping_commas = t.trim_end().ends_with(',');
            continue;
        }
        let is_include = t.strip_prefix("include").is_some_and(|r| r.starts_with(['(', ' ', '\t']));
        if is_include {
            if t.contains('(') && !t.contains(')') {
                skipping_parens = true;
            } else if !t.contains('(') && t.trim_end().ends_with(',') {
                skipping_commas = true;
            }
            continue;
        }
        if t.starts_with("project(") && (t.contains(".projectDir") || t.contains(".name")) {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !kept.is_empty() {
        out.push_str("\n// bitx sign: the modules laid out for this build\n");
    }
    for p in &kept {
        let path = format!(":{}", p.path.replace('/', ":"));
        out.push_str(&format!("include(\"{path}\")\n"));
        if p.dir != p.path {
            out.push_str(&format!("project(\"{path}\").projectDir = file(\"{}\")\n", p.dir));
        }
    }
    out
}

/// A Java graph's layout, when it is one ([`version_graph`]): its root build files, and each module it lays out
/// (`id@version` or the root's bare id) at its directory.
pub fn graph_layout(g: &serde_json::Value) -> Option<(Vec<(String, String)>, Vec<(String, String)>)> {
    let files: Vec<(String, String)> = g["workspace"].as_object()?.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect();
    let root = g["root"].as_str()?;
    g["packages"][root]["dir"].as_str()?;
    // (a module's folder only inside the layout: a graph naming another is not a Java graph sign lays out)
    let modules: Vec<(String, String)> = g["packages"].as_object()?.values().filter_map(|n| Some((n["component"].as_str()?.to_string(), n["dir"].as_str()?.to_string()))).collect();
    if modules.iter().any(|(_, d)| contained_path(d).is_none()) || files.iter().any(|(k, _)| contained_path(k).is_none_or(|r| r == ".")) {
        return None;
    }
    let modules = modules.into_iter().map(|(c, d)| (c, contained_path(&d).unwrap_or_default())).collect();
    Some((files, modules))
}

/// An imported module landing where it was in its own repository: the root build files its graph recorded (`files`,
/// by those same paths) written where they were, those this workspace doesn't have - its parent poms (their
/// `<modules>` only those present here), version catalogs, gradle.properties - so what it inherits resolves as it did.
/// Gradle settings stay this workspace's own (registering the module adds it). What was written.
pub fn bring_root_in_place(root: &Path, files: &[(String, String)]) -> Result<Vec<String>> {
    let mut written = Vec::new();
    for (key, src) in files {
        let Some(rel) = contained_path(key) else { continue };
        let name = rel.rsplit('/').next().unwrap_or(&rel);
        let path = root.join(&rel);
        if name.starts_with("settings.gradle") || path.exists() {
            continue;
        }
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let out = if name == POM { keep_present_modules(src, path.parent().unwrap_or(root)) } else { src.clone() };
        std::fs::write(&path, out)?;
        written.push(rel);
    }
    Ok(written)
}

/// Whether a Java graph's root build files (`files`, [`graph_layout`]) are a Gradle build's.
pub fn is_gradle_layout(files: &[(String, String)]) -> bool {
    files.iter().any(|(k, _)| GRADLE_SETTINGS.contains(&k.as_str()))
}

/// Imported Gradle projects (`modules`: (their folder here, their folder in their build)) made projects of this
/// workspace's Gradle build, their own build files as exported: the root build files their graphs recorded (`files`)
/// written at the root, those it doesn't have - the root build script its projects take their configuration from,
/// version catalogs, gradle.properties, included builds - and each project included in the settings (made from the
/// recorded ones, without their projects, when the workspace has none) at the project path it has in its build
/// (`project(":moshi")` resolves as there), its folder here. What was written or changed.
pub fn bring_gradle_build(root: &Path, files: &[(String, String)], modules: &[(String, String)]) -> Result<(Vec<String>, Vec<String>)> {
    let mut written = bring_root_in_place(root, files)?;
    let mut warnings = Vec::new();
    let Some((name, recorded)) = files.iter().find(|(k, _)| GRADLE_SETTINGS.contains(&k.as_str())) else { return Ok((written, warnings)) };
    let existing = GRADLE_SETTINGS.iter().map(|f| root.join(f)).find(|p| p.is_file());
    let (path, mut text) = match &existing {
        Some(p) => (p.clone(), std::fs::read_to_string(p)?),
        None => (root.join(name), keep_present_projects(recorded, root)),
    };
    let kts = path.extension().is_some_and(|e| e == "kts");
    let projects = gradle_projects(recorded);
    let before = text.clone();
    for (dir, original) in modules {
        if original.is_empty() || original == "." {
            continue;
        }
        let project = projects.iter().find(|p| p.dir == *original).map(|p| p.path.clone()).unwrap_or_else(|| original.clone());
        // (a project of that path already: this one when it's at this folder; another's - a project of this build or
        // of another imported build - never wired to this folder, and said so)
        if let Some(existing) = gradle_projects(&text).into_iter().find(|p| p.path == project) {
            if normalize(&existing.dir) != normalize(dir) {
                warnings.push(format!("{dir} isn't in {}: its project path :{} is {}'s there (include it under another path to build it)", path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default(), project.replace('/', ":"), existing.dir));
            }
            continue;
        }
        let p = format!(":{}", project.replace('/', ":"));
        let lines = if kts { format!("include(\"{p}\")\nproject(\"{p}\").projectDir = file(\"{dir}\")\n") } else { format!("include '{p}'\nproject('{p}').projectDir = file('{dir}')\n") };
        text = format!("{}\n{lines}", text.trim_end());
    }
    if existing.is_none() || text != before {
        std::fs::write(&path, &text)?;
        written.push(path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default());
    }
    Ok((written, warnings))
}

/// An imported Maven module's parent pom, from the root build its graph recorded (`files`, by their paths in the
/// module's repository, where the module was at `original`), written where the module's own `<relativePath>` (Maven's
/// default `../pom.xml`) points from its folder here - its `<modules>` only those present there, its own parent in
/// turn - so the module's pom stays as exported. None when that can't be: no parent in the recorded build, a path
/// leaving the workspace or into a component (`taken`: the workspace's component folders), or another pom there.
/// What was written (empty: the pom there is that parent already).
pub fn bring_parent_in_place(root: &Path, dir: &str, original: &str, files: &[(String, String)], taken: &[String]) -> Option<Vec<String>> {
    bring_parent_chain(root, dir, original, files, taken, &mut Vec::new())
}

/// [`bring_parent_in_place`], `seen` the poms of the chain written so far (a parent chain of 16 at most, never back to
/// one of them: `<relativePath>.</relativePath>`, two poms each other's parent).
fn bring_parent_chain(root: &Path, dir: &str, original: &str, files: &[(String, String)], taken: &[String], seen: &mut Vec<String>) -> Option<Vec<String>> {
    if seen.len() >= 16 {
        return None;
    }
    let src = std::fs::read_to_string(root.join(dir).join(POM)).ok()?;
    let rp = parent_relative_path(&src)?;
    let with_pom = |p: String| if p.ends_with(".xml") { p } else { normalize(&format!("{p}/{POM}")) };
    let key = with_pom(normalize(&format!("{original}/{rp}")));
    let (_, parent_src) = files.iter().find(|(k, _)| *k == key)?;
    // (its path from the module's folder, inside the workspace: `..` beyond the root names no folder here)
    let depth = dir.split('/').filter(|s| !s.is_empty() && *s != ".").count();
    let ups = rp.replace('\\', "/").split('/').filter(|s| *s == "..").count();
    if ups > depth {
        return None;
    }
    let target = with_pom(normalize(&format!("{dir}/{rp}")));
    let own = with_pom(normalize(&format!("{dir}/{POM}")));
    if target == own || seen.contains(&target) {
        return None;
    }
    seen.push(own);
    let target_dir = target.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
    if target_dir.is_empty() || taken.iter().any(|t| t != "." && (*t == target_dir || target_dir.starts_with(&format!("{t}/")))) {
        return None;
    }
    let path = root.join(&target);
    let out = keep_present_modules(parent_src, &root.join(&target_dir));
    let mut written = Vec::new();
    match std::fs::read_to_string(&path) {
        Ok(existing) if existing == out || existing == *parent_src => {}
        Ok(_) => return None,
        Err(_) => {
            std::fs::create_dir_all(root.join(&target_dir)).ok()?;
            std::fs::write(&path, &out).ok()?;
            written.push(target.clone());
        }
    }
    // its own parent, from where it was
    let parent_original = key.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
    if let Some(more) = bring_parent_chain(root, &target_dir, &parent_original, files, taken, seen) {
        written.extend(more);
    }
    Some(written)
}

/// An imported Maven module's parent pom, from the root build its graph recorded (`files`, by their paths in the
/// module's repository, where the module was at `original`): written next to the module in this workspace (at
/// `<module's folder>/../<parent artifactId>/pom.xml`, without its `<modules>`), its parent's in turn, and the
/// module's `<relativePath>` pointed at it - so what the module inherits (dependency versions, plugins, the Java
/// release) resolves here. None: the module has no parent, or one the recorded build doesn't have (Maven resolves
/// it from a repository).
pub fn bring_parent(root: &Path, dir: &str, original: &str, files: &[(String, String)]) -> Result<Option<String>> {
    let pom_path = root.join(dir).join(POM);
    let Ok(src) = std::fs::read_to_string(&pom_path) else { return Ok(None) };
    let Some(rp) = parent_relative_path(&src) else { return Ok(None) };
    let mut key = normalize(&format!("{original}/{rp}"));
    if !key.ends_with(POM) {
        key = normalize(&format!("{key}/{POM}"));
    }
    let Some((_, parent_src)) = files.iter().find(|(k, _)| *k == key) else { return Ok(None) };
    let Some(artifact) = parse_pom(parent_src).and_then(|p| p.artifact_id) else { return Ok(None) };
    let module_parent = Path::new(dir).parent().map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    // (the artifactId is a scope's data: a folder name, never a path - `..`, a root or a drive (`C:\x`) would write
    // the pom outside the workspace)
    let target = Some(artifact.as_str())
        .filter(|a| !a.contains(['/', '\\']))
        .and_then(contained_path)
        .filter(|a| a != ".")
        .and_then(|a| if module_parent.is_empty() { Some(a) } else { contained_path(&format!("{module_parent}/{a}")) })
        .filter(|t| t != ".")
        .ok_or_else(|| anyhow::anyhow!("the parent pom's artifactId isn't a folder name: {artifact}"))?;
    let mut written = None;
    if !root.join(&target).join(POM).is_file() {
        std::fs::create_dir_all(root.join(&target))?;
        // (no modules of its own here: it's only inherited from)
        std::fs::write(root.join(&target).join(POM), keep_present_modules(parent_src, Path::new("/nonexistent-bitx-dir")))?;
        let parent_original = key.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
        bring_parent(root, &target, &parent_original, files)?;
        written = Some(format!("{target}/{POM} ({artifact}, the parent pom it inherits from)"));
    }
    let depth = dir.split('/').filter(|s| !s.is_empty()).count();
    let relative = format!("{}{target}/{POM}", "../".repeat(depth));
    std::fs::write(&pom_path, with_relative_path(&src, &relative))?;
    Ok(written)
}

/// Where an imported Maven module goes when a pom it inherits from is a component of this workspace too
/// (`components`: the workspace's component folders) - its parent, else the nearest one up its parent chain (an
/// intermediate aggregator that isn't a component in between, its pom then that component's, laid out with it):
/// under that component's folder, where it was under it in its own repository (jackson's `datatypes`, its parent the
/// root pom: `<parent's folder here>/datatypes`) - so its `<relativePath>` (Maven's default `../pom.xml`) reaches the
/// poms the workspace edits, tags and builds at its components' versions, and not copies of them from the module's
/// graph (`files`, by their paths in the module's repository, where it was at `original`). None: no such component (by
/// groupId and artifactId), a parent the recorded build doesn't have, or the module wasn't under its folder.
/// (the component's folder, the module's)
pub fn place_under_parent_component(root: &Path, dir: &str, original: &str, files: &[(String, String)], components: &[String]) -> Option<(String, String)> {
    let coords = |p: &Pom| Some((p.group_id.clone().or_else(|| p.parent_group_id.clone())?, p.artifact_id.clone()?));
    let dir_n = normalize(dir);
    let original = normalize(original);
    let mut src = std::fs::read_to_string(root.join(dir).join(POM)).ok()?;
    let mut at = original.clone();
    for _ in 0..16 {
        let rp = parent_relative_path(&src)?;
        let mut key = normalize(&format!("{at}/{rp}"));
        if !key.ends_with(POM) {
            key = normalize(&format!("{key}/{POM}"));
        }
        let (_, parent_src) = files.iter().find(|(k, _)| *k == key)?;
        let parent = coords(&parse_pom(parent_src)?)?;
        let own = parse_pom(&src)?;
        if (own.parent_group_id.clone()?, own.parent_artifact_id.clone()?) != parent {
            return None;
        }
        let parent_original = key.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
        let here = components.iter().map(|c| normalize(c)).find(|c| !c.is_empty() && *c != dir_n && read_pom(&root.join(c)).as_ref().and_then(coords).as_ref() == Some(&parent));
        if let Some(here) = here {
            // (the module's folder from that pom's, in its repository: only one under it)
            let under = if parent_original.is_empty() { Some(original.as_str()) } else { original.strip_prefix(&format!("{parent_original}/")) }?;
            let under = contained_path(under).filter(|u| u != ".")?;
            let placed = contained_path(&format!("{here}/{under}"))?;
            return Some((here, placed));
        }
        // (that parent isn't a component: its own parent in turn)
        if parent_original == at {
            return None;
        }
        src = parent_src.clone();
        at = parent_original;
    }
    None
}

/// A pom whose `<parent>` has `<relativePath>` set to `relative`.
fn with_relative_path(src: &str, relative: &str) -> String {
    let (Some(start), Some(end)) = (src.find("<parent>"), src.find("</parent>")) else { return src.to_string() };
    let block = &src[start..end];
    let new_block = match (block.find("<relativePath"), block.find("</relativePath>")) {
        (Some(a), Some(b)) => format!("{}<relativePath>{relative}{}", &block[..a], &block[b..]),
        _ => match block.find("<relativePath/>") {
            Some(a) => format!("{}<relativePath>{relative}</relativePath>{}", &block[..a], &block[a + "<relativePath/>".len()..]),
            None => format!("{block}<relativePath>{relative}</relativePath>"),
        },
    };
    format!("{}{new_block}{}", &src[..start], &src[end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_maven_module_is_selected_by_its_coordinates_not_its_path() {
        let parent = "<project><parent><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1</version></parent><artifactId>billing</artifactId></project>";
        assert_eq!(maven_selector_of(Some(parent), "billing"), "com.acme:billing");
        assert_eq!(maven_selector_of(Some(parent), "services\\billing"), "com.acme:billing");
        let own = "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><groupId>org.x</groupId><artifactId>shop</artifactId><version>1</version></project>";
        assert_eq!(maven_selector_of(Some(own), "."), "org.x:shop");
        assert_eq!(maven_selector_of(Some("<project><artifactId>lone</artifactId></project>"), "lone"), ":lone");
        assert_eq!(maven_selector_of(Some("<project><groupId>${g}</groupId><artifactId>a</artifactId></project>"), "a"), ":a");
        // unreadable coordinates: the path, with forward slashes (Windows-style paths too)
        assert_eq!(maven_selector_of(Some("<project><artifactId>${name}</artifactId></project>"), "services\\billing\\"), "services/billing");
        assert_eq!(maven_selector_of(None, ".\\billing"), "billing");
        assert_eq!(maven_selector_of(Some("not xml"), "."), ".");
    }

    /// compile, test, jar, `bit run` and `bit lint` select a module through [`maven_selector`]: its pom's coordinates
    #[test]
    fn run_and_lint_select_a_maven_module_by_its_poms_coordinates() {
        let d = std::env::temp_dir().join(format!("bitx-java-selector-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("my-scope/pricing-cli")).unwrap();
        std::fs::write(d.join(POM), "<project><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1</version><packaging>pom</packaging></project>").unwrap();
        std::fs::write(d.join("my-scope/pricing-cli").join(POM), "<project><parent><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1</version></parent><artifactId>pricing-cli</artifactId></project>").unwrap();
        assert_eq!(maven_selector(&d, "my-scope/pricing-cli"), "com.acme:pricing-cli");
        assert_eq!(maven_selector(&d, "."), "com.acme:shop");
        assert_eq!(maven_projects(&d, &["my-scope/pricing-cli".into(), ".".into()]), "com.acme:pricing-cli,com.acme:shop");
        // no pom there: the path, forward slashes
        assert_eq!(maven_selector(&d, "my-scope\\none"), "my-scope/none");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_modules_description_from_its_pom_or_gradle_build() {
        let d = std::env::temp_dir().join(format!("bitx-java-about-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("pom")).unwrap();
        std::fs::create_dir_all(d.join("kts")).unwrap();
        std::fs::create_dir_all(d.join("groovy")).unwrap();
        std::fs::write(d.join("pom/pom.xml"), "<project><parent><artifactId>p</artifactId><description>the parent's</description></parent><artifactId>money</artifactId>\n  <description>\n    Money and\n    currencies.\n  </description>\n</project>").unwrap();
        assert_eq!(module_about(&d.join("pom")).description.as_deref(), Some("Money and currencies."));
        // inherited from the parent pom (Maven's default ../pom.xml), its placeholders resolved from the module; one
        // nothing resolves isn't recorded
        std::fs::create_dir_all(d.join("parent/child")).unwrap();
        std::fs::create_dir_all(d.join("parent/unresolved")).unwrap();
        std::fs::write(d.join("parent/pom.xml"), "<project><artifactId>parent</artifactId><properties><suite>Acme suite</suite></properties><description>${project.name}, part of ${suite}</description></project>").unwrap();
        std::fs::write(d.join("parent/child/pom.xml"), "<project><parent><artifactId>parent</artifactId></parent><artifactId>child</artifactId><name>Child module</name></project>").unwrap();
        assert_eq!(module_about(&d.join("parent/child")).description.as_deref(), Some("Child module, part of Acme suite"));
        std::fs::write(d.join("parent/unresolved/pom.xml"), "<project><parent><artifactId>parent</artifactId></parent><artifactId>u</artifactId><description>Built by ${env.USER}</description></project>").unwrap();
        assert_eq!(module_about(&d.join("parent/unresolved")).description, None);
        // a task's description isn't the project's
        std::fs::write(d.join("kts/build.gradle.kts"), "plugins { kotlin(\"jvm\") }\ntasks.register(\"x\") {\n    description = \"a task\"\n}\n// description = \"commented\"\ndescription = \"Pricing rules\"\n").unwrap();
        assert_eq!(module_about(&d.join("kts")).description.as_deref(), Some("Pricing rules"));
        std::fs::write(d.join("groovy/build.gradle"), "apply plugin: 'java'\ndescription 'Groovy module'\n").unwrap();
        assert_eq!(module_about(&d.join("groovy")).description.as_deref(), Some("Groovy module"));
        assert!(module_about(&d.join("groovy")).keywords.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_gradle_properties_keeps_only_what_the_build_reads_and_is_no_secret() {
        let scripts = vec![
            ("build.gradle.kts".to_string(), "version = property(\"VERSION_NAME\")!!\ngroup = findProperty(\"GROUP\")\nval x = providers.gradleProperty(\"releaseChannel\")\nval y = extra[\"docsUrl\"]\nval z = project.ciMode\n".to_string()),
            ("sub/build.gradle".to_string(), "version = project.libVersion\ndescription = \"${projectBlurb}\"\n".to_string()),
            ("buildSrc/src/main/kotlin/Conv.kt".to_string(), "val releaseTrain: String by project\n".to_string()),
            // (a literal elsewhere is no read: a README, a catalog, a script's own string)
            ("README.md".to_string(), "set \"host\" in property(\"host\")\n".to_string()),
            ("gradle/libs.versions.toml".to_string(), "url = \"url\"\n".to_string()),
            ("settings.gradle.kts".to_string(), "val name = \"release\"\n".to_string()),
        ];
        // what the build reads, or any build may take, and no secret: kept (comments dropped)
        let src = "# the build\nGROUP=com.acme\nVERSION_NAME=1.2.0\nhost=h\nurl=u\nrelease=r\nreleaseTrain=t\nreleaseChannel=stable\ndocsUrl=https://docs.acme.dev/x\nciMode=false\nlibVersion=3\nprojectBlurb=money\norg.gradle.jvmargs=-Xmx1g -Dfile.encoding=UTF-8\norg.gradle.caching=true\nkotlin.code.style=official\nandroid.useAndroidX=true\nPOM_NAME=Money\nunread=1\nandroid.injected.signing.store.file=/x\n";
        assert_eq!(
            public_properties(src, &scripts).as_deref(),
            Some("GROUP=com.acme\nVERSION_NAME=1.2.0\nreleaseTrain=t\nreleaseChannel=stable\ndocsUrl=https://docs.acme.dev/x\nciMode=false\nlibVersion=3\nprojectBlurb=money\norg.gradle.jvmargs=-Xmx1g -Dfile.encoding=UTF-8\norg.gradle.caching=true\nkotlin.code.style=official\nandroid.useAndroidX=true\nPOM_NAME=Money\n")
        );
        // moshi's: VERSION_NAME recorded, read by the root script
        let moshi = vec![("build.gradle.kts".to_string(), "version = project.property(\"VERSION_NAME\") as String\n".to_string())];
        assert_eq!(public_properties("# Memory for Dokka\norg.gradle.jvmargs=-Xmx2048m -Dfile.encoding=UTF-8\n\nVERSION_NAME=2.0.0-SNAPSHOT\n", &moshi).as_deref(), Some("org.gradle.jvmargs=-Xmx2048m -Dfile.encoding=UTF-8\nVERSION_NAME=2.0.0-SNAPSHOT\n"));
        // never a secret, even one the build reads by name
        let leaks = [
            "GH_PAT=abc",
            "githubPat=abc",
            "gpr.pat=abc",
            "mavenCreds=abc",
            "mavenPw=abc",
            "bearer=abc",
            "CI_JOB_JWT=abc",
            "sentryDsn=abc",
            "slackWebhook=abc",
            "connectionString=abc",
            "awsAccessId=abc",
            "RELEASE_STORE_FILE=release.jks",
            "signing.password=x",
            "ossrhUsername=me",
            "apiToken=a \\\n  b",
            "org.gradle.jvmargs=-Xmx1g -Dsigning.password=hunter2",
            "repoUrl=https://me:hunter2@repo.acme.dev/maven",
            "feedUrl=https://repo.acme.dev/maven?token=hunter2",
            "mirror=ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789",
            "build.handle=AKIAIOSFODNN7EXAMPLE",
            "release.blob=Zx9Qk2Lm8Rt4Vb7Np1Ws5Hy3Jc6Df0Ga",
            "pass\\u0077ord=hunter2",
            "org.gradle.java.home=/Library/Java/JavaVirtualMachines/jdk-17/Contents/Home",
            "notify=https://hooks.slack.com/services/T000/B000/XXXXXXXX",
            "chat=https://discord.com/api/webhooks/123/abcdef",
            "mirror=https://ghp_aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789@github.com/acme/x",
            "mirror=https://sometoken@repo.acme.dev/maven",
            "errors=https://abc123@o1.ingest.sentry.io/42",
            "license.id=123e4567-e89b-12d3-a456-426614174000",
            "service.handle=k3j4h5g6f7d8s9a0q1w2e3r4t5",
            "org.gradle.jvmargs=-Xmx1g -Drepo.user=me",
            "org.gradle.jvmargs=-Xmx1g -Dnexus.pw=x",
        ];
        for leak in leaks {
            let key = leak.split(['=']).next().unwrap();
            let reads = vec![("build.gradle.kts".to_string(), format!("val a = property(\"{key}\")\nval b = findProperty(\"{}\")\n", key.replace("\\u0077", "w")))];
            assert_eq!(public_properties(&format!("{leak}\n"), &reads), None, "{leak}");
        }
        assert_eq!(public_properties("signing.password=x\n", &scripts), None);
    }

    #[test]
    fn a_pom_reads_its_own_version_modules_and_pins() {
        let src = r#"<?xml version="1.0"?>
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <parent><groupId>com.acme</groupId><artifactId>parent</artifactId><version>9.9.9</version></parent>
  <artifactId>billing</artifactId>
  <version> 1.2.0 </version>
  <properties><bit.kind>service</bit.kind></properties>
  <dependencies>
    <dependency><groupId>com.acme</groupId><artifactId>money</artifactId><version>0.3.1</version></dependency>
    <dependency><groupId>com.acme</groupId><artifactId>shared</artifactId><version>${project.version}</version></dependency>
    <dependency><groupId>org.springframework.boot</groupId><artifactId>spring-boot-starter-web</artifactId></dependency>
  </dependencies>
</project>"#;
        let pom = parse_pom(src).unwrap();
        assert_eq!(pom.group_id.as_deref(), Some("com.acme"));
        assert_eq!(pom.artifact_id.as_deref(), Some("billing"));
        let v = pom.version.unwrap();
        assert_eq!((v.value.as_str(), &src[v.span.0..v.span.1]), ("1.2.0", "1.2.0"));
        assert_eq!(pom.packaging, "jar");
        let money = pom.dependencies.iter().find(|(a, _)| a == "money").unwrap().1.clone().unwrap();
        assert_eq!(&src[money.span.0..money.span.1], "0.3.1");
        assert!(pom.dependencies.iter().find(|(a, _)| a == "shared").unwrap().1.is_none());
        assert_eq!(pom.properties, vec![("bit.kind".to_string(), "service".to_string())]);
    }

    #[test]
    fn gradle_settings_include_projects_by_path() {
        let s = "rootProject.name = \"shop\"\ninclude(\"app\", \":libs:money\")\ninclude ':libs:tax'\n// include(\"old\")\nincludeBuild(\"build-logic\")\ninclude(\n    \"services:billing\",\n)\n";
        assert_eq!(gradle_includes(s), vec!["app", "libs/money", "libs/tax", "services/billing"]);
        assert_eq!(gradle_root_name(s).as_deref(), Some("shop"));
        assert_eq!(gradle_tasks(Path::new("/nonexistent"), &["libs/money".into(), ".".into()], "classes"), vec![":libs:money:classes", "classes"]);
    }

    #[test]
    fn gradle_settings_skip_conditional_includes_and_apply_renames() {
        let s = r#"
include(":okhttp", ":mockwebserver", ":okhttp-logging-interceptor", ":mockwebserver-deprecated")
/* include(":commented") */
val androidHome = System.getenv("ANDROID_HOME")
if (androidHome != null && (true)) {
  include(":android-test")
  if (x) { include(":deeper") }
} else {
  include(":no-android")
}
project(":okhttp-logging-interceptor").name = "logging-interceptor"
project(":mockwebserver").name = "mockwebserver3"
project(":mockwebserver-deprecated").name = "mockwebserver"
include("legacy")
project(":legacy").projectDir = file("old/legacy")
include 'groovy',
    'groovy:nested'
"#;
        assert_eq!(gradle_includes(s), vec!["okhttp", "mockwebserver", "okhttp-logging-interceptor", "mockwebserver-deprecated", "old/legacy", "groovy", "groovy/nested"]);
        let p = gradle_projects(s);
        let path_of = |dir: &str| p.iter().find(|x| x.dir == dir).unwrap().path.clone();
        assert_eq!(path_of("okhttp-logging-interceptor"), "logging-interceptor");
        assert_eq!(path_of("mockwebserver"), "mockwebserver3");
        assert_eq!(path_of("mockwebserver-deprecated"), "mockwebserver");
        assert_eq!(path_of("old/legacy"), "legacy");
    }

    #[test]
    fn a_gradle_version_is_its_top_level_one() {
        let src = "plugins {\n    id(\"org.jetbrains.kotlin.jvm\") version \"2.0.0\"\n}\ngroup = \"com.acme\"\nversion = \"1.4.0\"\n";
        assert_eq!(gradle_shared_version("plugins { id 'java' }\n\nallprojects {\n  group = \"a\"\n  version = \"1.15.2\"\n  repositories {\n    mavenCentral()\n  }\n}\n").as_deref(), Some("1.15.2"));
        assert_eq!(gradle_shared_version("subprojects {\n  dependencies {\n    version = \"9\"\n  }\n}\n"), None, "not a nested block's");
        assert_eq!(gradle_shared_version("version = \"1.0\"\n"), None, "a top-level one is gradle_version's");
        assert_eq!(gradle_shared_version("allprojects { version = \"2.1.0\" }\n").as_deref(), Some("2.1.0"), "a one-line block");
        assert_eq!(gradle_shared_version("subprojects { group = \"a\"; version = \"3.0\" }\n").as_deref(), Some("3.0"));
        let v = gradle_version(src).unwrap();
        assert_eq!((v.value.as_str(), &src[v.span.0..v.span.1]), ("1.4.0", "1.4.0"));
        assert!(gradle_version("plugins {\n  id 'java'\n}\n").is_none());
    }

    #[test]
    fn imports_and_packages_are_read() {
        let src = "package com.acme.billing;\n\nimport com.acme.money.Money;\nimport static com.acme.money.Money.fmt;\nimport java.util.*;\n";
        assert_eq!(declared_package(src).as_deref(), Some("com.acme.billing"));
        assert_eq!(imported_names(src), vec!["com.acme.money.Money", "com.acme.money.Money.fmt", "java.util.*"]);
        let env = crate::core_envs::of(crate::toolchain::Toolchain::Java);
        // a class import matches the class (a module providing only the package doesn't have it), a wildcard or a
        // Kotlin top-level function the package
        assert!(env.import_matches("com.acme.money.Money", "com.acme.money.Money"));
        assert!(env.import_matches("com.acme.money.Money.fmt", "com.acme.money.Money"));
        assert!(!env.import_matches("com.acme.money.Money", "com.acme.money"));
        assert!(!env.import_matches("com.acme.money.Moneyx", "com.acme.money.Money"));
        assert!(env.import_matches("com.acme.money.*", "com.acme.money"));
        assert!(env.import_matches("com.acme.money.format", "com.acme.money"));
        assert!(!env.import_matches("com.acme.moneyx.Money", "com.acme.money"));
        assert!(!env.import_matches("com.acme.money.fx.Rate", "com.acme.money"));
    }

    #[test]
    fn a_graphs_paths_stay_inside_the_layout() {
        assert_eq!(contained_path("api/pom.xml").as_deref(), Some("api/pom.xml"));
        assert_eq!(contained_path("./a/./b").as_deref(), Some("a/b"));
        assert_eq!(contained_path(".").as_deref(), Some("."));
        for bad in ["../x", "a/../../x", "/etc/passwd", "C:\\x", "a\\..\\..\\x", ""] {
            assert_eq!(contained_path(bad), None, "{bad}");
        }
        let d = std::env::temp_dir().join(format!("bitx-java-escape-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let e = lay_out_root(&d.join("repo"), &[("../escaped.txt".into(), "x".into())]).unwrap_err();
        assert!(e.to_string().contains("outside its layout"), "{e}");
        assert!(!d.join("escaped.txt").exists());
        let g = serde_json::json!({ "root": "module:a", "packages": { "module:a": { "component": "s/a", "dir": "../../tmp/a" } }, "workspace": { "pom.xml": "<project/>" } });
        assert!(graph_layout(&g).is_none(), "a module folder outside the layout isn't laid out");
        let g = serde_json::json!({ "root": "module:a", "packages": { "module:a": { "component": "s/a", "dir": "a" } }, "workspace": { "/etc/x": "y" } });
        assert!(graph_layout(&g).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_graph_records_no_secret_nor_ignored_file() {
        // (a temp folder: no git repository - the workspace's own ignore rules apply all the same)
        let d = std::env::temp_dir().join(format!("bitx-java-private-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for sub in ["money", "gradle", "buildSrc/src", "build-logic", ".gradle/8.10"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        let w = |p: &str, s: &str| std::fs::write(d.join(p), s).unwrap();
        w("settings.gradle.kts", "rootProject.name = \"shop\"\nincludeBuild(\"build-logic\")\ninclude(\":money\")\n");
        w("build.gradle.kts", "plugins { java }\n");
        w("money/build.gradle.kts", "plugins { `java-library` }\n");
        w("gradle.properties", "signing.password=hunter2\nossrhPassword=hunter3\nVERSION_NAME=1.0.0\n");
        w("gradle/libs.versions.toml", "[versions]\n");
        w("gradle/local.versions.toml", "[versions]\n");
        w(".gitignore", "gradle/local.versions.toml\nbuildSrc/secret.txt\n");
        w("buildSrc/build.gradle.kts", "plugins { `kotlin-dsl` }\n");
        w("buildSrc/gradle.properties", "token=hunter4\n");
        w("buildSrc/secret.txt", "hunter5\n");
        w("buildSrc/.gitignore", "local.txt\n");
        w("buildSrc/local.txt", "hunter6\n");
        w("buildSrc/src/Conv.kt", "class Conv\n");
        w("build-logic/build.gradle.kts", "plugins { `kotlin-dsl` }\n");
        w("build-logic/gradle.properties", "key=hunter7\n");
        w(".gradle/8.10/cache.properties", "hunter8\n");
        let keys: Vec<String> = root_build_files(&d, "money").into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["build-logic/build.gradle.kts", "build.gradle.kts", "buildSrc/build.gradle.kts", "buildSrc/src/Conv.kt", "gradle.properties", "gradle/libs.versions.toml", "settings.gradle.kts"], "{keys:?}");
        // of the root gradle.properties only what is no secret; no other gradle.properties
        let graph = String::from_utf8(version_graph(&d, "money", "acme.shop/money", &[]).unwrap()).unwrap();
        assert!(!graph.contains("hunter") && graph.contains("VERSION_NAME=1.0.0") && !graph.contains("buildSrc/gradle.properties"), "{graph}");
        // a root gradle.properties that is a link out of the build (Gradle's user home's, holding its credentials):
        // never read
        #[cfg(unix)]
        {
            let home = d.with_extension("home");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(home.join("gradle.properties"), "VERSION_NAME=9.9.9-hunter9\n").unwrap();
            std::fs::rename(d.join("gradle.properties"), d.join("gradle.properties.bak")).unwrap();
            std::os::unix::fs::symlink(home.join("gradle.properties"), d.join("gradle.properties")).unwrap();
            let keys: Vec<String> = root_build_files(&d, "money").into_iter().map(|(k, _)| k).collect();
            assert!(!keys.contains(&"gradle.properties".to_string()), "{keys:?}");
            std::fs::remove_file(d.join("gradle.properties")).unwrap();
            std::fs::rename(d.join("gradle.properties.bak"), d.join("gradle.properties")).unwrap();
            let _ = std::fs::remove_dir_all(&home);
        }
        // a root build file the workspace ignores isn't recorded either (its .bitignore replaces its .gitignore)
        w(".bitignore", "build.gradle.kts\n");
        let keys: Vec<String> = root_build_files(&d, "money").into_iter().map(|(k, _)| k).collect();
        assert!(!keys.contains(&"build.gradle.kts".to_string()) && keys.contains(&"gradle/local.versions.toml".to_string()), "{keys:?}");
        std::fs::remove_file(d.join(".bitignore")).unwrap();
        // the workspace-root component lists what the graph records: never gradle.properties nor Gradle's cache
        let ws = crate::workspace::files::WorkspaceIgnore::new(&d, false).unwrap();
        let files: Vec<String> = crate::workspace::files::component_files(&ws, ".", &["money".to_string()]).unwrap().into_iter().map(|f| f.relative_path).collect();
        assert!(files.contains(&"settings.gradle.kts".to_string()) && files.contains(&"buildSrc/src/Conv.kt".to_string()), "{files:?}");
        assert!(!files.iter().any(|f| f.ends_with("gradle.properties") || f.starts_with(".gradle/") || f == "gradle/local.versions.toml"), "{files:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_gradle_properties_keeps_what_the_laid_out_modules_read() {
        let d = std::env::temp_dir().join(format!("bitx-gradle-modules-{}", uuid::Uuid::new_v4().simple()));
        for sub in ["app", "lib", "other"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        let w = |p: &str, s: &str| std::fs::write(d.join(p), s).unwrap();
        w("settings.gradle.kts", "include(\":app\", \":lib\", \":other\")\n");
        w("build.gradle.kts", "subprojects { group = \"com.acme\" }\n");
        w("gradle.properties", "ANDROID_MIN_SDK=21\nCOMPILE_SDK=34\nOTHER_ONLY=1\nmavenPassword=hunter2\n");
        w("app/build.gradle.kts", "val min = providers.gradleProperty(\"ANDROID_MIN_SDK\").get()\n");
        w("lib/build.gradle", "android {\n  compileSdkVersion COMPILE_SDK\n}\n");
        w("other/build.gradle.kts", "val o = property(\"OTHER_ONLY\")\n");
        // at record time: the module's and its dependencies' scripts read them (not a module it doesn't lay out)
        let graph = String::from_utf8(version_graph(&d, "app", "acme.x/app", &[("acme.x/lib@1.0.0".into(), "lib".into())]).unwrap()).unwrap();
        assert!(graph.contains("ANDROID_MIN_SDK=21") && graph.contains("COMPILE_SDK=34") && !graph.contains("OTHER_ONLY") && !graph.contains("hunter"), "{graph}");
        // at tag time: the edited gradle.properties as they read it
        let edited = "ANDROID_MIN_SDK=23\nCOMPILE_SDK=35\nOTHER_ONLY=2\n".to_string();
        let out = String::from_utf8(with_edited_root_files(graph.into_bytes(), &d, &|k: &str| (k == "gradle.properties").then(|| edited.clone()))).unwrap();
        assert!(out.contains("ANDROID_MIN_SDK=23") && out.contains("COMPILE_SDK=35") && !out.contains("OTHER_ONLY"), "{out}");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_groovy_script_reads_a_property_by_its_bare_name() {
        let src = "android {\n  defaultConfig {\n    versionCode VERSION_CODE\n    minSdk = MIN_SDK as int\n  }\n  compileSdkVersion COMPILE_SDK\n}\nversion = VERSION_NAME\ndef LOCAL = 1\nString TYPED = 'x'\next.MEMBER = 2\nprintln 'IN_STRING'\n// COMMENTED\n/* BLOCK_COMMENT */\nASSIGNED = 3\nCALLED()\nBLOCK {\n}\nif (CMP == 1) {}\n";
        for k in ["VERSION_CODE", "COMPILE_SDK", "VERSION_NAME", "MIN_SDK", "CMP"] {
            assert!(groovy_bare_read(src, k), "{k}");
        }
        for k in ["LOCAL", "TYPED", "MEMBER", "IN_STRING", "COMMENTED", "BLOCK_COMMENT", "ASSIGNED", "CALLED", "BLOCK", "VERSION", "not.plain"] {
            assert!(!groovy_bare_read(src, k), "{k}");
        }
        // recorded through it, never a secret
        let scripts = vec![("build.gradle".to_string(), "versionCode VERSION_CODE\nsigningConfig SIGNING_PASSWORD\n".to_string())];
        assert_eq!(public_properties("VERSION_CODE=7\nSIGNING_PASSWORD=x\nUNREAD=1\n", &scripts).as_deref(), Some("VERSION_CODE=7\n"));
        // (a Kotlin script names nothing bare)
        let kts = vec![("build.gradle.kts".to_string(), "versionCode = VERSION_CODE\n".to_string())];
        assert_eq!(public_properties("VERSION_CODE=7\n", &kts), None);
    }

    #[test]
    fn a_random_hex_key_is_a_secret_whatever_its_entropy() {
        // (random 32-digit keys - one repeating enough to fall under a mixed alphabet's entropy)
        for v in ["9f3a1c77e0b2d4a8c6f19e2b7d03a5c4", "a7a1e3e9a7c1e3a9c7e1a3a9e7c1a3e9", "3e8b5d1f2a9c4e7b6d0f1a8c3e5b9d2f71c0", "dd5aa1f0e3c2bb9e4f7a0d1c6e8b2a3f"] {
            assert!(secret_value(v), "{v}");
        }
        // base32 at its own alphabet's entropy
        assert!(secret_value("JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP"), "base32");
    }

    #[test]
    fn base64_keys_jwts_and_known_prefixes_are_secrets() {
        for v in [
            concat!("q8Zt+fP2kL9mN4vB7xC1dE6gH3jK0wQ5rS8tU2yAbcDEfg+", "hIjKlMnOpQrStUvWxYz0123456789ab+cd=="),
            "3q2+7wABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhs=",
            "Xk9pL2mQ7rT4vW1yZ3aB5/cD8eF0gH6jK9lM2nP4qR7=",
            concat!("wJalrXUtnFEMI/", "K7MDENG/bPxRfiCYEXAMPLEKEY"),
            concat!("Ab3dE7fGh1jK2LmN4oP5/", "qR6sT8uV0wX"),
            concat!("Ab3dE7fGh1jK2LmN/", "4oP5qR6s"),
            concat!("wJalrXUtnFEMI/", "K7MDENG/qz/bPxRfiCYEXAMPLE"),
            concat!("keys/q8ZtfP2kL9mN", "4vB7xC1dE6/data"),
            concat!("api/Xk9pL2mQ7rT4", "vW1yZ3aB/v1/token"),
            concat!("https://example.com/files/je7MtGb", "Clw2Zp9Utkh3yC/latest"),
            concat!("Main/Abcd/Efgh/b5cD8eF0gH6", "jK9lM2nP4"),
            concat!("je7MtGbClwBF/", "2Zp9Utk/h3yCo8nvbEXAMPLEKEY"),
            concat!("GOC", "SPX-AbCdEfGhIjKlMnOpQrStUvWx"),
            concat!("AAAAabcdEfg:APA", "91bHPRgkFLJu6ckaIwBX6XRMcSzDO0yLdTbYy_hFZF0wFFb7Hx"),
            concat!("ey", "JhbGciOiJIUzI1NiJ9.ey", "JzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"),
            concat!("AKI", "AIOSFODNN7EXAMPLE"),
            concat!("gh", "p_abcdefghijklmnopqrstuvwxyz0123456789"),
            concat!("github", "_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz"),
            concat!("xo", "xb-1234567890-0987654321-AbCdEfGhIjKlMnOpQrStUvWx"),
            concat!("sk", "_live_51HabcdEFGhijkLMNopq"),
            concat!("AI", "zaSyD-abcdefghijklmnopqrstuvwxyz12345"),
            concat!("gl", "pat-abcdefghij1234567890"),
            concat!("np", "m_abcdefghijklmnopqrstuvwxyz0123456789"),
        ] {
            assert!(secret_value(v), "{v}");
        }
        // what builds read stays
        for v in [
            "1.16.0",
            "com.squareup.moshi",
            "https://github.com/square/moshi/",
            "scm:git:git://github.com/square/moshi.git",
            "-Xmx4g -XX:MaxMetaspaceSize=512m -Dfile.encoding=UTF-8",
            "org/gradle/api/internal",
            "kotlin-gradle-plugin-api",
            "true",
            "https://github.com/JetBrains/kotlin/releases/tag/v2.0.21",
            "src/main/AndroidManifest2.xml",
            "Kotlin2JsCompilerPlugin",
            "MyCompanyAndroidSDK2024",
            "/opt/hostedtoolcache/Java_Temurin-Hotspot_jdk/17.0.9-9/x64",
            "com/example/MyCompanyAndroidSDK2024/Main",
            "https://repo1.maven.org/maven2/org/jetbrains/kotlin/kotlin-stdlib/2.0.21/kotlin-stdlib-2.0.21.jar",
            "https://repo.maven.apache.org/maven2/com/squareup/okhttp3/okhttp/4.12.0/",
        ] {
            assert!(!secret_value(v), "{v}");
        }
        let props = concat!("MAPS_VALUE=q8Zt+fP2kL9mN4vB7xC1dE6gH3jK0wQ5rS8tU2yAbcDEfg+", "hIjKlMnOpQrStUvWxYz0123456789ab+cd==\nCLIENT=wJalrXUtnFEMI/", "K7MDENG/bPxRfiCYEXAMPLEKEY\nENCODED=3q2+7wABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhs=\nVERSION_NAME=1.0.0\n");
        let scripts = vec![("build.gradle".to_string(), "def a = findProperty('MAPS_VALUE')\ndef b = findProperty('CLIENT')\ndef c = findProperty('ENCODED')\nversion = findProperty('VERSION_NAME')\n".to_string())];
        assert_eq!(public_properties(props, &scripts).as_deref(), Some("VERSION_NAME=1.0.0\n"));
    }

    /// A tree's files and links, byte for byte.
    fn snapshot(d: &Path) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut todo = vec![d.to_path_buf()];
        while let Some(x) = todo.pop() {
            for e in std::fs::read_dir(&x).unwrap().flatten() {
                let p = e.path();
                let rel = p.strip_prefix(d).unwrap().to_string_lossy().to_string();
                let m = std::fs::symlink_metadata(&p).unwrap();
                if m.file_type().is_symlink() {
                    out.push((rel, format!("-> {}", std::fs::read_link(&p).unwrap().display())));
                } else if m.is_dir() {
                    todo.push(p);
                } else {
                    out.push((rel, String::from_utf8_lossy(&std::fs::read(&p).unwrap()).to_string()));
                }
            }
        }
        out.sort();
        out
    }

    #[cfg(unix)]
    #[test]
    fn a_versioned_build_copies_links_as_files_and_never_writes_the_build() {
        let base = std::env::temp_dir().join(format!("bitx-versioned-build-{}", uuid::Uuid::new_v4().simple()));
        let d = base.join("repo");
        let outside = base.join("outside");
        let w = |p: &Path, s: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, s).unwrap();
        };
        let parent = "<parent><groupId>g</groupId><artifactId>root</artifactId><version>1.0.0</version></parent>";
        w(&d.join(POM), "<project><groupId>g</groupId><artifactId>root</artifactId><version>1.0.0</version><packaging>pom</packaging><modules><module>a</module><module>b</module></modules></project>");
        // inside the build - a: a symlinked module folder (absolute); b: a symlinked pom (relative)
        w(&d.join("shared/a").join(POM), &format!("<project>{parent}<artifactId>a</artifactId></project>"));
        w(&d.join("shared/a/src/main/java/com/acme/build/Tool.java"), "package com.acme.build; public class Tool {}");
        std::os::unix::fs::symlink(d.join("shared/a"), d.join("a")).unwrap();
        w(&d.join("shared/b-pom.xml"), &format!("<project>{parent}<artifactId>b</artifactId></project>"));
        std::fs::create_dir_all(d.join("b/src/main/resources/target")).unwrap();
        w(&d.join("b/src/main/resources/target/data.txt"), "kept");
        w(&d.join("b/target/stale.jar"), "output");
        std::os::unix::fs::symlink("../shared/b-pom.xml", d.join("b").join(POM)).unwrap();
        // out of the build - a folder elsewhere (relative), and the folder above the build with its siblings
        w(&outside.join("docs/secret.txt"), "not the build's");
        std::os::unix::fs::symlink("../outside/docs", d.join("docs")).unwrap();
        std::os::unix::fs::symlink(&base, d.join("up")).unwrap();
        let before_repo = snapshot(&d);
        let before_outside = snapshot(&outside);
        let scratch = base.join("scratch");
        {
            let copy = VersionedBuild::of(&d, &[(".".into(), "1.0.0".into()), ("a".into(), "1.0.1".into()), ("b".into(), "1.0.2".into())], &scratch).unwrap().expect("the poms need the versions");
            assert!(!std::fs::symlink_metadata(copy.dir.join("a")).unwrap().file_type().is_symlink());
            assert!(!std::fs::symlink_metadata(copy.dir.join("b").join(POM)).unwrap().file_type().is_symlink());
            assert!(std::fs::read_to_string(copy.dir.join("a").join(POM)).unwrap().contains("<version>1.0.1</version>"));
            assert!(std::fs::read_to_string(copy.dir.join("b").join(POM)).unwrap().contains("<version>1.0.2</version>"));
            // a package or resource folder named `build` / `target` is a source's; a module's `target` its output
            assert!(copy.dir.join("a/src/main/java/com/acme/build/Tool.java").is_file());
            assert!(copy.dir.join("b/src/main/resources/target/data.txt").is_file());
            assert!(!copy.dir.join("b/target").exists());
            // links out of the build stay links, to where they pointed: nothing of what they point at is copied
            for l in ["docs", "up"] {
                assert!(std::fs::symlink_metadata(copy.dir.join(l)).unwrap().file_type().is_symlink(), "{l}");
            }
            assert_eq!(std::fs::read_link(copy.dir.join("docs")).unwrap(), std::fs::canonicalize(outside.join("docs")).unwrap());
            assert!(!copy.dir.join("outside").exists() && !copy.dir.join("repo").exists());
        }
        assert!(!scratch.exists(), "the copy is removed when dropped");
        assert_eq!(snapshot(&d), before_repo, "the build's tree is untouched");
        assert_eq!(snapshot(&outside), before_outside, "what its links point at is untouched");
        // (an error on the way: removed too)
        let failing = || -> Result<()> {
            let _copy = VersionedBuild::of(&d, &[("a".into(), "2.0.0".into())], &scratch)?;
            anyhow::bail!("the build failed")
        };
        assert!(failing().is_err());
        assert!(!scratch.exists());
        // a module out of the build: its pom is never written through the link
        std::fs::remove_file(d.join("a")).unwrap();
        std::fs::rename(d.join("shared/a"), outside.join("a")).unwrap();
        std::os::unix::fs::symlink(outside.join("a"), d.join("a")).unwrap();
        let before_outside = snapshot(&outside);
        assert!(VersionedBuild::of(&d, &[(".".into(), "1.0.0".into()), ("a".into(), "1.0.1".into()), ("b".into(), "1.0.0".into())], &scratch).is_err());
        assert_eq!(snapshot(&outside), before_outside, "a module out of the build is never written");
        assert!(!scratch.exists());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn a_modules_artifact_is_its_own_jar_alone() {
        let n = |v: &[&str], bases: &[&str]| main_jar(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>(), &bases.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        // maven-shade-plugin: the shaded jar replaces the main one, the jar before shading kept as original-*
        assert_eq!(n(&["original-jackson-core-3.3.1.jar", "jackson-core-3.3.1.jar", "jackson-core-3.3.1-sources.jar", "jackson-core-3.3.1-javadoc.jar", "jackson-core-3.3.1-tests.jar"], &["jackson-core"]).as_deref(), Some("jackson-core-3.3.1.jar"));
        // the module's own name first: never another jar with a shorter name
        assert_eq!(n(&["api-1.0.jar", "foo-core-1.0.jar"], &["foo-core"]).as_deref(), Some("foo-core-1.0.jar"));
        assert_eq!(n(&["api-1.0.jar", "foo-core-1.0.jar"], &["=foo-core-1.0", "foo"]).as_deref(), Some("foo-core-1.0.jar"));
        // a shaded jar attached with a classifier (maven-shade's shadedArtifactAttached, Gradle shadow's `-all`): the
        // main jar the project publishes; Spring Boot's boot jar, not its `-plain` one; test fixtures never
        assert_eq!(n(&["app-1.0.0-SNAPSHOT-all.jar", "app-1.0.0-SNAPSHOT.jar"], &["app"]).as_deref(), Some("app-1.0.0-SNAPSHOT.jar"));
        assert_eq!(n(&["lib-2.0-all.jar", "lib-2.0.jar"], &["lib"]).as_deref(), Some("lib-2.0.jar"));
        assert_eq!(n(&["svc-2.1.jar", "svc-2.1-plain.jar", "svc-2.1-test-fixtures.jar"], &["svc"]).as_deref(), Some("svc-2.1.jar"));
        // no jar of its name: the shortest; none but those never collected: none
        assert_eq!(n(&["renamed-1.0.jar", "renamed-1.0-all.jar"], &["x"]).as_deref(), Some("renamed-1.0.jar"));
        assert_eq!(n(&["original-x-1.jar", "x-1-sources.jar"], &["x"]), None);
        // the bases read from the build
        let d = std::env::temp_dir().join(format!("bitx-jar-bases-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("m")).unwrap();
        std::fs::write(d.join("m").join(POM), "<project><groupId>g</groupId><artifactId>foo-core</artifactId><version>1.0</version><build><finalName>${project.artifactId}-${project.version}-x</finalName></build></project>").unwrap();
        assert_eq!(jar_bases(&d.join("m"), BuildTool::Maven), vec!["=foo-core-1.0-x".to_string(), "foo-core".to_string()]);
        // (a plugin's finalName - the assembly's, the shade plugin's - names that plugin's jar, not the module's)
        std::fs::write(d.join("m").join(POM), "<project><groupId>g</groupId><artifactId>foo-core</artifactId><version>1.0</version><build><plugins><plugin><artifactId>maven-assembly-plugin</artifactId><configuration><finalName>bundle</finalName></configuration></plugin></plugins></build><profiles><profile><build><finalName>other</finalName></build></profile></profiles></project>").unwrap();
        assert_eq!(jar_bases(&d.join("m"), BuildTool::Maven), vec!["foo-core".to_string()]);
        std::fs::create_dir_all(d.join("lib")).unwrap();
        std::fs::write(d.join("lib/build.gradle.kts"), "base { archivesName.set(\"acme-lib\") }\n").unwrap();
        assert_eq!(jar_bases(&d.join("lib"), BuildTool::Gradle), vec!["acme-lib".to_string(), "lib".to_string()]);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_maven_overlay_matches_coordinates_and_makes_managed_versions_literal() {
        let d = std::env::temp_dir().join(format!("bitx-maven-overlay2-{}", uuid::Uuid::new_v4().simple()));
        let w = |p: &str, s: &str| {
            std::fs::create_dir_all(d.join(p).parent().unwrap()).unwrap();
            std::fs::write(d.join(p), s).unwrap();
        };
        let parent = "<parent><groupId>g</groupId><artifactId>root</artifactId><version>1.0.0</version></parent>";
        w(POM, "<project><groupId>g</groupId><artifactId>root</artifactId><version>1.0.0</version><packaging>pom</packaging><modules><module>a</module><module>b</module></modules><dependencyManagement><dependencies><dependency><groupId>g</groupId><artifactId>a</artifactId><version>${project.version}</version></dependency></dependencies></dependencyManagement></project>");
        w("a/pom.xml", &format!("<project>{parent}<artifactId>a</artifactId></project>"));
        w("b/pom.xml", &format!("<project>{parent}<artifactId>b</artifactId><dependencies><dependency><groupId>g</groupId><artifactId>a</artifactId></dependency><dependency><groupId>com.other</groupId><artifactId>a</artifactId><version>9.9.9</version></dependency></dependencies></project>"));
        let o = maven_overlay(&d, &[(".".into(), "1.0.0".into()), ("a".into(), "1.0.0".into()), ("b".into(), "1.0.1".into())]);
        let root = &o.iter().find(|(p, _)| p == POM).unwrap().1;
        assert!(root.contains("<artifactId>a</artifactId><version>1.0.0</version></dependency>"), "the managed version is literal: {root}");
        let b = &o.iter().find(|(p, _)| p == "b/pom.xml").unwrap().1;
        assert!(b.contains("<version>9.9.9</version>"), "another group's artifact of that name isn't the module: {b}");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn scripts_name_projects_and_apply_scripts_in_every_form() {
        let d = std::env::temp_dir().join(format!("bitx-gradle-named-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("settings.gradle"), "include ':a', ':b', ':c', ':d'\n").unwrap();
        std::fs::write(d.join("build.gradle"), "dependencies { implementation project(path: ':a', configuration: 'x') }\nevaluationDependsOn(':b')\ndef c = findProject(':c')\nproject(path = \":d\")\n").unwrap();
        let mut named = gradle_projects_named(&d);
        named.sort();
        assert_eq!(named, vec!["a", "b", "c", "d"]);
        std::fs::remove_dir_all(&d).ok();
        assert_eq!(
            applied_scripts("apply from: file('gradle/a.gradle')\napply from: rootProject.file(\"gradle/b.gradle\")\napply from: \"$rootDir/gradle/c.gradle\"\napply from: \"${rootDir}/gradle/d.gradle\"\n"),
            ["gradle/a.gradle", "gradle/b.gradle", "gradle/c.gradle", "gradle/d.gradle"]
        );
    }

    #[test]
    fn a_property_read_by_a_script_the_root_applies_is_kept() {
        assert_eq!(applied_scripts("apply from: 'gradle/publish.gradle'\napply(from = \"gradle/ci.gradle.kts\")\napply from: \"https://x/y.gradle\"\n"), ["gradle/publish.gradle", "gradle/ci.gradle.kts"]);
        let d = std::env::temp_dir().join(format!("bitx-gradle-apply-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("gradle")).unwrap();
        std::fs::create_dir_all(d.join("lib")).unwrap();
        let w = |p: &str, s: &str| std::fs::write(d.join(p), s).unwrap();
        w("settings.gradle", "include ':lib'\n");
        w("build.gradle", "apply from: 'gradle/publish.gradle'\n");
        w("gradle/publish.gradle", "group = findProperty('PUBLISH_GROUP')\n");
        w("gradle.properties", "PUBLISH_GROUP=com.acme\nUNREAD=1\n");
        w("lib/build.gradle", "\n");
        let props: String = root_build_files(&d, "lib").into_iter().filter(|(k, _)| k == "gradle.properties").map(|(_, v)| v).collect();
        assert_eq!(props, "PUBLISH_GROUP=com.acme\n");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_random_token_is_a_secret_and_joined_words_are_not() {
        for v in ["pul-0123456789abcdef0123", "glsa_AbCdEf0123456789xyzw", "NRAK-ABCDEF0123456789GHIJ", "nrak-abcdef0123456789ghij", "aB3_xY9-qW7eR5tY1uI8oP2s", "k3j4h5g6f7d8s9a0q1w2e3r4t5", "0123456789abcdef0123456789abcdef"] {
            assert!(secret_value(v), "{v}");
        }
        for v in ["-Xmx2g -XX:+HeapDumpOnOutOfMemoryError", "kotlin-gradle-plugin-api", "com.squareup.moshi", "2.0.0-SNAPSHOT", "-Dfile.encoding=UTF-8"] {
            assert!(!secret_value(v), "{v}");
        }
    }

    #[test]
    fn a_parent_chain_ends_at_a_cycle() {
        let d = std::env::temp_dir().join(format!("bitx-java-cycle-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("r/m")).unwrap();
        let pom = |rp: &str| format!("<project><parent><groupId>g</groupId><artifactId>p</artifactId><version>1</version><relativePath>{rp}</relativePath></parent><artifactId>m</artifactId></project>");
        // its own folder as its parent
        std::fs::write(d.join("r/m/pom.xml"), pom(".")).unwrap();
        assert_eq!(bring_parent_in_place(&d, "r/m", "m", &[("m/pom.xml".into(), pom("."))], &["r/m".into()]), None);
        // two poms each other's parent: the one written, then no further
        std::fs::write(d.join("r/m/pom.xml"), pom("../pom.xml")).unwrap();
        let files = vec![("pom.xml".to_string(), pom("m/pom.xml")), ("m/pom.xml".to_string(), pom("../pom.xml"))];
        let written = bring_parent_in_place(&d, "r/m", "m", &files, &["r/m".into()]).unwrap();
        assert_eq!(written, ["r/pom.xml"]);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_module_goes_under_its_parent_component_as_it_was_under_its_parent() {
        let d = std::env::temp_dir().join(format!("bitx-java-under-parent-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("r/parent")).unwrap();
        std::fs::create_dir_all(d.join("r/dt")).unwrap();
        std::fs::create_dir_all(d.join("r/other")).unwrap();
        let parent = "<project><groupId>g</groupId><artifactId>p</artifactId><version>1</version><packaging>pom</packaging><modules><module>libs/dt</module></modules></project>";
        let module = "<project><parent><groupId>g</groupId><artifactId>p</artifactId><version>1</version><relativePath>../../pom.xml</relativePath></parent><artifactId>dt</artifactId></project>";
        std::fs::write(d.join("r/parent/pom.xml"), parent).unwrap();
        std::fs::write(d.join("r/dt/pom.xml"), module).unwrap();
        std::fs::write(d.join("r/other/pom.xml"), "<project><groupId>g</groupId><artifactId>other</artifactId><version>1</version></project>").unwrap();
        let files = vec![("pom.xml".to_string(), parent.to_string())];
        let components = vec!["r/other".to_string(), "r/parent".to_string(), "r/dt".to_string()];
        assert_eq!(place_under_parent_component(&d, "r/dt", "libs/dt", &files, &components), Some(("r/parent".into(), "r/parent/libs/dt".into())));
        // the parent not a component here: as before (its pom from the graph)
        assert_eq!(place_under_parent_component(&d, "r/dt", "libs/dt", &files, &components[..1]), None);
        // through an intermediate aggregator that isn't a component: under the nearest component up the chain
        let services = "<project><parent><groupId>g</groupId><artifactId>p</artifactId><version>1</version></parent><artifactId>services</artifactId><packaging>pom</packaging><modules><module>billing</module></modules></project>";
        let billing = "<project><parent><groupId>g</groupId><artifactId>services</artifactId><version>1</version></parent><artifactId>billing</artifactId></project>";
        std::fs::create_dir_all(d.join("r/billing")).unwrap();
        std::fs::write(d.join("r/billing/pom.xml"), billing).unwrap();
        let chain = vec![("pom.xml".to_string(), parent.to_string()), ("services/pom.xml".to_string(), services.to_string())];
        let with_billing = vec!["r/parent".to_string(), "r/billing".to_string()];
        assert_eq!(place_under_parent_component(&d, "r/billing", "services/billing", &chain, &with_billing), Some(("r/parent".into(), "r/parent/services/billing".into())));
        // a parent of other coordinates: not it
        let other = vec![("pom.xml".to_string(), parent.replace("<artifactId>p</artifactId>", "<artifactId>q</artifactId>"))];
        assert_eq!(place_under_parent_component(&d, "r/dt", "libs/dt", &other, &components), None);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn gradle_tasks_address_projects_by_the_settings_paths_and_scripts_name_any_project() {
        let d = std::env::temp_dir().join(format!("bitx-gradle-paths-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("acme/moshi_1")).unwrap();
        std::fs::write(d.join("settings.gradle.kts"), "rootProject.name = \"ws\"\ninclude(\":moshi\")\nproject(\":moshi\").projectDir = file(\"acme/moshi_1\")\ninclude(\":moshi:japicmp\")\nproject(\":moshi:japicmp\").projectDir = file(\"acme/moshi/japicmp\")\ninclude(\":tax\")\n").unwrap();
        let dirs = vec!["acme/moshi_1".to_string(), "acme/moshi/japicmp".to_string(), "other".to_string()];
        assert_eq!(gradle_tasks(&d, &dirs, "jar"), vec![":moshi:jar", ":moshi:japicmp:jar", ":other:jar"]);
        std::fs::write(d.join("build.gradle.kts"), "project(\":tax\") {\n  group = \"t\"\n}\ntasks.register(\"all\") { from(project(\":moshi\").tasks.named(\"jar\")) }\n").unwrap();
        assert_eq!(gradle_projects_named(&d), vec!["tax", "acme/moshi_1"]);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_maven_overlay_gives_each_module_its_components_version() {
        let d = std::env::temp_dir().join(format!("bitx-maven-overlay-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("a")).unwrap();
        std::fs::create_dir_all(d.join("b")).unwrap();
        let parent = "<parent><groupId>g</groupId><artifactId>root</artifactId><version>1.0.0</version></parent>";
        std::fs::write(d.join(POM), "<project><groupId>g</groupId><artifactId>root</artifactId><version>1.0.0</version><packaging>pom</packaging><modules><module>a</module><module>b</module></modules></project>").unwrap();
        std::fs::write(d.join("a").join(POM), format!("<project>{parent}<artifactId>a</artifactId></project>")).unwrap();
        std::fs::write(d.join("b").join(POM), format!("<project>{parent}<artifactId>b</artifactId><dependencies><dependency><groupId>g</groupId><artifactId>a</artifactId><version>${{project.version}}</version></dependency></dependencies></project>")).unwrap();
        // the poms at their versions already: nothing
        assert!(maven_overlay(&d, &[(".".into(), "1.0.0".into()), ("a".into(), "1.0.0".into()), ("b".into(), "1.0.0".into())]).is_empty());
        // b tagged apart (1.0.1), a snapped (a hash: its pom's version stays)
        let o = maven_overlay(&d, &[(".".into(), "1.0.0".into()), ("a".into(), "0123456789abcdef0123456789abcdef01234567".into()), ("b".into(), "1.0.1".into())]);
        assert_eq!(o.len(), 1, "{o:?}");
        assert_eq!(o[0].0, "b/pom.xml");
        assert!(o[0].1.contains("<artifactId>b</artifactId><version>1.0.1</version>") && o[0].1.contains("<artifactId>a</artifactId><version>1.0.0</version>"), "{}", o[0].1);
        // the root a component of its own, a module snapped
        let o = maven_overlay(&d, &[("a".into(), "0123456789abcdef0123456789abcdef01234567".into()), (".".into(), "0.0.1".into())]);
        assert!(o.iter().any(|(p, t)| p == "pom.xml" && t.contains("<artifactId>root</artifactId><version>0.0.1</version>")), "{o:?}");
        // the parent moved too: its children's <parent><version>
        let o = maven_overlay(&d, &[(".".into(), "2.0.0".into()), ("a".into(), "2.0.0".into()), ("b".into(), "2.0.0".into())]);
        let a = &o.iter().find(|(p, _)| p == "a/pom.xml").unwrap().1;
        assert!(a.contains("<version>2.0.0</version></parent>") && !a.contains("<artifactId>a</artifactId><version>"), "{a}");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_gradle_project_path_taken_is_never_wired_to_another_folder() {
        let d = std::env::temp_dir().join(format!("bitx-gradle-clash-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("libs/core")).unwrap();
        std::fs::write(d.join("settings.gradle.kts"), "rootProject.name = \"ws\"\ninclude(\":core\")\nproject(\":core\").projectDir = file(\"libs/core\")\n").unwrap();
        let files = vec![("settings.gradle.kts".to_string(), "include(\":core\")\n".to_string())];
        let (_, warnings) = bring_gradle_build(&d, &files, &[("remote/core".into(), "core".into())]).unwrap();
        let settings = std::fs::read_to_string(d.join("settings.gradle.kts")).unwrap();
        assert!(!settings.contains("remote/core"), "{settings}");
        assert!(warnings.len() == 1 && warnings[0].contains(":core") && warnings[0].contains("libs/core"), "{warnings:?}");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_parent_pom_is_never_written_outside_the_workspace() {
        let d = std::env::temp_dir().join(format!("bitx-java-parent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let ws = d.join("ws");
        std::fs::create_dir_all(ws.join("shop/money")).unwrap();
        let module = "<project><parent><groupId>g</groupId><artifactId>p</artifactId><version>1</version><relativePath>../parent/pom.xml</relativePath></parent><artifactId>money</artifactId></project>";
        for bad in ["C:\\evil", "c:/evil", "../../evil", "/tmp/evil", "..", "a/b", "a\\..\\..\\evil"] {
            std::fs::write(ws.join("shop/money/pom.xml"), module).unwrap();
            let files = vec![("parent/pom.xml".to_string(), format!("<project><artifactId>{bad}</artifactId><packaging>pom</packaging></project>"))];
            let e = bring_parent(&ws, "shop/money", "money", &files).unwrap_err();
            assert!(e.to_string().contains("isn't a folder name"), "{bad}: {e}");
        }
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "nothing written next to the workspace");
        assert!(!ws.join("evil").exists());
        let files = vec![("parent/pom.xml".to_string(), "<project><artifactId>shop-parent</artifactId><packaging>pom</packaging></project>".to_string())];
        assert!(bring_parent(&ws, "shop/money", "money", &files).unwrap().is_some());
        assert!(ws.join("shop/shop-parent/pom.xml").is_file());
        assert!(std::fs::read_to_string(ws.join("shop/money/pom.xml")).unwrap().contains("<relativePath>../../shop/shop-parent/pom.xml</relativePath>"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_layout_keeps_only_the_modules_it_has() {
        let d = std::env::temp_dir().join(format!("bitx-java-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("money")).unwrap();
        std::fs::write(d.join("money/pom.xml"), "<project/>").unwrap();
        std::fs::create_dir_all(d.join("web")).unwrap();
        let pom = "<project><modules>\n  <module>money</module>\n  <module>billing</module>\n  <module>web</module>\n</modules></project>";
        let out = keep_present_modules(pom, &d);
        assert!(out.contains("<module>money</module>") && !out.contains("billing") && !out.contains("<module>web</module>"), "{out}");
        let settings = "pluginManagement { includeBuild(\"build-logic\") }\nrootProject.name = \"shop\"\ninclude(\n  \":money\",\n  \":billing\",\n)\ninclude(\":mockwebserver\")\nproject(\":mockwebserver\").name = \"mws3\"\n";
        std::fs::create_dir_all(d.join("mockwebserver")).unwrap();
        let out = keep_present_projects(settings, &d);
        assert!(out.contains("includeBuild(\"build-logic\")") && out.contains("rootProject.name"), "{out}");
        assert!(out.contains("include(\":money\")") && !out.contains("billing"), "{out}");
        assert!(out.contains("include(\":mws3\")") && out.contains("project(\":mws3\").projectDir = file(\"mockwebserver\")"), "{out}");
        assert_eq!(included_builds(settings), vec!["build-logic".to_string()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_parent_is_pointed_at_where_it_was_written() {
        let pom = "<project><parent><groupId>g</groupId><artifactId>p</artifactId><version>1</version></parent></project>";
        assert!(with_relative_path(pom, "../p/pom.xml").contains("<version>1</version><relativePath>../p/pom.xml</relativePath></parent>"));
        let pom = "<project><parent><relativePath/><artifactId>p</artifactId></parent></project>";
        assert!(with_relative_path(pom, "../p/pom.xml").contains("<parent><relativePath>../p/pom.xml</relativePath><artifactId>"));
        assert_eq!(parent_relative_path("<project><parent><artifactId>p</artifactId></parent></project>").as_deref(), Some("../pom.xml"));
        assert_eq!(parent_relative_path("<project><parent><relativePath /></parent></project>"), None);
    }

    #[test]
    fn a_module_builds_through_the_build_above_it() {
        let d = std::env::temp_dir().join(format!("bitx-java-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("backend/api")).unwrap();
        std::fs::write(d.join("backend/pom.xml"), "<project/>").unwrap();
        std::fs::write(d.join("backend/api/pom.xml"), "<project/>").unwrap();
        assert_eq!(build_root(&d, &d.join("backend/api")), Some(d.join("backend")));
        let groups = by_build_root(&d, &["backend/api".to_string()]);
        assert_eq!(groups, vec![(d.join("backend"), vec!["api".to_string()], vec!["backend/api".to_string()])]);
        std::fs::write(d.join("pom.xml"), "<project/>").unwrap();
        assert_eq!(build_root(&d, &d.join("backend/api")), Some(d.clone()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn gradle_plugins_are_read_however_they_are_written() {
        assert_eq!(gradle_plugins("plugins { kotlin(\"jvm\"); application }\n"), vec!["kotlin.jvm", "application"]);
        assert_eq!(gradle_plugins("plugins {\n    `java-library`\n    id(\"org.springframework.boot\") version \"3.3.4\"\n    id 'maven-publish'\n}\n"), vec!["java-library", "org.springframework.boot", "maven-publish"]);
        assert_eq!(gradle_plugins("apply plugin: 'application'\n"), vec!["application"]);
    }

    #[test]
    fn a_build_failure_lands_on_its_module() {
        let root = Path::new("/w");
        let dirs: Vec<String> = ["money", "billing", "money-api"].iter().map(|s| s.to_string()).collect();
        let out = "[ERROR] /w/money/src/main/java/com/acme/Money.java:[3,5] ';' expected\n";
        assert_eq!(failed_modules(root, out, &dirs), vec!["money".to_string()]);
        assert_eq!(failed_modules(root, "BUILD FAILURE\n", &dirs), dirs);
    }

    /// echoing all but its [ERROR] lines keeps all of the output, each line whole - a last one without a newline too
    #[cfg(unix)]
    #[test]
    fn all_but_errors_keeps_all_of_the_output() {
        let mut c = Command::new("sh");
        c.args(["-c", "echo downloading; echo '[ERROR] no such artifact'; printf done"]);
        let (ok, out) = run_within(&mut c, "the build tool", Echo::AllButErrors, Some(std::time::Duration::from_secs(60))).unwrap();
        assert!(ok);
        assert_eq!(out, "downloading\n[ERROR] no such artifact\ndone");
    }

    /// A build tool run is done when its process exits, though a process it left running (a daemon) holds its output
    /// pipes; and one that doesn't finish is stopped at the limit, saying so with what it printed.
    #[cfg(unix)]
    #[test]
    fn a_run_returns_at_its_exit_and_stops_at_the_limit() {
        let started = std::time::Instant::now();
        let mut c = Command::new("sh");
        c.args(["-c", "sleep 8 & echo built"]);
        let (ok, out) = run_within(&mut c, "the build tool", Echo::Quiet, Some(std::time::Duration::from_secs(60))).unwrap();
        assert!(ok && out.contains("built"), "{out}");
        assert!(started.elapsed() < std::time::Duration::from_secs(6), "waited on the daemon's pipe: {:?}", started.elapsed());
        let mut c = Command::new("sh");
        c.args(["-c", "echo resolving; sleep 30"]);
        let e = run_within(&mut c, "the build tool", Echo::Quiet, Some(std::time::Duration::from_secs(1))).unwrap_err().to_string();
        assert!(e.contains("BITX_BUILD_TOOL_TIMEOUT") && e.contains("resolving"), "{e}");
        let mut c = Command::new("sh");
        c.args(["-c", "echo nope >&2; exit 3"]);
        let (ok, out) = run_within(&mut c, "the build tool", Echo::Quiet, None).unwrap();
        assert!(!ok && out.contains("nope"), "{out}");
    }

    /// An echoed run whose echo can't be written (bitx's stderr a pipe nobody reads) still drains the build tool's
    /// pipes: it returns at its exit with all of its output kept. (Its own process: this one's stderr stays usable.)
    #[cfg(unix)]
    #[test]
    fn a_stalled_stderr_doesnt_stall_an_echoed_run() {
        const CHILD: &str = "BITX_TEST_STALLED_STDERR_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let started = std::time::Instant::now();
            let mut c = Command::new("sh");
            c.args(["-c", "head -c 400000 /dev/zero | tr '\\0' x; echo TAIL-MARK"]);
            // (no panic here: its message would go to the stalled stderr)
            match run_within(&mut c, "the build tool", Echo::All, Some(std::time::Duration::from_secs(10))) {
                Ok((ok, out)) => println!("RESULT ok={ok} kept={} tail={} secs={}", out.len(), out.contains("TAIL-MARK"), started.elapsed().as_secs()),
                Err(e) => println!("RESULT error: {}", e.to_string().lines().next().unwrap_or_default()),
            }
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let mut child = Command::new(exe)
            .args(["--exact", "java::tests::a_stalled_stderr_doesnt_stall_an_echoed_run", "--nocapture", "--test-threads", "1"])
            .env(CHILD, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // (stderr held open, never read)
        let _stalled = child.stderr.take();
        let mut stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = String::new();
            let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
            let _ = tx.send(out);
        });
        let out = rx.recv_timeout(std::time::Duration::from_secs(60));
        let _ = child.kill();
        let _ = child.wait();
        let out = out.expect("the run didn't return within 60s");
        let line = out.lines().find_map(|l| l.find("RESULT ").map(|i| &l[i..])).unwrap_or_else(|| panic!("no result: {out}"));
        assert!(line.contains("ok=true") && line.contains("tail=true"), "{line}");
        let kept: usize = line.split("kept=").nth(1).and_then(|r| r.split(' ').next()).and_then(|n| n.parse().ok()).unwrap();
        assert!(kept >= 400_000, "{line}");
        let secs: u64 = line.split("secs=").nth(1).and_then(|n| n.trim().parse().ok()).unwrap();
        assert!(secs < 10, "waited on the stalled echo: {line}");
    }
}
