//! Test results as Bit records them (`@teambit/tests-results`: TestsResult → TestsFiles → TestResult): what a build
//! writes to its builder data (`aspectsData` entry `teambit.defender/tester`, `data.tests`), which Bit Cloud's Tests
//! tab and the workspace UI read - plus the readers of the language tools' own reports (pytest's and Surefire's /
//! Gradle's JUnit XML, libtest's console output) and the JUnit XML legacy's TesterTask writes as an artifact.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// The tester's aspect id: the `aspectsData` entry Bit's TesterMain.getTestsResults reads.
pub const TESTER: &str = "teambit.defender/tester";
/// Legacy's JUnit artifact path in a component (`artifacts/__bit_junit.xml`: CAPSULE_ARTIFACTS_DIR, tester.task.ts).
pub const JUNIT_ARTIFACT: &str = "artifacts/__bit_junit.xml";

/// A component's test results (legacy's TestsResult).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestsResult {
    pub test_files: Vec<TestsFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub success: Option<bool>,
    /// when the run started, epoch milliseconds (Jest's startTime)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<u64>,
}

/// One test file's results (legacy's TestsFiles): `file` relative to the component's directory.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestsFile {
    pub file: String,
    pub tests: Vec<TestCase>,
    pub pass: usize,
    pub failed: usize,
    pub pending: usize,
    /// milliseconds
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// the file couldn't run (a collection error): what the UI shows instead of its tests (TestsFiles.errorStr)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_str: Option<String>,
}

/// One test (legacy's TestResult).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestCase {
    /// the enclosing suites (classes, modules), outermost first
    pub ancestor: Vec<String>,
    pub name: String,
    /// passed | failed | skipped | pending | todo | disabled | focused
    pub status: String,
    /// milliseconds
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// a failure's message: the field the Tests tab shows (its query reads `error`)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// the failure as legacy's testers record it (TestResult.failureErrOrStr)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_err_or_str: Option<String>,
}

impl TestCase {
    pub fn new(ancestor: Vec<String>, name: impl Into<String>, status: &str, duration: Option<f64>, failure: Option<String>) -> Self {
        let failure = failure.map(|f| f.trim_end().to_string()).filter(|f| !f.is_empty()).or_else(|| (status == "failed").then(|| "failed".to_string()));
        TestCase { ancestor, name: name.into(), status: status.to_string(), duration, error: failure.clone(), failure_err_or_str: failure }
    }
}

impl TestsFile {
    /// A file's results from its tests, the counts and duration computed.
    pub fn new(file: impl Into<String>, tests: Vec<TestCase>) -> Self {
        let count = |s: &[&str]| tests.iter().filter(|t| s.contains(&t.status.as_str())).count();
        let durations: Vec<f64> = tests.iter().filter_map(|t| t.duration).collect();
        TestsFile {
            file: file.into(),
            pass: count(&["passed"]),
            failed: count(&["failed"]),
            pending: count(&["skipped", "pending", "todo", "disabled"]),
            duration: (!durations.is_empty()).then(|| durations.iter().sum()),
            error_str: None,
            tests,
        }
    }

    /// A file that couldn't run.
    pub fn errored(file: impl Into<String>, error: String) -> Self {
        TestsFile { error_str: Some(error), ..TestsFile::new(file, Vec::new()) }
    }
}

impl TestsResult {
    /// A component's results: its files, successful when none failed and (`ran_ok`) the run passed or reported them.
    pub fn new(test_files: Vec<TestsFile>, ran_ok: bool, start: Option<u64>) -> Self {
        let failed = test_files.iter().any(|f| f.failed > 0 || f.error_str.is_some());
        let success = !failed && (ran_ok || !test_files.is_empty());
        TestsResult { test_files, success: Some(success), start }
    }

    /// The builder `aspectsData` entry Bit reads (`{ aspectId: "teambit.defender/tester", data: { tests } }`).
    pub fn aspect_data(&self) -> serde_json::Value {
        serde_json::json!({ "aspectId": TESTER, "data": { "tests": self } })
    }

    /// As JUnit XML, legacy's testsResultsToJUnitFormat (junit-report-builder): a suite named after the component, a
    /// case per test (classname = the test file), a file that couldn't run as a case with an error.
    pub fn junit_xml(&self, component: &str) -> String {
        let attr = crate::test_runner::xml_attr;
        let strip = crate::test_runner::strip_ansi;
        let mut cases = String::new();
        let (mut tests, mut failures, mut errors, mut skipped) = (0, 0, 0, 0);
        for f in &self.test_files {
            if let Some(e) = &f.error_str {
                tests += 1;
                errors += 1;
                cases.push_str(&format!("    <testcase classname=\"{0}\" name=\"{0}\">\n      <error message=\"{1}\"/>\n    </testcase>\n", attr(&f.file), attr(&strip(e))));
            }
            for t in &f.tests {
                tests += 1;
                let time = t.duration.filter(|d| *d > 0.0).map(|d| format!(" time=\"{}\"", d / 1000.0)).unwrap_or_default();
                let mut children = Vec::new();
                if t.status == "failed" {
                    failures += 1;
                    children.push(format!("<failure message=\"{}\"/>", attr(&strip(t.error.as_deref().unwrap_or("failed")))));
                }
                if t.status == "skipped" || t.status == "pending" {
                    skipped += 1;
                    children.push("<skipped/>".to_string());
                }
                let open = format!("    <testcase classname=\"{}\" name=\"{}\"{time}", attr(&f.file), attr(&t.name));
                if children.is_empty() {
                    cases.push_str(&format!("{open}/>\n"));
                } else {
                    cases.push_str(&format!("{open}>\n{}    </testcase>\n", children.iter().map(|c| format!("      {c}\n")).collect::<String>()));
                }
            }
        }
        let timestamp = self.start.and_then(|ms| chrono_iso(ms)).map(|t| format!(" timestamp=\"{t}\"")).unwrap_or_default();
        let head = format!("  <testsuite name=\"{}\"{timestamp} tests=\"{tests}\" failures=\"{failures}\" errors=\"{errors}\" skipped=\"{skipped}\"", attr(component));
        let suite = if cases.is_empty() { format!("{head}/>\n") } else { format!("{head}>\n{cases}  </testsuite>\n") };
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites>\n{suite}</testsuites>")
    }
}

/// Epoch milliseconds as ISO 8601 UTC (`2026-12-24T11:08:25.571Z`, as Date.toISOString writes it).
fn chrono_iso(ms: u64) -> Option<String> {
    let secs = (ms / 1000) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // (days since 1970-01-01 to a civil date: Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    Some(format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3600, rem % 3600 / 60, rem % 60, ms % 1000))
}

// ---- JUnit XML -------------------------------------------------------------------------------------------------

/// A `<testcase>` of a JUnit XML report.
#[derive(Debug, Clone, PartialEq)]
pub struct JunitCase {
    pub classname: String,
    pub name: String,
    /// pytest's `file` (xunit1): where the test function is defined, relative to its rootdir
    pub file: Option<String>,
    /// milliseconds
    pub duration: Option<f64>,
    /// passed | failed | skipped
    pub status: &'static str,
    /// a failure's or error's message and details
    pub message: Option<String>,
    /// an `<error>` rather than a `<failure>`
    pub error: bool,
    /// the `message` attribute of its `<failure>`, `<error>` or `<skipped>` (pytest: `collection failure`)
    pub kind: Option<String>,
}

/// Whether XML 1.0 can't carry character `n`, even as a character reference.
fn illegal_xml_char(n: u32) -> bool {
    (n < 0x20 && !matches!(n, 0x9 | 0xA | 0xD)) || n == 0xFFFE || n == 0xFFFF || (0xD800..=0xDFFF).contains(&n)
}

/// A control character's stand-in while the XML parses (U+E000 + its code), put back by [`restore`].
fn stand_in(n: u32) -> char {
    if n < 0x20 { char::from_u32(0xE000 + n).unwrap_or('\u{FFFD}') } else { '\u{FFFD}' }
}

