//! Test results as Bit records them (`@teambit/tests-results`: TestsResult → TestsFiles → TestResult): what a build
//! writes to its builder data (`aspectsData` entry `teambit.defender/tester`, `data.tests`), which Bit Cloud's Tests
//! tab and the workspace UI read - plus the readers of the language tools' own reports (pytest's and Surefire's /
//! Gradle's JUnit XML, libtest's console output) and the JUnit XML legacy's TesterTask writes as an artifact.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// The tester's aspect id: the `aspectsData` entry Bit's TesterMain.getTestsResults reads.
pub const TESTER: &str = "teambit.defender/tester";
/// Legacy's JUnit artifact path in a component (`__bit_artifacts/__bit_junit.xml`, tester.task.ts).
pub const JUNIT_ARTIFACT: &str = "__bit_artifacts/__bit_junit.xml";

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
    /// pytest's `file` attribute (xunit1), relative to its rootdir
    pub file: Option<String>,
    /// milliseconds
    pub duration: Option<f64>,
    /// passed | failed | skipped
    pub status: &'static str,
    /// a failure's or error's message and details
    pub message: Option<String>,
    /// an `<error>` rather than a `<failure>` (pytest: a collection error, with an empty classname)
    pub error: bool,
}

/// The test cases of a JUnit XML report (`<testsuites>` or a `<testsuite>`, suites nested or not); none for XML that
/// doesn't parse.
pub fn parse_junit(xml: &str) -> Vec<JunitCase> {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return Vec::new() };
    doc.descendants()
        .filter(|n| n.has_tag_name("testcase"))
        .map(|n| {
            let child = |tag: &str| n.children().find(|c| c.has_tag_name(tag));
            let failure = child("failure").or_else(|| child("error"));
            let skipped = child("skipped");
            let message = failure.map(|f| {
                let msg = f.attribute("message").unwrap_or_default().trim();
                let text = f.text().unwrap_or_default().trim();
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
                classname: n.attribute("classname").unwrap_or_default().to_string(),
                name: n.attribute("name").unwrap_or_default().to_string(),
                file: n.attribute("file").map(String::from),
                duration: n.attribute("time").and_then(|t| t.replace(',', "").parse::<f64>().ok()).map(|s| (s * 1000.0 * 1000.0).round() / 1000.0),
                status: if failure.is_some() { "failed" } else if skipped.is_some() { "skipped" } else { "passed" },
                error: failure.is_some_and(|f| f.has_tag_name("error")),
                message,
            }
        })
        .collect()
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

/// pytest's JUnit XML (xunit1: each case's `file`, relative to pytest's rootdir) split per component: `components`
/// are each component's directory and its test files, relative to the workspace. A case belongs to the test file its
/// `file` ends with (whatever pytest's rootdir was); its file is then relative to the component's directory, its
/// ancestors the classes its `classname` names after the module.
pub fn pytest_results(xml: &str, components: &[(String, Vec<String>)]) -> Vec<(String, Vec<TestsFile>)> {
    let cases = parse_junit(xml);
    let norm = |p: &str| p.replace('\\', "/").trim_start_matches("./").to_string();
    let owner = |file: &str| -> Option<(String, String)> {
        let file = norm(file);
        let mut best: Option<(usize, String, String)> = None;
        for (dir, specs) in components {
            for spec in specs {
                let spec = norm(spec);
                let matches = spec == file || spec.ends_with(&format!("/{file}")) || file.ends_with(&format!("/{spec}"));
                if matches && best.as_ref().is_none_or(|(len, _, _)| spec.len() > *len) {
                    let d = norm(dir);
                    let rel = if d.is_empty() || d == "." { spec.clone() } else { spec.strip_prefix(&format!("{d}/")).unwrap_or(&spec).to_string() };
                    best = Some((spec.len(), dir.clone(), rel));
                }
            }
        }
        best.map(|(_, d, r)| (d, r))
    };
    let mut per: Vec<(String, Vec<(String, JunitCase)>)> = components.iter().map(|(d, _)| (d.clone(), Vec::new())).collect();
    for c in cases {
        let Some(file) = c.file.clone() else { continue };
        let Some((dir, rel)) = owner(&file) else { continue };
        // (the module, as pytest names it in the classname: the file's path relative to its rootdir, dotted)
        let module = norm(&file).trim_end_matches(".py").replace('/', ".");
        let mut c = c;
        c.classname = c.classname.strip_prefix(&module).map(|r| r.trim_start_matches('.').to_string()).unwrap_or_default();
        if let Some((_, list)) = per.iter_mut().find(|(d, _)| *d == dir) {
            list.push((rel, c));
        }
    }
    per.into_iter()
        .map(|(dir, cases)| {
            let files = by_file(cases)
                .into_iter()
                .map(|(file, cases)| {
                    // (a collection error: a case with no class, named after the module - the file couldn't run)
                    if let Some(e) = cases.iter().find(|c| c.error && c.classname.is_empty() && c.name.contains('.')) {
                        return TestsFile::errored(file, e.message.clone().unwrap_or_else(|| "collection failure".into()));
                    }
                    let tests = cases.into_iter().map(|c| TestCase::new(split_nonempty(&c.classname, '.'), c.name, c.status, c.duration, c.message)).collect();
                    TestsFile::new(file, tests)
                })
                .collect();
            (dir, files)
        })
        .collect()
}

fn split_nonempty(s: &str, sep: char) -> Vec<String> {
    s.split(sep).filter(|p| !p.is_empty()).map(String::from).collect()
}

// ---- JUnit (Surefire, Gradle) ----------------------------------------------------------------------------------

/// The JUnit XML reports a module's last test run wrote: Surefire's (`target/surefire-reports`) and Gradle's
/// (`build/test-results/test`).
pub fn jvm_report_dirs(module: &Path) -> [std::path::PathBuf; 2] {
    [module.join("target").join("surefire-reports"), module.join("build").join("test-results").join("test")]
}

/// Removes a module's earlier JUnit reports, so what's read after a run is that run's (Gradle reruns a test task
/// whose reports are gone).
pub fn clear_jvm_reports(module: &Path) {
    for dir in jvm_report_dirs(module) {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with("TEST-") && n.ends_with(".xml") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// A module's results from the JUnit reports its run wrote: each class's tests in its source file (under the module's
/// `src`, a test source root first; the class's path when there's none), nested classes as ancestors.
pub fn jvm_results(module: &Path) -> Vec<TestsFile> {
    let mut cases: Vec<JunitCase> = Vec::new();
    for dir in jvm_report_dirs(module) {
        let mut files: Vec<_> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("TEST-")) && p.extension().is_some_and(|x| x == "xml")).collect();
        files.sort();
        for f in files {
            cases.extend(parse_junit(&std::fs::read_to_string(&f).unwrap_or_default()));
        }
    }
    let sources = source_files(&module.join("src"));
    jvm_files(cases, |class_path| {
        let found: Vec<&String> = sources.iter().filter(|s| [".java", ".kt"].iter().any(|x| *s == &format!("{class_path}{x}") || s.ends_with(&format!("/{class_path}{x}")))).collect();
        found.iter().find(|s| s.starts_with("test/")).or(found.first()).map(|s| format!("src/{s}"))
    })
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

/// A crate's results from `cargo test`'s output (cargo's and libtest's, in one stream): each test binary's file from
/// cargo's `Running <file> (…)` line (doc tests from their own `<file> - <item> (line n)` names), each test from
/// libtest's `test <name> ... ok|FAILED|ignored`, a failure's text from its `---- <name> stdout ----` block. No
/// durations (libtest reports none).
pub fn libtest_results(output: &str) -> Vec<TestsFile> {
    let output = crate::test_runner::strip_ansi(output);
    let mut items: Vec<(String, (String, Vec<String>, String, &'static str))> = Vec::new();
    let mut failures: Vec<(String, String, String)> = Vec::new();
    let mut file = String::new();
    let mut doc = false;
    let mut block: Option<(String, Vec<String>)> = None;
    let flush = |block: &mut Option<(String, Vec<String>)>, failures: &mut Vec<(String, String, String)>, file: &str| {
        if let Some((name, lines)) = block.take() {
            failures.push((file.to_string(), name, lines.join("\n").trim().to_string()));
        }
    };
    for line in output.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("Running ").filter(|_| line.starts_with(' ')) {
            flush(&mut block, &mut failures, &file);
            let rest = rest.strip_prefix("unittests ").unwrap_or(rest);
            file = rest.rsplit_once(" (").map(|(f, _)| f).unwrap_or(rest).trim().replace('\\', "/");
            doc = false;
            continue;
        }
        if t.starts_with("Doc-tests ") && line.starts_with(' ') {
            flush(&mut block, &mut failures, &file);
            doc = true;
            continue;
        }
        if let Some(name) = line.strip_prefix("---- ").and_then(|l| l.strip_suffix(" stdout ----").or_else(|| l.strip_suffix(" stderr ----"))) {
            flush(&mut block, &mut failures, &file);
            block = Some((name.to_string(), Vec::new()));
            continue;
        }
        if block.is_some() {
            if line == "failures:" || line.starts_with("test result: ") {
                flush(&mut block, &mut failures, &file);
            } else if let Some((_, lines)) = block.as_mut() {
                lines.push(line.to_string());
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
        let (test_file, full) = if doc {
            // `src/lib.rs - add (line 1)`
            match name.split_once(" - ") {
                Some((f, item)) => (f.trim().replace('\\', "/"), item.trim().to_string()),
                None => (file.clone(), name.to_string()),
            }
        } else {
            (file.clone(), name.strip_suffix(" - should panic").unwrap_or(name).to_string())
        };
        let (ancestor, short) = if doc {
            (Vec::new(), full.clone())
        } else {
            let mut parts: Vec<String> = full.split("::").map(String::from).collect();
            let short = parts.pop().unwrap_or_default();
            (parts, short)
        };
        items.push((test_file, (name.to_string(), ancestor, short, status)));
    }
    flush(&mut block, &mut failures, &file);
    let mut files: Vec<TestsFile> = Vec::new();
    for (f, cases) in by_file(items) {
        let tests = cases
            .into_iter()
            .map(|(raw, ancestor, short, status)| {
                let failure = (status == "failed").then(|| failures.iter().find(|(ff, n, _)| *n == raw && (*ff == f || ff.is_empty() || f.is_empty())).or_else(|| failures.iter().find(|(_, n, _)| *n == raw)).map(|(_, _, text)| text.clone())).flatten();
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

    #[test]
    fn pytest_cases_split_per_component_dir() {
        let comps = vec![("money".to_string(), vec!["money/tests/test_fmt.py".to_string()]), ("other".to_string(), vec!["other/tests/test_bad.py".to_string()])];
        let r = pytest_results(PYTEST, &comps);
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
    fn pytest_files_relative_to_another_rootdir_still_match() {
        // (a component with its own pytest.ini: pytest's rootdir is the component, its paths relative to it)
        let xml = r#"<testsuites><testsuite><testcase classname="tests.test_fmt" name="test_ok" file="tests/test_fmt.py" line="1" time="0.5"/></testsuite></testsuites>"#;
        let r = pytest_results(xml, &[("libs/money".to_string(), vec!["libs/money/tests/test_fmt.py".to_string()])]);
        assert_eq!(r[0].1[0].file, "tests/test_fmt.py");
        assert_eq!(r[0].1[0].tests[0].ancestor, Vec::<String>::new());
        assert_eq!(r[0].1[0].tests[0].duration, Some(500.0));
    }

    #[test]
    fn a_pytest_collection_error_is_the_files_error() {
        let xml = r#"<testsuites><testsuite><testcase classname="" name="other.tests.test_bad" file="other/tests/test_bad.py" time="0.000"><error message="collection failure">ImportError while importing test module
E   ModuleNotFoundError: No module named 'nonexistent_module'</error></testcase></testsuite></testsuites>"#;
        let r = pytest_results(xml, &[("other".to_string(), vec!["other/tests/test_bad.py".to_string()])]);
        let f = &r[0].1[0];
        assert!(f.error_str.as_deref().unwrap().contains("ModuleNotFoundError"), "{f:?}");
        assert!(f.tests.is_empty());
        assert_eq!(TestsResult::new(r[0].1.clone(), false, None).success, Some(false));
    }

    #[test]
    fn surefire_cases_map_to_their_source_files_nested_classes_as_ancestors() {
        let files = jvm_files(parse_junit(SUREFIRE_NESTED), |p| (p == "com/acme/CalcTest").then(|| "src/test/java/com/acme/CalcTest.java".to_string()));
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
        let mut cases = parse_junit(GRADLE);
        cases.extend(parse_junit(GRADLE_NESTED));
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
        let files = jvm_results(&dir);
        assert_eq!(files[0].file, "src/test/kotlin/com/acme/CalcTest.kt");
        clear_jvm_reports(&dir);
        assert!(jvm_results(&dir).is_empty());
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
        assert_eq!(parse_junit(&xml).len(), 4);
    }
}