/// Report XML XML 1.0 can parse: the control characters a test's output brings (Surefire writes ANSI colours'
/// escape as `&#27;`), as references or raw, become stand-ins.
fn sanitize_xml(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(i) = rest.find("&#") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let (radix, digits) = match after.strip_prefix(['x', 'X']) {
            Some(h) => (16, h),
            None => (10, after),
        };
        let end = digits.find(';').filter(|e| *e > 0 && *e <= 8);
        match end.and_then(|e| u32::from_str_radix(&digits[..e], radix).ok().map(|n| (e, n))) {
            Some((e, n)) if illegal_xml_char(n) => {
                out.push(stand_in(n));
                rest = &digits[e + 1..];
            }
            _ => {
                out.push_str("&#");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    if out.chars().any(|c| illegal_xml_char(c as u32)) {
        out = out.chars().map(|c| if illegal_xml_char(c as u32) { stand_in(c as u32) } else { c }).collect();
    }
    out
}

/// Text read from sanitized XML: its control characters back, then terminal colours stripped.
fn restore(s: &str) -> String {
    let back: String = s.chars().map(|c| if ('\u{E000}'..'\u{E020}').contains(&c) { char::from_u32(c as u32 - 0xE000).unwrap_or(c) } else { c }).collect();
    crate::test_runner::strip_ansi(&back)
}

/// The test cases of a JUnit XML report (`<testsuites>` or a `<testsuite>`, suites nested or not), or why it can't be
/// read.
pub fn parse_junit(xml: &str) -> Result<Vec<JunitCase>, String> {
    let xml = sanitize_xml(xml);
    let doc = roxmltree::Document::parse(&xml).map_err(|e| e.to_string())?;
    Ok(doc
        .descendants()
        .filter(|n| n.has_tag_name("testcase"))
        .map(|n| {
            let child = |tag: &str| n.children().find(|c| c.has_tag_name(tag));
            let failure = child("failure").or_else(|| child("error"));
            let skipped = child("skipped");
            let message = failure.map(|f| {
                let msg = restore(f.attribute("message").unwrap_or_default());
                let text = restore(f.text().unwrap_or_default());
                let (msg, text) = (msg.trim(), text.trim());
                // (the details usually repeat the message: Surefire's stack trace starts with it)
                if text.is_empty() {
                    msg.to_string()
                } else if msg.is_empty() || text.contains(msg) {
                    text.to_string()
                } else {
                    format!("{msg}\n{text}")
                }
            });
            JunitCase {
                classname: restore(n.attribute("classname").unwrap_or_default()),
                name: restore(n.attribute("name").unwrap_or_default()),
                file: n.attribute("file").map(String::from),
                duration: n.attribute("time").and_then(|t| t.replace(',', "").parse::<f64>().ok()).map(|s| (s * 1000.0 * 1000.0).round() / 1000.0),
                status: if failure.is_some() { "failed" } else if skipped.is_some() { "skipped" } else { "passed" },
                error: failure.is_some_and(|f| f.has_tag_name("error")),
                kind: failure.or(skipped).and_then(|f| f.attribute("message")).map(String::from),
                message,
            }
        })
        .collect())
}

/// Cases grouped by their file, in the order first seen: `(file, cases)`.
fn by_file<T>(items: impl IntoIterator<Item = (String, T)>) -> Vec<(String, Vec<T>)> {
    let mut out: Vec<(String, Vec<T>)> = Vec::new();
    for (file, item) in items {
        match out.iter_mut().find(|(f, _)| *f == file) {
            Some((_, list)) => list.push(item),
            None => out.push((file, vec![item])),
        }
    }
    out
}

// ---- pytest ----------------------------------------------------------------------------------------------------

/// Where a pytest run's JUnit report is, for a build that records its results.
#[derive(Debug, Clone, PartialEq)]
pub enum PytestReport {
    /// bitx's: `--junitxml=<path>` added to the run
    Ours(std::path::PathBuf),
    /// the repository's own (its pytest options set `--junitxml`): read where they write it, nothing added
    Theirs(std::path::PathBuf),
    /// its pytest options turn the plugin off (`-p no:junitxml`): nothing recorded
    Off,
}

/// What pytest makes of a run of test files: its rootdir (the names in its report are relative to it) and the options
/// its configuration file adds (`addopts`, and `PYTEST_ADDOPTS`), as words.
#[derive(Debug, Clone, PartialEq)]
pub struct PytestConfig {
    pub rootdir: std::path::PathBuf,
    pub addopts: Vec<String>,
    /// where its configuration says its tests are (`testpaths`: relative to the rootdir, globs allowed)
    pub testpaths: Vec<String>,
}

/// What bitx reads of a pytest configuration file.
#[derive(Debug, Clone, Default, PartialEq)]
struct Settings {
    addopts: Vec<String>,
    testpaths: Vec<String>,
}

/// `key` of `[section]` in an ini file (`key = value` or `key: value`, continuation lines indented); None when the
/// file has no such section, Some("") when the section has no such key.
fn ini_value(src: &str, section: &str, key: &str) -> Option<String> {
    let mut inside = false;
    let mut found_section = false;
    let mut value: Option<String> = None;
    for line in src.lines() {
        let t = line.trim();
        if t.starts_with('#') || t.starts_with(';') {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            if value.is_some() {
                break;
            }
            inside = t[1..t.len() - 1].trim() == section;
            found_section |= inside;
            continue;
        }
        if !inside {
            continue;
        }
        match &mut value {
            Some(v) if line.starts_with([' ', '\t']) && !t.is_empty() => {
                v.push(' ');
                v.push_str(t);
            }
            Some(_) => break,
            None => {
                let at = t.find(['=', ':']);
                if let Some(i) = at {
                    if t[..i].trim() == key {
                        value = Some(t[i + 1..].trim().to_string());
                    }
                }
            }
        }
    }
    found_section.then(|| value.unwrap_or_default())
}

/// The pytest options a configuration file sets (`addopts`), read as pytest reads that file - by its name, else
/// (one given with `-c`) its suffix; None when it isn't pytest's configuration (a tox.ini without `[pytest]`, a
/// pyproject.toml without `[tool.pytest]` / `[tool.pytest.ini_options]`). pytest.toml, .pytest.toml, pytest.ini and
/// .pytest.ini always are, even empty.
fn load_config(path: &Path) -> Option<Settings> {
    let src = std::fs::read_to_string(path).ok()?;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let toml_list = |t: &toml::Value, key: &str, split: fn(&str) -> Vec<String>| match t.get(key) {
        Some(toml::Value::String(s)) => split(s),
        Some(toml::Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
        _ => Vec::new(),
    };
    let toml_addopts = |t: &toml::Value| Settings { addopts: toml_list(t, "addopts", shell_words), testpaths: toml_list(t, "testpaths", |s| s.split_whitespace().map(String::from).collect()) };
    let tool_pytest = |doc: &toml::Value| {
        let tool = doc.get("tool").and_then(|t| t.get("pytest"))?;
        Some(toml_addopts(tool.get("ini_options").unwrap_or(tool)))
    };
    let ini = |section: &str| {
        let addopts = ini_value(&src, section, "addopts")?;
        Some(Settings { addopts: shell_words(&addopts), testpaths: ini_value(&src, section, "testpaths").unwrap_or_default().split_whitespace().map(String::from).collect() })
    };
    match name.as_str() {
        "pytest.toml" | ".pytest.toml" => Some(toml::from_str::<toml::Value>(&src).ok().and_then(|d| d.get("pytest").map(toml_addopts)).unwrap_or_default()),
        "pytest.ini" | ".pytest.ini" => Some(ini("pytest").unwrap_or_default()),
        "pyproject.toml" => tool_pytest(&toml::from_str(&src).ok()?),
        "tox.ini" => ini("pytest"),
        "setup.cfg" => ini("tool:pytest"),
        _ => match path.extension().and_then(|x| x.to_str()) {
            Some("ini") => ini("pytest"),
            Some("cfg") => ini("tool:pytest"),
            Some("toml") => {
                let doc: toml::Value = toml::from_str(&src).ok()?;
                tool_pytest(&doc).or_else(|| doc.get("pytest").map(toml_addopts))
            }
            _ => None,
        },
    }
}

/// The configuration files pytest looks for in a directory, in its order (CONFIG_LOADERS_BY_NAME).
const PYTEST_CONFIG_NAMES: &[&str] = &["pytest.toml", ".pytest.toml", "pytest.ini", ".pytest.ini", "pyproject.toml", "tox.ini", "setup.cfg"];

/// pytest's `locate_config`: from each of `dirs` up, the first directory with a configuration file - the rootdir,
/// and its options; else the first pyproject.toml it passed, without one, as the rootdir.
fn locate_config(dirs: &[std::path::PathBuf]) -> Option<(std::path::PathBuf, Settings)> {
    let mut pyproject: Option<std::path::PathBuf> = None;
    for dir in dirs {
        for base in dir.ancestors() {
            for name in PYTEST_CONFIG_NAMES {
                let p = base.join(name);
                if !p.is_file() {
                    continue;
                }
                if *name == "pyproject.toml" && pyproject.is_none() {
                    pyproject = Some(base.to_path_buf());
                }
                if let Some(opts) = load_config(&p) {
                    return Some((base.to_path_buf(), opts));
                }
            }
        }
    }
    pyproject.map(|d| (d, Settings::default()))
}

/// pytest's rootdir and configured options for a run of `specs` (relative to the workspace `root`, run from it), as
/// pytest's `determine_setup` finds them. `PYTEST_ADDOPTS` comes first: its `-c`/`--config-file` names the
/// configuration (its directory the rootdir), its `--rootdir` sets the rootdir - an ini file's own `--rootdir`
/// doesn't. Else the configuration from the specs' common ancestor up (or the nearest pyproject.toml without one);
/// else the nearest setup.py's directory; else the configuration from each spec's directory up; else the common
/// ancestor of the workspace and the specs' ancestor.
pub fn pytest_config(root: &Path, specs: &[String]) -> PytestConfig {
    pytest_config_with(root, specs, std::env::var("PYTEST_ADDOPTS").ok().as_deref())
}

/// [`pytest_config`] with `PYTEST_ADDOPTS` given.
fn pytest_config_with(root: &Path, specs: &[String], env_addopts: Option<&str>) -> PytestConfig {
    let env = env_addopts.map(shell_words).unwrap_or_default();
    let value_of = |flags: &[&str]| -> Option<String> {
        let mut found = None;
        for (i, w) in env.iter().enumerate() {
            for f in flags {
                if let Some(v) = w.strip_prefix(&format!("{f}=")) {
                    found = Some(v.to_string());
                } else if w == f {
                    found = env.get(i + 1).cloned();
                } else if f.len() == 2 && w.starts_with(f) && w.len() > 2 {
                    // (`-cfile`)
                    found = Some(w[2..].to_string());
                }
            }
        }
        found
    };
    let dirs: Vec<std::path::PathBuf> = specs.iter().filter_map(|s| root.join(s).parent().map(Path::to_path_buf)).filter(|d| d.is_dir()).collect();
    let mut ancestor: Option<std::path::PathBuf> = None;
    for dir in &dirs {
        ancestor = Some(match ancestor {
            None => dir.clone(),
            Some(a) => a.ancestors().find(|x| dir.starts_with(x)).map(Path::to_path_buf).unwrap_or_else(|| root.to_path_buf()),
        });
    }
    let ancestor = ancestor.unwrap_or_else(|| root.to_path_buf());
    let (mut rootdir, settings) = if let Some(file) = value_of(&["-c", "--config-file"]) {
        let file = root.join(file);
        let opts = load_config(&file).unwrap_or_default();
        (if file.is_file() { file.parent().map(Path::to_path_buf).unwrap_or_else(|| ancestor.clone()) } else { ancestor.clone() }, opts)
    } else if let Some(found) = locate_config(std::slice::from_ref(&ancestor)) {
        found
    } else if let Some(d) = ancestor.ancestors().find(|d| d.join("setup.py").is_file()) {
        (d.to_path_buf(), Settings::default())
    } else if let Some(found) = (dirs.len() > 1 || dirs.first() != Some(&ancestor)).then(|| locate_config(&dirs)).flatten() {
        found
    } else {
        let common = root.ancestors().find(|x| ancestor.starts_with(x)).map(Path::to_path_buf);
        (common.filter(|c| c.parent().is_some()).unwrap_or_else(|| ancestor.clone()), Settings::default())
    };
    if let Some(d) = value_of(&["--rootdir"]) {
        // (environment variables in it expanded, as pytest does)
        rootdir = root.join(expand_vars(&d, &|k| std::env::var(k).ok()));
    }
    let Settings { mut addopts, testpaths } = settings;
    addopts.extend(env);
    PytestConfig { rootdir, addopts, testpaths }
}

/// `$NAME` and `${NAME}` replaced by their values (`var`), as Python's os.path.expandvars: an unknown one left as it is.
fn expand_vars(s: &str, var: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let (name, len) = match after.strip_prefix('{') {
            Some(b) => match b.find('}') {
                Some(e) => (&b[..e], e + 2),
                None => ("", 0),
            },
            None => {
                let e = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(after.len());
                (&after[..e], e)
            }
        };
        match (!name.is_empty()).then(|| var(name)).flatten() {
            Some(v) => {
                out.push_str(&v);
                rest = &after[len..];
            }
            None => {
                out.push('$');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A command line's words, quotes removed (as pytest's shlex splits addopts).
fn shell_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                any = true;
            }
            None if c.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            None => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Where the run's JUnit report goes (`ours`: bitx's path), given pytest's options for it (`root`: where it runs).
pub fn pytest_report(config: &PytestConfig, root: &Path, ours: std::path::PathBuf) -> PytestReport {
    let words = &config.addopts;
    let mut theirs: Option<String> = None;
    for (i, w) in words.iter().enumerate() {
        let plugin = if w == "-p" { words.get(i + 1).map(String::as_str) } else { w.strip_prefix("-p") };
        if plugin.is_some_and(|p| p.trim() == "no:junitxml") {
            return PytestReport::Off;
        }
        for flag in ["--junitxml", "--junit-xml"] {
            if let Some(v) = w.strip_prefix(&format!("{flag}=")).filter(|v| !v.is_empty()) {
                theirs = Some(v.to_string());
            } else if w == flag {
                // (a trailing flag with no value: pytest would refuse it; nothing to read)
                if let Some(v) = words.get(i + 1).filter(|v| !v.starts_with('-')) {
                    theirs = Some(v.clone());
                }
            }
        }
    }
    match theirs {
        // (relative to where pytest runs: the workspace root)
        Some(p) => PytestReport::Theirs(root.join(p)),
        None => PytestReport::Ours(ours),
    }
}

/// A folder holds a Python project of its own: a pyproject.toml declaring one (`[project]`, `[tool.poetry]` or a
/// `[build-system]` - one of tool settings only, as a docs folder's, isn't), a setup.py, or a setup.cfg with
/// `[metadata]` or `[options]`.
fn own_python_project(d: &Path) -> bool {
    if d.join("setup.py").is_file() {
        return true;
    }
    if let Some(v) = std::fs::read_to_string(d.join("pyproject.toml")).ok().and_then(|t| t.parse::<toml::Table>().ok()) {
        if v.contains_key("project") || v.contains_key("build-system") || v.get("tool").and_then(|t| t.get("poetry")).is_some() {
            return true;
        }
    }
    std::fs::read_to_string(d.join("setup.cfg")).is_ok_and(|t| t.lines().any(|l| matches!(l.trim(), "[metadata]" | "[options]")))
}

/// The test files of a Python project in `dir` (relative to it) its own pytest runs: none in a folder of another project
/// under it (`own_python_project` - an example app, a component or not: its tests need its own install, its conftest
/// imports its own package), and only those under its configuration's `testpaths` when that configuration is the
/// project's own (its rootdir the project's folder, where pytest applies testpaths; globs as Python's `glob`, a `*`
/// not crossing a `/`; none matching anything: pytest runs them all). Also: the nested projects' folders whose test
/// files were left out.
pub fn pytest_collects(dir: &Path, files: Vec<String>) -> (Vec<String>, Vec<String>) {
    let nested_project = |f: &str| -> Option<String> {
        let mut p = Path::new(f).parent();
        let mut found = None;
        while let Some(d) = p.filter(|d| !d.as_os_str().is_empty()) {
            if own_python_project(&dir.join(d)) {
                found = Some(d.to_string_lossy().replace('\\', "/"));
            }
            p = d.parent();
        }
        found
    };
    let mut skipped: Vec<String> = Vec::new();
    let files: Vec<String> = files
        .into_iter()
        .filter(|f| match nested_project(f) {
            Some(d) => {
                if !skipped.contains(&d) {
                    skipped.push(d);
                }
                false
            }
            None => true,
        })
        .collect();
    skipped.sort();
    if files.is_empty() {
        return (files, skipped);
    }
    let config = pytest_config(dir, &files);
    if config.testpaths.is_empty() || config.rootdir != dir {
        return (files, skipped);
    }
    let paths: Vec<&str> = config.testpaths.iter().map(|t| t.trim_start_matches("./").trim_end_matches('/')).collect();
    let under: Vec<globset::GlobMatcher> = paths.iter().filter_map(|t| globset::GlobBuilder::new(t).literal_separator(true).build().ok().map(|g| g.compile_matcher())).collect();
    let in_testpaths = |f: &String| {
        let mut p = Some(Path::new(f.as_str()));
        while let Some(x) = p.filter(|x| !x.as_os_str().is_empty()) {
            if under.iter().any(|g| g.is_match(x)) {
                return true;
            }
            p = x.parent();
        }
        false
    };
    let selected: Vec<String> = files.iter().filter(|f| in_testpaths(f)).cloned().collect();
    // (pytest: testpaths matching no path - none there - and it collects from its rootdir)
    let any_exists = paths.iter().any(|t| if t.contains(['*', '?', '[']) { false } else { dir.join(t).exists() });
    if selected.is_empty() && !any_exists {
        return (files, skipped);
    }
    (selected, skipped)
}

/// The note on test files left out because they're another project's: `money: the tests in examples/js aren't run
/// here: each is a Python project of its own`
pub fn nested_tests_note(component: &str, skipped: &[String]) -> Option<String> {
    (!skipped.is_empty()).then(|| format!("{component}: the tests in {} aren't run with it: {} a Python project of its own (run them there)", skipped.join(", "), if skipped.len() == 1 { "it's" } else { "each is" }))
}

/// `to` relative to the directory `from`, `..` where it's outside (both absolute, compared as written).
fn relative_to(from: &Path, to: &Path) -> String {
    let f: Vec<_> = from.components().collect();
    let t: Vec<_> = to.components().collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = std::iter::repeat_n("..".to_string(), f.len() - common).collect();
    parts.extend(t[common..].iter().map(|c| c.as_os_str().to_string_lossy().to_string()));
    parts.join("/")
}

/// Where a pytest run's results go: each component's test files, and those it couldn't place.
#[derive(Debug, Default)]
pub struct PytestResults {
    pub components: Vec<(String, Vec<TestsFile>)>,
    /// cases no test file collected, by their names
    pub unplaced: Vec<String>,
}

/// pytest's JUnit XML (either family) split per component: `components` are each component's directory and its test
/// files, relative to the workspace `root`; `rootdir` pytest's. A case belongs to the module that collected it: its
/// `classname` is that module's path relative to the rootdir, dotted (pytest's `mangle_test_address`: `..` for one
/// outside it), then its classes - a test a class inherits from a base class elsewhere is the collecting module's.
/// When the rootdir isn't what was expected, a classname ending with a test file's dotted path still places it
/// (then xunit1's `file`); a case nothing places is counted as unplaced. A module that couldn't be collected is its
/// file's error; a report that can't be read, each test file's.
pub fn pytest_results(xml: &str, root: &Path, rootdir: &Path, components: &[(String, Vec<String>)]) -> PytestResults {
    let norm = |p: &str| p.replace('\\', "/").trim_start_matches("./").trim_end_matches('/').to_string();
    let rel_of = |dir: &str, spec: &str| {
        let d = norm(dir);
        let s = norm(spec);
        if d.is_empty() || d == "." { s } else { s.strip_prefix(&format!("{d}/")).map(String::from).unwrap_or(s) }
    };
    let cases = match parse_junit(xml) {
        Ok(c) => c,
        Err(e) => {
            let why = format!("pytest's JUnit report couldn't be read: {e}");
            return PytestResults { components: components.iter().map(|(d, specs)| (d.clone(), specs.iter().map(|s| TestsFile::errored(rel_of(d, s), why.clone())).collect())).collect(), unplaced: Vec::new() };
        }
    };
    // every test file: (spec, its component's dir, its module as the report names it, its dotted path in the workspace)
    let dotted = |p: &str| p.trim_end_matches(".py").replace('/', ".");
    let specs: Vec<(String, &String, String, String)> = components
        .iter()
        .flat_map(|(d, s)| s.iter().map(move |s| (norm(s), d)))
        .map(|(s, d)| {
            let module = dotted(&relative_to(rootdir, &root.join(&s)));
            let full = dotted(&s);
            (s, d, module, full)
        })
        .collect();
    let at_boundary = |name: &str, m: &str, i: usize| (i == 0 || name[..i].ends_with('.')) && (i + m.len() == name.len() || name[i + m.len()..].starts_with('.'));
    // (spec index, the module part of the name) of a case
    let place = |c: &JunitCase| -> Option<(usize, String)> {
        let name = if c.classname.is_empty() { c.name.as_str() } else { c.classname.as_str() };
        // as the rootdir says: the longest module the name starts with
        let exact = specs.iter().enumerate().filter(|(_, (_, _, m, _))| !m.is_empty() && name.starts_with(m.as_str()) && at_boundary(name, m, 0)).max_by_key(|(_, (_, _, m, _))| m.len());
        if let Some((i, (_, _, m, _))) = exact {
            return Some((i, m.clone()));
        }
        // else: the test file whose dotted path - all of it, after whatever the rootdir above put first; or its end,
        // after only `..`s - the name holds at dot boundaries, the most of it
        let mut best: Option<(usize, usize, String)> = None;
        for (i, (_, _, _, full)) in specs.iter().enumerate() {
            let segs: Vec<&str> = full.split('.').collect();
            for k in (1..=segs.len()).rev() {
                let m = segs[segs.len() - k..].join(".");
                let hit = name.match_indices(m.as_str()).map(|(at, _)| at).find(|&at| at_boundary(name, &m, at) && (k == segs.len() || name[..at].chars().all(|ch| ch == '.')));
                if let Some(at) = hit {
                    if best.as_ref().is_none_or(|(bk, _, _)| k > *bk) {
                        best = Some((k, i, name[..at + m.len()].to_string()));
                    }
                    break;
                }
            }
        }
        if let Some((_, i, m)) = best {
            return Some((i, m));
        }
        // else xunit1's `file`, where the function is defined
        let file = norm(c.file.as_deref()?);
        specs.iter().position(|(s, _, _, _)| *s == file || s.ends_with(&format!("/{file}"))).map(|i| (i, String::new()))
    };
    let mut per: Vec<(String, Vec<(String, JunitCase)>)> = components.iter().map(|(d, _)| (d.clone(), Vec::new())).collect();
    let mut unplaced = Vec::new();
    for c in cases {
        let Some((i, module)) = place(&c) else {
            unplaced.push(if c.classname.is_empty() { c.name } else { format!("{}::{}", c.classname, c.name) });
            continue;
        };
        let (spec, dir, _, _) = &specs[i];
        let mut c = c;
        c.classname = if module.is_empty() { String::new() } else { c.classname.strip_prefix(&module).map(|r| r.trim_start_matches('.').to_string()).unwrap_or_default() };
        if let Some((_, list)) = per.iter_mut().find(|(d, _)| d == *dir) {
            list.push((rel_of(dir, spec), c));
        }
    }
    let components = per
        .into_iter()
        .map(|(dir, cases)| {
            let files = by_file(cases)
                .into_iter()
                .map(|(file, cases)| {
                    // (pytest's collection error: a case with no class, named after the module, its `<error>` saying
                    // "collection failure" - the file couldn't run)
                    if let Some(e) = cases.iter().find(|c| c.error && c.kind.as_deref() == Some("collection failure")) {
                        return TestsFile::errored(file, e.message.clone().unwrap_or_else(|| "collection failure".into()));
                    }
                    // (a module skipped at collection: no tests)
                    let tests = cases.into_iter().filter(|c| c.kind.as_deref() != Some("collection skipped")).map(|c| TestCase::new(split_nonempty(&c.classname, '.'), c.name, c.status, c.duration, c.message)).collect();
                    TestsFile::new(file, tests)
                })
                .collect();
            (dir, files)
        })
        .collect();
    PytestResults { components, unplaced }
}

fn split_nonempty(s: &str, sep: char) -> Vec<String> {
    s.split(sep).filter(|p| !p.is_empty()).map(String::from).collect()
}

// ---- JUnit (Surefire, Gradle) ----------------------------------------------------------------------------------

/// Where a module's test run writes its JUnit XML reports: Gradle's `build/test-results/test`, Surefire's
/// `target/surefire-reports`.
pub fn jvm_report_dir(module: &Path, gradle: bool) -> std::path::PathBuf {
    if gradle { module.join("build").join("test-results").join("test") } else { module.join("target").join("surefire-reports") }
}

/// Removes a Maven module's earlier Surefire reports, so what's read after a run is that run's (Surefire never
/// removes a report; Gradle replaces its own, and its test task stays up to date when they're kept).
pub fn clear_surefire_reports(module: &Path) {
    for e in std::fs::read_dir(jvm_report_dir(module, false)).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.starts_with("TEST-") && n.ends_with(".xml") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// A module's results from its JUnit reports: each class's tests in its source file (under the module's `src`, a test
/// source root first; the class's path when there's none), nested classes as ancestors. A report that can't be read
/// is its class's file's error. The reports this run wrote (`since` it started) when there are any; else, for Gradle,
/// the module's earlier ones when its test task was up to date - its build root's run passed (every task ran or was
/// up to date), or they hold no failure (a failed test task is never up to date) and nothing under `build/classes`
/// was compiled after them (its tests' inputs unchanged); not when its test task didn't run this time (its compile
/// broken, the build stopped before it).
pub fn jvm_results(module: &Path, gradle: bool, since: std::time::SystemTime, passed: bool) -> Vec<TestsFile> {
    let sources = source_files(&module.join("src"));
    let file_of = |class_path: &str| {
        let found: Vec<&String> = sources.iter().filter(|s| [".java", ".kt"].iter().any(|x| *s == &format!("{class_path}{x}") || s.ends_with(&format!("/{class_path}{x}")))).collect();
        found.iter().find(|s| s.starts_with("test/")).or(found.first()).map(|s| format!("src/{s}"))
    };
    let all: Vec<_> = std::fs::read_dir(jvm_report_dir(module, gradle)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("TEST-")) && p.extension().is_some_and(|x| x == "xml")).collect();
    let fresh: Vec<_> = all.iter().filter(|p| written_since(p, since)).cloned().collect();
    let mut reports = if !fresh.is_empty() {
        fresh
    } else if gradle && !all.is_empty() && (passed || up_to_date_reports(module, &all)) {
        all
    } else {
        Vec::new()
    };
    reports.sort();
    let mut cases: Vec<JunitCase> = Vec::new();
    let mut unreadable: Vec<TestsFile> = Vec::new();
    for r in reports {
        match std::fs::read_to_string(&r).map_err(|e| e.to_string()).and_then(|x| parse_junit(&x)) {
            Ok(c) => cases.extend(c),
            Err(e) => {
                // (`TEST-com.acme.CalcTest.xml`: the class it reports)
                let name = r.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let class = name.trim_start_matches("TEST-").trim_end_matches(".xml");
                let class_path = class.split('$').next().unwrap_or(class).replace('.', "/");
                unreadable.push(TestsFile::errored(file_of(&class_path).unwrap_or(class_path), format!("its test report {name} couldn't be read: {e}")));
            }
        }
    }
    let mut files = jvm_files(cases, file_of);
    files.extend(unreadable);
    files
}

/// Whether a Gradle module's earlier reports are its up-to-date test task's: none holds a failure, and nothing under
/// its `build/classes` is newer than the newest of them.
fn up_to_date_reports(module: &Path, reports: &[std::path::PathBuf]) -> bool {
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(newest) = reports.iter().filter_map(|r| mtime(r)).max() else { return false };
    let failing = reports.iter().any(|r| std::fs::read_to_string(r).map_err(|e| e.to_string()).and_then(|x| parse_junit(&x)).map_or(true, |cases| cases.iter().any(|c| c.status == "failed")));
    if failing {
        return false;
    }
    let classes = module.join("build").join("classes");
    !source_files(&classes).iter().any(|f| mtime(&classes.join(f)).is_some_and(|m| m > newest))
}

/// Whether `file` was written at or after `since` (a coarse file system's second allowed for).
pub fn written_since(file: &Path, since: std::time::SystemTime) -> bool {
    std::fs::metadata(file).and_then(|m| m.modified()).is_ok_and(|m| m + std::time::Duration::from_secs(2) >= since)
}

/// JUnit cases as test files: `file_of` maps a class's path (`com/acme/CalcTest`) to its source file.
pub fn jvm_files(cases: Vec<JunitCase>, file_of: impl Fn(&str) -> Option<String>) -> Vec<TestsFile> {
    let mut seen = std::collections::HashSet::new();
    let items = cases.into_iter().filter(|c| seen.insert((c.classname.clone(), c.name.clone()))).map(|c| {
        let (outer, nested) = c.classname.split_once('$').unwrap_or((&c.classname, ""));
        let class_path = outer.replace('.', "/");
        let file = file_of(&class_path).unwrap_or(class_path);
        // (Gradle names a method `adds()`, Surefire `adds`)
        let name = c.name.strip_suffix("()").unwrap_or(&c.name).to_string();
        (file, TestCase::new(split_nonempty(nested, '$'), name, c.status, c.duration, c.message))
    });
    by_file(items).into_iter().map(|(f, tests)| TestsFile::new(f, tests)).collect()
}

/// The files under `dir`, relative to it (`/`-separated).
fn source_files(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(rel) = p.strip_prefix(dir) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    out
}

// ---- libtest ---------------------------------------------------------------------------------------------------

/// A test target cargo announces on stderr: `Running unittests src/lib.rs (…)` → (`src/lib.rs`, false), `Doc-tests x`
/// → (``, true).
fn cargo_target(line: &str) -> Option<(String, bool)> {
    if !line.starts_with(' ') {
        return None;
    }
    let t = line.trim_start();
    if let Some(rest) = t.strip_prefix("Running ") {
        let rest = rest.strip_prefix("unittests ").unwrap_or(rest);
        return Some((rest.rsplit_once(" (").map(|(f, _)| f).unwrap_or(rest).trim().replace('\\', "/"), false));
    }
    t.starts_with("Doc-tests ").then(|| (String::new(), true))
}

/// A crate's results from `cargo test`'s output, its stdout and stderr in one stream in the order they came. Each
/// libtest run - from its `running N tests` to its `test result:` - is the binary cargo announced last before it
/// (`Running <file> (…)`, `Doc-tests`: its file), so an announcement that came early doesn't move a run's results;
/// in it, `test <name> ... ok|FAILED|ignored` lines (doc tests named `<file> - <item> (line n)`), and each failed
/// test's `---- <name> stdout ----` block, its text up to the next failed test's block or libtest's list of the
/// failures - what a test printed never ends it. A binary with no libtest run (`harness = false`) just has no tests.
/// No durations (libtest reports none).
pub fn libtest_results(output: &str) -> Vec<TestsFile> {
    let output = crate::test_runner::strip_ansi(output);
    parse_libtest(&output.lines().map(|l| (Stream::Either, l)).collect::<Vec<_>>())
}

/// The stream an output line came on: cargo announces its test binaries on stderr, libtest reports on stdout (a
/// test's captured output in its failure's block too). `Either`: one stream with both, told apart by their text only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stream {
    Stdout,
    Stderr,
    Either,
}

/// [`libtest_results`] of lines each with the stream it came on (`cargo test`'s stdout and stderr in the order they
/// came): only a stderr line is cargo's announcement, only stdout lines libtest's - a test printing a line like
/// cargo's can't be taken for it.
pub fn libtest_lines(output: &[(Stream, String)]) -> Vec<TestsFile> {
    let stripped: Vec<(Stream, String)> = output.iter().map(|(s, l)| (*s, crate::test_runner::strip_ansi(l))).collect();
    parse_libtest(&stripped.iter().map(|(s, l)| (*s, l.as_str())).collect::<Vec<_>>())
}

/// A libtest run being read: the binary it's for (`awaiting`: not announced yet - the next announcement is its), the
/// tests it reported (raw name, status) and its failures' text (raw name, text).
struct LibtestRun {
    file: String,
    doc: bool,
    awaiting: bool,
    failed: Vec<String>,
    tests: Vec<(String, &'static str)>,
    failures: Vec<(String, String)>,
}

impl LibtestRun {
    /// Its tests, under its file (a doc test under the file its name gives): (file, (raw name, ancestor, short name,
    /// status)), and its failures (file, raw name, text).
    fn finish(self, items: &mut Vec<(String, (String, Vec<String>, String, &'static str))>, failures: &mut Vec<(String, String, String)>) {
        for (name, status) in self.tests {
            let (test_file, full) = if self.doc {
                // `src/lib.rs - add (line 1)`
                match name.split_once(" - ") {
                    Some((f, item)) => (f.trim().replace('\\', "/"), item.trim().to_string()),
                    None => (self.file.clone(), name.clone()),
                }
            } else {
                (self.file.clone(), name.strip_suffix(" - should panic").unwrap_or(&name).to_string())
            };
            let (ancestor, short) = if self.doc {
                (Vec::new(), full.clone())
            } else {
                let mut parts: Vec<String> = full.split("::").map(String::from).collect();
                let short = parts.pop().unwrap_or_default();
                (parts, short)
            };
            items.push((test_file, (name, ancestor, short, status)));
        }
        failures.extend(self.failures.into_iter().map(|(n, t)| (self.file.clone(), n, t)));
    }
}

/// Cargo announced binary `t`: the run in progress's if it awaits its announcement, else the next run's.
fn announce(t: (String, bool), announced: &mut (String, bool), taken: &mut bool, run: Option<&mut LibtestRun>) {
    match run {
        Some(r) if r.awaiting => {
            r.file = t.0.clone();
            r.doc = t.1;
            r.awaiting = false;
            *taken = true;
        }
        _ => *taken = false,
    }
    *announced = t;
}

fn parse_libtest(tagged: &[(Stream, &str)]) -> Vec<TestsFile> {
    let lines: Vec<&str> = tagged.iter().map(|(_, l)| *l).collect();
    // cargo's lines and libtest's, by the stream they came on (either, in one stream)
    let cargo = |i: usize| tagged[i].0 != Stream::Stdout;
    let libtest = |i: usize| tagged[i].0 != Stream::Stderr;
    // (file, (raw name, ancestor, short name, status))
    let mut items: Vec<(String, (String, Vec<String>, String, &'static str))> = Vec::new();
    // (file, raw name, text)
    let mut failures: Vec<(String, String, String)> = Vec::new();
    // the most recent target cargo announced (and whether a run took it already), and the libtest run in progress
    let mut announced: (String, bool) = (String::new(), false);
    let mut announced_taken = true;
    let mut run: Option<LibtestRun> = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let at = i;
        i += 1;
        if let Some(t) = cargo_target(line).filter(|_| cargo(at)) {
            announce(t, &mut announced, &mut announced_taken, run.as_mut());
            continue;
        }
        if !libtest(at) {
            continue;
        }
        // a run starts with libtest's `running N tests`: it's the binary cargo announced last - or, its streams told
        // apart, the one cargo announces next when it hasn't yet (cargo's stderr and libtest's stdout are read apart:
        // libtest's first lines can come before cargo's announcement of its binary)
        if line.strip_prefix("running ").is_some_and(|r| r.split_whitespace().next().is_some_and(|n| n.parse::<u64>().is_ok()) && (r.ends_with(" tests") || r.ends_with(" test"))) {
            if let Some(done) = run.take() {
                done.finish(&mut items, &mut failures);
            }
            let awaiting = announced_taken && tagged[at].0 == Stream::Stdout;
            announced_taken = true;
            run = Some(LibtestRun { file: announced.0.clone(), doc: announced.1, awaiting, failed: Vec::new(), tests: Vec::new(), failures: Vec::new() });
            continue;
        }
        let Some(r) = run.as_mut() else { continue };
        if line.starts_with("test result: ") {
            if let Some(done) = run.take() {
                done.finish(&mut items, &mut failures);
            }
            continue;
        }
        let header = |l: &str| l.strip_prefix("---- ").and_then(|l| l.strip_suffix(" stdout ----").or_else(|| l.strip_suffix(" stderr ----"))).map(String::from);
        if let Some(name) = header(line).filter(|n| r.failed.contains(n)) {
            // a failure's block: what the test printed - whatever it looks like - until the next failed test's block,
            // or libtest's `failures:` list of the failed tests that follows the blocks
            let failed = r.failed.clone();
            let ends_at = |j: usize| -> bool {
                if !libtest(j) {
                    return false;
                }
                if header(lines[j]).is_some_and(|n| failed.contains(&n)) {
                    return true;
                }
                lines[j] == "failures:" && (j + 1..lines.len()).filter(|&k| libtest(k)).map(|k| lines[k]).find(|l| !l.trim().is_empty()).is_some_and(|l| l.starts_with("    ") && failed.iter().any(|f| f == l.trim()))
            };
            let mut text: Vec<&str> = Vec::new();
            while i < lines.len() && !ends_at(i) {
                // (cargo's announcement of the next binary may come in between - on stderr, or in one stream by its
                // text: cargo's, not the test's; a stderr line that isn't one isn't the test's captured output either)
                if cargo(i) {
                    if let Some(t) = cargo_target(lines[i]) {
                        announce(t, &mut announced, &mut announced_taken, run.as_mut());
                        i += 1;
                        continue;
                    }
                }
                if libtest(i) {
                    text.push(lines[i]);
                }
                i += 1;
            }
            if let Some(r) = run.as_mut() {
                r.failures.push((name, text.join("\n").trim().to_string()));
            }
            continue;
        }
        let Some(rest) = line.strip_prefix("test ") else { continue };
        let Some((name, outcome)) = rest.rsplit_once(" ... ") else { continue };
        let status = match outcome.trim() {
            "ok" => "passed",
            "FAILED" => "failed",
            o if o.starts_with("ignored") => "skipped",
            _ => continue,
        };
        if status == "failed" {
            r.failed.push(name.to_string());
        }
        r.tests.push((name.to_string(), status));
    }
    if let Some(done) = run.take() {
        done.finish(&mut items, &mut failures);
    }
    let mut files: Vec<TestsFile> = Vec::new();
    for (f, cases) in by_file(items) {
        let tests = cases
            .into_iter()
            .map(|(raw, ancestor, short, status)| {
                let failure = (status == "failed").then(|| failures.iter().find(|(ff, n, _)| *n == raw && *ff == f).or_else(|| failures.iter().find(|(_, n, _)| *n == raw)).map(|(_, _, text)| text.clone())).flatten();
                TestCase::new(ancestor, short, status, None, failure)
            })
            .collect();
        files.push(TestsFile::new(f, tests));
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    const PYTEST: &str = include_str!("fixtures/pytest-xunit1.xml");
    const SUREFIRE_NESTED: &str = include_str!("fixtures/surefire-nested.xml");
    const GRADLE: &str = include_str!("fixtures/gradle.xml");
    const GRADLE_NESTED: &str = include_str!("fixtures/gradle-nested.xml");
    const LIBTEST: &str = include_str!("fixtures/libtest.txt");
    const SUREFIRE_ANSI: &str = include_str!("fixtures/surefire-ansi.xml");

    /// pytest's results run from the workspace `/ws`, its rootdir
    fn split(xml: &str, comps: &[(String, Vec<String>)]) -> Vec<(String, Vec<TestsFile>)> {
        let r = pytest_results(xml, Path::new("/ws"), Path::new("/ws"), comps);
        assert!(r.unplaced.is_empty(), "{:?}", r.unplaced);
        r.components
    }

    fn comps(list: &[(&str, &str)]) -> Vec<(String, Vec<String>)> {
        list.iter().map(|(d, s)| (d.to_string(), if s.is_empty() { vec![] } else { vec![s.to_string()] })).collect()
    }

    #[test]
    fn pytest_cases_split_per_component_dir() {
        let comps = vec![("money".to_string(), vec!["money/tests/test_fmt.py".to_string()]), ("other".to_string(), vec!["other/tests/test_bad.py".to_string()])];
        let r = split(PYTEST, &comps);
        assert_eq!(r.len(), 2);
        let (dir, files) = &r[0];
        assert_eq!(dir, "money");
        assert_eq!(files.len(), 1);
        let f = &files[0];
        assert_eq!(f.file, "tests/test_fmt.py");
        assert_eq!((f.pass, f.failed, f.pending), (4, 1, 1));
        let names: Vec<(&[String], &str, &str)> = f.tests.iter().map(|t| (t.ancestor.as_slice(), t.name.as_str(), t.status.as_str())).collect();
        assert_eq!(names[0], (&[][..], "test_ok", "passed"));
        assert_eq!(names[1], (&[][..], "test_fails", "failed"));
        assert_eq!(names[2], (&[][..], "test_skipped", "skipped"));
        assert_eq!(names[3], (&["TestGroup".to_string()][..], "test_in_class", "passed"));
        assert_eq!(names[4].1, "test_param[1]");
        let failed = &f.tests[1];
        assert!(failed.error.as_deref().unwrap().contains("AssertionError: one is not two"), "{failed:?}");
        assert_eq!(failed.error, failed.failure_err_or_str);
        assert_eq!(f.tests[0].duration, Some(5.0));
        assert_eq!(r[1].1[0].file, "tests/test_bad.py");
        assert_eq!(r[1].1[0].pass, 1);
    }

    #[test]
    fn pytest_results_with_the_rootdir_a_components_dir() {
        // (component a's own pytest.ini: the rootdir is a's dir - b's modules named from it, `..` first
        // (`../b/tests/test_fmt.py` → `...b.tests.test_fmt`); xunit2, pytest's default family, has no `file`)
        let xml = r#"<testsuites><testsuite><testcase classname="tests.test_fmt" name="test_a" time="0.5"/><testcase classname="tests.test_fmt.TestX" name="test_a2" time="0.1"/><testcase classname="...b.tests.test_fmt" name="test_b" time="0.1"/></testsuite></testsuites>"#;
        let c = comps(&[("a", "a/tests/test_fmt.py"), ("b", "b/tests/test_fmt.py")]);
        for rootdir in ["/ws/a", "/ws"] {
            // (the rootdir as pytest picked it, and one that isn't: the names' ends still place them)
            let r = pytest_results(xml, Path::new("/ws"), Path::new(rootdir), &c);
            assert!(r.unplaced.is_empty(), "{rootdir}: {:?}", r.unplaced);
            let a = &r.components[0].1;
            assert_eq!(a.len(), 1, "{rootdir}: {a:?}");
            assert_eq!(a[0].file, "tests/test_fmt.py");
            assert_eq!(a[0].tests.iter().map(|t| (t.ancestor.clone(), t.name.as_str())).collect::<Vec<_>>(), vec![(vec![], "test_a"), (vec!["TestX".to_string()], "test_a2")], "{rootdir}");
            assert_eq!(a[0].tests[0].duration, Some(500.0));
            let b = &r.components[1].1;
            assert_eq!((b.len(), b[0].file.as_str(), b[0].tests[0].name.as_str()), (1, "tests/test_fmt.py", "test_b"), "{rootdir}");
            assert!(b[0].tests[0].ancestor.is_empty(), "{rootdir}: {b:?}");
        }
    }

    #[test]
    fn pytest_results_with_the_rootdir_above_the_workspace() {
        // (a monorepo's root pyproject.toml configures pytest: the workspace is `repo/py`, names start `py.`)
        let xml = r#"<testsuites><testsuite><testcase classname="py.money.tests.test_fmt.TestFmt" name="test_m" time="0.1"/><testcase classname="py.other.tests.test_other" name="test_o" time="0.1"/></testsuite></testsuites>"#;
        let c = comps(&[("money", "money/tests/test_fmt.py"), ("other", "other/tests/test_other.py")]);
        for rootdir in ["/repo", "/repo/py"] {
            let r = pytest_results(xml, Path::new("/repo/py"), Path::new(rootdir), &c);
            assert!(r.unplaced.is_empty(), "{rootdir}: {:?}", r.unplaced);
            assert_eq!(r.components[0].1[0].tests[0].ancestor, vec!["TestFmt"], "{rootdir}");
            assert_eq!(r.components[0].1[0].file, "tests/test_fmt.py");
            assert_eq!(r.components[1].1[0].tests[0].name, "test_o", "{rootdir}");
        }
    }

    #[test]
    fn pytest_results_of_a_run_from_the_projects_folder() {
        // (each project's tests run from its own folder: its specs relative to it; the rootdir its folder, or the
        // workspace's configuration above it)
        let xml_own = r#"<testsuites><testsuite><testcase classname="tests.test_fmt.TestX" name="test_a" time="0.1"/></testsuite></testsuites>"#;
        let xml_above = r#"<testsuites><testsuite><testcase classname="money.tests.test_fmt.TestX" name="test_a" time="0.1"/></testsuite></testsuites>"#;
        for (xml, rootdir) in [(xml_own, "/ws/money"), (xml_above, "/ws")] {
            let r = pytest_results(xml, Path::new("/ws/money"), Path::new(rootdir), &comps(&[(".", "tests/test_fmt.py")]));
            assert!(r.unplaced.is_empty(), "{rootdir}: {:?}", r.unplaced);
            let f = &r.components[0].1[0];
            assert_eq!((f.file.as_str(), f.tests[0].ancestor.clone()), ("tests/test_fmt.py", vec!["TestX".to_string()]), "{rootdir}");
        }
    }

    #[test]
    fn a_pytest_case_no_test_file_collected_is_counted() {
        let xml = r#"<testsuites><testsuite><testcase classname="elsewhere.test_x" name="test_y" time="0.1"/></testsuite></testsuites>"#;
        let r = pytest_results(xml, Path::new("/ws"), Path::new("/ws"), &comps(&[("money", "money/tests/test_fmt.py")]));
        assert_eq!(r.unplaced, vec!["elsewhere.test_x::test_y"]);
        assert!(r.components[0].1.is_empty());
    }

    #[test]
    fn a_pytest_collection_error_is_the_files_error() {
        let xml = r#"<testsuites><testsuite><testcase classname="" name="other.tests.test_bad" file="other/tests/test_bad.py" time="0.000"><error message="collection failure">ImportError while importing test module
E   ModuleNotFoundError: No module named 'nonexistent_module'</error></testcase></testsuite></testsuites>"#;
        let r = split(xml, &[("other".to_string(), vec!["other/tests/test_bad.py".to_string()])]);
        let f = &r[0].1[0];
        assert!(f.error_str.as_deref().unwrap().contains("ModuleNotFoundError"), "{f:?}");
        assert!(f.tests.is_empty());
        assert_eq!(TestsResult::new(r[0].1.clone(), false, None).success, Some(false));
    }

    #[test]
    fn a_pytest_test_inherited_from_another_file_is_the_collecting_modules() {
        // (xunit1's `file` is where the function is defined: base.py, no test file; the classname is the module that
        // collected it)
        let xml = r#"<testsuites><testsuite><testcase classname="money.tests.test_fmt.TestFmt" name="test_shared" file="shared/base.py" line="3" time="0.001"/><testcase classname="money.tests.test_fmt.TestFmt" name="test_own" file="money/tests/test_fmt.py" line="9" time="0.001"/></testsuite></testsuites>"#;
        let r = split(xml, &[("money".to_string(), vec!["money/tests/test_fmt.py".to_string()]), ("shared".to_string(), vec![])]);
        let f = &r[0].1[0];
        assert_eq!(f.file, "tests/test_fmt.py");
        assert_eq!(f.tests.iter().map(|t| (t.ancestor.clone(), t.name.as_str())).collect::<Vec<_>>(), vec![(vec!["TestFmt".to_string()], "test_shared"), (vec!["TestFmt".to_string()], "test_own")]);
        assert!(r[1].1.is_empty());
    }

    #[test]
    fn a_setup_error_of_a_dotted_parametrized_test_is_the_tests_failure() {
        let xml = r#"<testsuites><testsuite><testcase classname="money.tests.test_fmt" name="test_x[1.5]" time="0.001"><error message="failed on setup with &quot;KeyError&quot;">KeyError: 1.5</error></testcase></testsuite></testsuites>"#;
        let r = split(xml, &[("money".to_string(), vec!["money/tests/test_fmt.py".to_string()])]);
        let f = &r[0].1[0];
        assert!(f.error_str.is_none(), "{f:?}");
        assert_eq!((f.tests[0].name.as_str(), f.tests[0].status.as_str()), ("test_x[1.5]", "failed"));
    }

    #[test]
    fn an_unreadable_pytest_report_is_each_test_files_error() {
        let r = split("<testsuites><testsuite", &[("money".to_string(), vec!["money/tests/test_fmt.py".to_string()])]);
        let f = &r[0].1[0];
        assert_eq!(f.file, "tests/test_fmt.py");
        assert!(f.error_str.as_deref().unwrap().contains("couldn't be read"), "{f:?}");
    }

    #[test]
    fn the_pytest_report_follows_the_repositorys_options() {
        let dir = std::env::temp_dir().join(format!("bitx-pytest-opts-{}", uuid::Uuid::new_v4().simple()));
        let ws = dir.join("ws");
        std::fs::create_dir_all(ws.join("money/tests")).unwrap();
        std::fs::create_dir_all(ws.join("other/tests")).unwrap();
        let ours = ws.join("ours.xml");
        let specs = vec!["money/tests/test_a.py".to_string(), "other/tests/test_b.py".to_string()];
        let report = |specs: &[String]| {
            let c = pytest_config_with(&ws, specs, None);
            (pytest_report(&c, &ws, ours.clone()), c.rootdir)
        };
        // (no configuration: the specs' common ancestor is the rootdir)
        assert_eq!(report(&specs), (PytestReport::Ours(ours.clone()), ws.clone()));
        // a pyproject.toml without pytest's table configures nothing; one with it does, the first up from the specs
        std::fs::write(ws.join("pyproject.toml"), "[project]\nname = \"x\"\n").unwrap();
        std::fs::write(dir.join("pyproject.toml"), "[tool.pytest.ini_options]\naddopts = \"-q --junitxml=reports/junit.xml\"\n").unwrap();
        assert_eq!(report(&specs), (PytestReport::Theirs(ws.join("reports/junit.xml")), dir.clone()));
        std::fs::write(ws.join("pyproject.toml"), "[tool.pytest.ini_options]\naddopts = [\"--junit-xml\", \"out.xml\"]\n").unwrap();
        assert_eq!(report(&specs), (PytestReport::Theirs(ws.join("out.xml")), ws.clone()));
        // a component's own pytest.ini: only for a run of its specs alone (pytest takes one file, not a merge)
        std::fs::write(ws.join("money/pytest.ini"), "[pytest]\naddopts:\n    -ra\n    -p no:junitxml\n").unwrap();
        assert_eq!(report(&specs).0, PytestReport::Theirs(ws.join("out.xml")));
        assert_eq!(report(&specs[..1]), (PytestReport::Off, ws.join("money")));
        // a trailing flag with no value reads nothing; an ini file's --rootdir doesn't set the rootdir
        std::fs::write(ws.join("other/tox.ini"), "[pytest]\naddopts = -q --rootdir=elsewhere --junitxml\n").unwrap();
        assert_eq!(report(&specs[1..]), (PytestReport::Ours(ours.clone()), ws.join("other")));
        // pytest.toml comes before pytest.ini in a directory
        std::fs::write(ws.join("money/pytest.toml"), "[pytest]\naddopts = [\"--junitxml=m.xml\"]\n").unwrap();
        assert_eq!(report(&specs[..1]), (PytestReport::Theirs(ws.join("m.xml")), ws.join("money")));
        // PYTEST_ADDOPTS: its -c names the configuration, its --rootdir the rootdir
        std::fs::write(ws.join("ci.ini"), "[pytest]\naddopts = --junitxml=ci.xml\n").unwrap();
        let c = pytest_config_with(&ws, &specs, Some("-c ci.ini"));
        assert_eq!((pytest_report(&c, &ws, ours.clone()), c.rootdir), (PytestReport::Theirs(ws.join("ci.xml")), ws.clone()));
        assert_eq!(pytest_config_with(&ws, &specs, Some("--rootdir=money")).rootdir, ws.join("money"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pytest_toml_files_are_pytests_configuration() {
        let dir = std::env::temp_dir().join(format!("bitx-pytest-toml-{}", uuid::Uuid::new_v4().simple()));
        let ws = dir.join("ws");
        std::fs::create_dir_all(ws.join("money/tests")).unwrap();
        let specs = vec!["money/tests/test_a.py".to_string()];
        let ours = ws.join("ours.xml");
        // pytest 9's own files: always the configuration, even with no [pytest] table
        std::fs::write(ws.join("pytest.toml"), "# nothing yet\n").unwrap();
        let c = pytest_config_with(&ws, &specs, None);
        assert_eq!((c.rootdir.clone(), pytest_report(&c, &ws, ours.clone())), (ws.clone(), PytestReport::Ours(ours.clone())));
        std::fs::write(ws.join("pytest.toml"), "[pytest]\naddopts = [\"-ra\", \"--junitxml=r.xml\"]\n").unwrap();
        let c = pytest_config_with(&ws, &specs, None);
        assert_eq!((c.rootdir.clone(), pytest_report(&c, &ws, ours.clone())), (ws.clone(), PytestReport::Theirs(ws.join("r.xml"))));
        std::fs::write(ws.join("money/.pytest.toml"), "[pytest]\naddopts = \"-p no:junitxml\"\n").unwrap();
        let c = pytest_config_with(&ws, &specs, None);
        assert_eq!((c.rootdir.clone(), pytest_report(&c, &ws, ours.clone())), (ws.join("money"), PytestReport::Off));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_python_projects_tests_are_what_its_own_pytest_runs() {
        // (a web framework's layout: the root project's tests under its testpaths; example apps, each its own project
        // with a conftest importing its own package, under it; a docs folder with a test-named file)
        let dir = std::env::temp_dir().join(format!("bitx-pytest-collects-{}", uuid::Uuid::new_v4().simple()));
        for f in ["tests/test_app.py", "tests/conftest.py", "examples/js/tests/test_js.py", "examples/js/tests/conftest.py", "examples/tutorial/tests/test_t.py", "docs/test_doc.py", "tests/sub/test_deep.py"] {
            std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            std::fs::write(dir.join(f), "").unwrap();
        }
        std::fs::write(dir.join("examples/js/pyproject.toml"), "[project]\nname = \"js\"\n").unwrap();
        std::fs::write(dir.join("examples/tutorial/setup.py"), "").unwrap();
        // (a docs folder with a pyproject.toml of tool settings only, and a setup.cfg of tool settings: not projects)
        std::fs::write(dir.join("docs/pyproject.toml"), "[tool.ruff]\nline-length = 100\n").unwrap();
        std::fs::write(dir.join("docs/setup.cfg"), "[flake8]\nmax-line-length = 100\n").unwrap();
        let files = || ["docs/test_doc.py", "examples/js/tests/test_js.py", "examples/tutorial/tests/test_t.py", "tests/sub/test_deep.py", "tests/test_app.py"].map(String::from).to_vec();
        let collects = |d: &Path| pytest_collects(d, files()).0;
        // no testpaths: all but the nested projects' (named, for a note)
        std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"web\"\n").unwrap();
        assert_eq!(pytest_collects(&dir, files()), (vec!["docs/test_doc.py".to_string(), "tests/sub/test_deep.py".into(), "tests/test_app.py".into()], vec!["examples/js".to_string(), "examples/tutorial".into()]));
        // its testpaths
        std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"web\"\n\n[tool.pytest.ini_options]\ntestpaths = [\"tests\"]\n").unwrap();
        assert_eq!(collects(&dir), vec!["tests/sub/test_deep.py", "tests/test_app.py"]);
        // pytest.ini's over pyproject.toml's: a glob, docs left out
        std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"web\"\n").unwrap();
        std::fs::write(dir.join("pytest.ini"), "[pytest]\ntestpaths = te*\n").unwrap();
        assert_eq!(collects(&dir), vec!["tests/sub/test_deep.py", "tests/test_app.py"]);
        // a `*` doesn't cross a `/` (Python's glob)
        std::fs::write(dir.join("pytest.ini"), "[pytest]\ntestpaths = tests/*.py\n").unwrap();
        assert_eq!(collects(&dir), vec!["tests/test_app.py"]);
        // testpaths naming nothing there: pytest collects from the rootdir
        std::fs::write(dir.join("pytest.ini"), "[pytest]\ntestpaths = nope\n").unwrap();
        assert_eq!(collects(&dir), vec!["docs/test_doc.py", "tests/sub/test_deep.py", "tests/test_app.py"]);
        std::fs::write(dir.join("pytest.ini"), "[pytest]\ntestpaths = tests\n").unwrap();
        // a configuration above the project (its rootdir not the project's folder): its testpaths don't apply here
        let sub = dir.join("docs");
        assert_eq!(pytest_collects(&sub, vec!["test_doc.py".to_string()]).0, vec!["test_doc.py"]);
        assert_eq!(nested_tests_note("web", &["examples/js".to_string()]).unwrap(), "web: the tests in examples/js aren't run with it: it's a Python project of its own (run them there)");
        assert!(nested_tests_note("web", &[]).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn environment_variables_in_rootdir_expand_as_pythons_expandvars() {
        let var = |k: &str| (k == "HOME_DIR").then(|| "/h".to_string());
        assert_eq!(expand_vars("$HOME_DIR/x", &var), "/h/x");
        assert_eq!(expand_vars("${HOME_DIR}x/$NOPE/${NOPE}/$", &var), "/hx/$NOPE/${NOPE}/$");
    }

    #[test]
    fn pytest_rootdir_without_configuration_above_the_specs() {
        let dir = std::env::temp_dir().join(format!("bitx-pytest-root-{}", uuid::Uuid::new_v4().simple()));
        let ws = dir.join("ws");
        std::fs::create_dir_all(ws.join("money/tests")).unwrap();
        std::fs::create_dir_all(ws.join("other/tests")).unwrap();
        let specs = vec!["money/tests/test_a.py".to_string(), "other/tests/test_b.py".to_string()];
        // nothing from the common ancestor up, no setup.py: each spec's directory up (money's pytest.ini)
        std::fs::write(ws.join("money/pytest.ini"), "[pytest]\n").unwrap();
        assert_eq!(pytest_config_with(&ws, &specs, None).rootdir, ws.join("money"));
        // a setup.py above comes first
        std::fs::write(dir.join("setup.py"), "").unwrap();
        assert_eq!(pytest_config_with(&ws, &specs, None).rootdir, dir);
        // and a pyproject.toml without pytest's table before that (pytest 8.1+)
        std::fs::write(ws.join("pyproject.toml"), "[project]\nname = \"x\"\n").unwrap();
        assert_eq!(pytest_config_with(&ws, &specs, None).rootdir, ws);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_characters_in_a_report_dont_drop_it() {
        let cases = parse_junit(SUREFIRE_ANSI).unwrap();
        assert_eq!(cases.len(), 2);
        let e = cases[1].message.as_deref().unwrap();
        assert!(e.starts_with("org.opentest4j.AssertionFailedError: expected red"), "{e:?}");
        assert!(!e.contains('\u{1b}') && !e.contains("[31m"), "{e:?}");
    }

    #[test]
    fn surefire_cases_map_to_their_source_files_nested_classes_as_ancestors() {
        let files = jvm_files(parse_junit(SUREFIRE_NESTED).unwrap(), |p| (p == "com/acme/CalcTest").then(|| "src/test/java/com/acme/CalcTest.java".to_string()));
        assert_eq!(files.len(), 1);
        let f = &files[0];
        assert_eq!(f.file, "src/test/java/com/acme/CalcTest.java");
        assert_eq!((f.pass, f.failed, f.pending), (2, 1, 1));
        let t: Vec<(&[String], &str, &str)> = f.tests.iter().map(|t| (t.ancestor.as_slice(), t.name.as_str(), t.status.as_str())).collect();
        assert_eq!(t, vec![(&[][..], "adds", "passed"), (&[][..], "fails", "failed"), (&[][..], "skipped", "skipped"), (&["Inner".to_string()][..], "nestedOk", "passed")]);
        let e = f.tests[1].error.as_deref().unwrap();
        assert!(e.starts_with("org.opentest4j.AssertionFailedError: math ==> expected: <3> but was: <2>"), "{e}");
        assert_eq!(f.tests[0].duration, Some(15.0));
    }

    #[test]
    fn gradle_reports_read_alike_method_parens_dropped() {
        let mut cases = parse_junit(GRADLE).unwrap();
        cases.extend(parse_junit(GRADLE_NESTED).unwrap());
        let files = jvm_files(cases, |_| None);
        assert_eq!(files.len(), 1);
        let f = &files[0];
        assert_eq!(f.file, "com/acme/CalcTest");
        let t: Vec<(&[String], &str, &str)> = f.tests.iter().map(|t| (t.ancestor.as_slice(), t.name.as_str(), t.status.as_str())).collect();
        assert_eq!(t, vec![(&[][..], "adds", "passed"), (&[][..], "fails", "failed"), (&[][..], "skipped", "skipped"), (&["Inner".to_string()][..], "nestedOk", "passed")]);
    }

    #[test]
    fn jvm_results_find_the_kotlin_or_java_source_in_the_module() {
        let dir = std::env::temp_dir().join(format!("bitx-jvm-results-{}", uuid::Uuid::new_v4().simple()));
        let reports = dir.join("build/test-results/test");
        std::fs::create_dir_all(&reports).unwrap();
        std::fs::create_dir_all(dir.join("src/test/kotlin/com/acme")).unwrap();
        std::fs::create_dir_all(dir.join("src/main/kotlin/com/acme")).unwrap();
        std::fs::write(dir.join("src/test/kotlin/com/acme/CalcTest.kt"), "").unwrap();
        std::fs::write(dir.join("src/main/kotlin/com/acme/CalcTest.kt"), "").unwrap();
        std::fs::write(reports.join("TEST-com.acme.CalcTest.xml"), GRADLE).unwrap();
        let start = std::time::SystemTime::now();
        let report = reports.join("TEST-com.acme.CalcTest.xml");
        let backdate = |p: &Path| {
            let f = std::fs::File::options().write(true).open(p).unwrap();
            f.set_modified(start - std::time::Duration::from_secs(3600)).unwrap();
        };
        let files = jvm_results(&dir, true, start, false);
        assert_eq!(files[0].file, "src/test/kotlin/com/acme/CalcTest.kt");
        // (Gradle's reports kept: its test task stays up to date)
        clear_surefire_reports(&dir);
        assert_eq!(jvm_results(&dir, true, start, false).len(), 1);
        // an earlier run's reports: its build root's run passed - its test task up to date - they're its results
        backdate(&report);
        assert_eq!(jvm_results(&dir, true, start, true).len(), 1);
        // its run failed (another module's tests, in the same build): with a failure, they're no up-to-date task's
        assert!(jvm_results(&dir, true, start, false).is_empty());
        // passing ones are, while nothing it compiles is newer (its test task up to date, another module failing)
        std::fs::write(&report, GRADLE_NESTED).unwrap();
        backdate(&report);
        assert_eq!(jvm_results(&dir, true, start, false)[0].tests[0].name, "nestedOk");
        // its tests compiled again after them: its test task didn't run (the build stopped before it)
        std::fs::create_dir_all(dir.join("build/classes/java/test")).unwrap();
        std::fs::write(dir.join("build/classes/java/test/CalcTest.class"), "").unwrap();
        assert!(jvm_results(&dir, true, start, false).is_empty());
        // Maven's: read from Surefire's dir, cleared before a run; one it can't read is its class's file's error
        let surefire = dir.join("target/surefire-reports");
        std::fs::create_dir_all(&surefire).unwrap();
        std::fs::write(surefire.join("TEST-com.acme.CalcTest.xml"), "<testsuite><testcase").unwrap();
        let files = jvm_results(&dir, false, start, false);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file, "src/test/kotlin/com/acme/CalcTest.kt");
        assert!(files[0].error_str.as_deref().unwrap().contains("TEST-com.acme.CalcTest.xml couldn't be read"), "{files:?}");
        clear_surefire_reports(&dir);
        assert!(jvm_results(&dir, false, start, false).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn libtest_output_per_target_file() {
        let files = libtest_results(LIBTEST);
        let got: Vec<(&str, usize, usize, usize)> = files.iter().map(|f| (f.file.as_str(), f.pass, f.failed, f.pending)).collect();
        assert_eq!(got, vec![("src/lib.rs", 3, 1, 1), ("tests/api.rs", 2, 1, 0)]);
        let lib = &files[0];
        let nested = lib.tests.iter().find(|t| t.name == "nested").unwrap();
        assert_eq!(nested.ancestor, vec!["tests", "deep"]);
        assert_eq!(nested.duration, None);
        let fails = lib.tests.iter().find(|t| t.name == "fails").unwrap();
        let e = fails.error.as_deref().unwrap();
        assert!(e.starts_with("some output") && e.contains("assertion `left == right` failed: math"), "{e}");
        assert!(!e.contains("failures:"), "{e}");
        // the doc test: in the file it documents
        assert!(lib.tests.iter().any(|t| t.name == "add (line 1)" && t.status == "passed" && t.ancestor.is_empty()));
        let api = &files[1];
        assert!(api.tests.iter().any(|t| t.name == "panics" && t.status == "passed"));
        assert!(api.tests.iter().find(|t| t.name == "integ_fail").unwrap().error.as_deref().unwrap().contains("boom"));
        assert_eq!(lib.tests.iter().find(|t| t.name == "later").unwrap().status, "skipped");
    }

    #[test]
    fn a_target_without_a_libtest_run_shifts_nothing() {
        // (a `harness = false` target prints what it likes - no `running N tests` - and a failing test's output may
        // look like libtest's own lines: neither moves the next target's tests to another file)
        let out = "     Running unittests src/lib.rs (target/debug/deps/x-1)\n\nrunning 1 test\ntest a ... FAILED\n\nfailures:\n\n---- a stdout ----\nrunning 3 tests\ntest fake ... ok\n     Running not/a/target.rs (x)\n\nfailures:\n    a\n\ntest result: FAILED. 0 passed; 1 failed\n\n     Running tests/custom.rs (target/debug/deps/custom-2)\ncustom harness says hi\n     Running tests/api.rs (target/debug/deps/api-3)\n\nrunning 1 test\ntest b ... ok\n\ntest result: ok. 1 passed\n";
        let files = libtest_results(out);
        let got: Vec<(&str, Vec<&str>)> = files.iter().map(|f| (f.file.as_str(), f.tests.iter().map(|t| t.name.as_str()).collect())).collect();
        assert_eq!(got, vec![("src/lib.rs", vec!["a"]), ("tests/api.rs", vec!["b"])]);
        assert!(files[0].tests[0].error.as_deref().unwrap().contains("test fake ... ok"));
    }

    #[test]
    fn a_failing_tests_output_cant_end_its_block_nor_move_the_next_run() {
        // (a test printing `failures:` and `test result:`; the next target announced before this run's last lines, as
        // a slow reader of stdout may see it)
        let out = "     Running unittests src/lib.rs (target/debug/deps/x-1)\n\nrunning 2 tests\ntest a ... FAILED\ntest b ... FAILED\n\nfailures:\n\n---- a stdout ----\nfailures:\ntest result: ok. made up\nreal panic of a\n\n---- b stdout ----\npanic of b\n\n     Running tests/api.rs (target/debug/deps/api-3)\n\nfailures:\n    a\n    b\n\ntest result: FAILED. 0 passed; 2 failed\n\n\nrunning 1 test\ntest c ... ok\n\ntest result: ok. 1 passed\n";
        let files = libtest_results(out);
        let got: Vec<(&str, Vec<&str>)> = files.iter().map(|f| (f.file.as_str(), f.tests.iter().map(|t| t.name.as_str()).collect())).collect();
        assert_eq!(got, vec![("src/lib.rs", vec!["a", "b"]), ("tests/api.rs", vec!["c"])]);
        let a = files[0].tests[0].error.as_deref().unwrap();
        assert!(a.starts_with("failures:\ntest result: ok. made up\nreal panic of a"), "{a}");
        assert!(files[0].tests[1].error.as_deref().unwrap().starts_with("panic of b"));
    }

    #[test]
    fn libtests_first_lines_before_cargos_announcement_of_its_binary_are_that_binarys() {
        // (cargo's stderr and libtest's stdout read apart: a run's first lines can come before its announcement - a
        // doc-test run's too)
        use Stream::{Stderr as E, Stdout as O};
        let tagged: Vec<(Stream, String)> = [
            (O, ""),
            (O, "running 1 test"),
            (E, "     Running unittests src/lib.rs (target/debug/deps/x-1)"),
            (O, "test tests::adds ... ok"),
            (O, ""),
            (O, "test result: ok. 1 passed"),
            (O, "running 2 tests"),
            (O, "test a ... FAILED"),
            (E, "     Running tests/api.rs (target/debug/deps/api-3)"),
            (O, "test b ... ok"),
            (O, "failures:"),
            (O, ""),
            (O, "---- a stdout ----"),
            (O, "panic of a"),
            (O, ""),
            (O, "failures:"),
            (O, "    a"),
            (O, ""),
            (O, "test result: FAILED. 1 passed; 1 failed"),
            (O, "running 1 test"),
            (O, "test src/lib.rs - add (line 1) ... ok"),
            (E, "   Doc-tests x"),
            (O, "test result: ok. 1 passed"),
        ]
        .into_iter()
        .map(|(s, l)| (s, l.to_string()))
        .collect();
        let files = libtest_lines(&tagged);
        let got: Vec<(&str, Vec<&str>)> = files.iter().map(|f| (f.file.as_str(), f.tests.iter().map(|t| t.name.as_str()).collect())).collect();
        assert_eq!(got, vec![("src/lib.rs", vec!["adds", "add (line 1)"]), ("tests/api.rs", vec!["a", "b"])]);
        let a = files[1].tests.iter().find(|t| t.name == "a").unwrap();
        assert_eq!(a.error.as_deref(), Some("panic of a"));
    }

    #[test]
    fn a_line_like_cargos_a_test_printed_is_the_tests_with_the_streams_known() {
        // (on stdout, a test's failure output with a line exactly like cargo's announcement; cargo's real one on
        // stderr, early)
        use Stream::{Stderr as E, Stdout as O};
        let tagged: Vec<(Stream, String)> = [
            (E, "     Running unittests src/lib.rs (target/debug/deps/x-1)"),
            (O, ""),
            (O, "running 2 tests"),
            (O, "test a ... FAILED"),
            (O, "test b ... ok"),
            (O, ""),
            (O, "failures:"),
            (O, ""),
            (O, "---- a stdout ----"),
            (O, "     Running tests/fake.rs (target/debug/deps/fake-9)"),
            (E, "     Running tests/api.rs (target/debug/deps/api-3)"),
            (O, "the real panic"),
            (O, ""),
            (O, "failures:"),
            (O, "    a"),
            (O, ""),
            (O, "test result: FAILED. 1 passed; 1 failed"),
            (O, ""),
            (O, "running 1 test"),
            (O, "test c ... ok"),
            (O, ""),
            (O, "test result: ok. 1 passed"),
        ]
        .into_iter()
        .map(|(s, l)| (s, l.to_string()))
        .collect();
        let files = libtest_lines(&tagged);
        let got: Vec<(&str, Vec<&str>)> = files.iter().map(|f| (f.file.as_str(), f.tests.iter().map(|t| t.name.as_str()).collect())).collect();
        assert_eq!(got, vec![("src/lib.rs", vec!["a", "b"]), ("tests/api.rs", vec!["c"])]);
        assert_eq!(files[0].tests[0].error.as_deref(), Some("Running tests/fake.rs (target/debug/deps/fake-9)\nthe real panic"));
        // the same lines as one stream: told apart by their text (the fake line then taken for cargo's)
        let merged: String = tagged.iter().map(|(_, l)| format!("{l}\n")).collect();
        assert_eq!(libtest_results(&merged).iter().map(|f| f.tests.len()).sum::<usize>(), 3);
    }

    #[test]
    fn libtest_output_of_a_build_that_failed_has_no_files() {
        assert!(libtest_results("   Compiling x v0.1.0\nerror[E0425]: cannot find value `y`\n").is_empty());
    }

    #[test]
    fn serialized_as_bit_records_it() {
        let f = TestsFile::new("tests/test_fmt.py", vec![TestCase::new(vec!["TestGroup".into()], "test_a", "passed", Some(1.5), None), TestCase::new(vec![], "test_b", "failed", None, Some("boom".into()))]);
        let r = TestsResult::new(vec![f], false, Some(1_766_574_505_571));
        let v = r.aspect_data();
        assert_eq!(v["aspectId"], "teambit.defender/tester");
        let tests = &v["data"]["tests"];
        assert_eq!(tests["success"], false);
        assert_eq!(tests["start"], 1_766_574_505_571u64);
        let file = &tests["testFiles"][0];
        assert_eq!(file["file"], "tests/test_fmt.py");
        assert_eq!((file["pass"].as_u64(), file["failed"].as_u64(), file["pending"].as_u64()), (Some(1), Some(1), Some(0)));
        assert_eq!(file["duration"], 1.5);
        assert!(file.get("errorStr").is_none());
        assert_eq!(file["tests"][0], serde_json::json!({ "ancestor": ["TestGroup"], "name": "test_a", "status": "passed", "duration": 1.5 }));
        assert_eq!(file["tests"][1], serde_json::json!({ "ancestor": [], "name": "test_b", "status": "failed", "error": "boom", "failureErrOrStr": "boom" }));
        assert_eq!(serde_json::from_value::<TestsResult>(tests.clone()).unwrap(), r);
    }

    #[test]
    fn junit_artifact_as_legacy_writes_it() {
        let f = TestsFile::new("tests/api.rs", vec![TestCase::new(vec![], "a", "passed", Some(1500.0), None), TestCase::new(vec![], "b", "failed", None, Some("x < y".into())), TestCase::new(vec![], "c", "skipped", None, None)]);
        let xml = TestsResult::new(vec![f, TestsFile::errored("tests/bad.rs", "no".into())], false, Some(1_766_574_505_571)).junit_xml("acme.money/cli@1.0.0");
        assert!(xml.contains("<testsuite name=\"acme.money/cli@1.0.0\" timestamp=\"2025-12-24T11:08:25.571Z\" tests=\"4\" failures=\"1\" errors=\"1\" skipped=\"1\">"), "{xml}");
        assert!(xml.contains("<testcase classname=\"tests/api.rs\" name=\"a\" time=\"1.5\"/>"), "{xml}");
        assert!(xml.contains("<failure message=\"x &lt; y\"/>"), "{xml}");
        assert!(xml.contains("<testcase classname=\"tests/bad.rs\" name=\"tests/bad.rs\">"), "{xml}");
        // and it reads back
        assert_eq!(parse_junit(&xml).unwrap().len(), 4);
    }
}
