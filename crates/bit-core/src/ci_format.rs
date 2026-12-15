//! How bitx's output reads in CI, one module for every command that runs there (build, the ci commands, install,
//! export, lint, test, check-types): the CI provider is detected from its environment variables and each one's
//! native features are used - collapsible groups, annotations on the source lines, a job summary, secret masking -
//! with a clean provider-neutral form for the others and for redirected output.
//!
//! | provider | groups | annotations | summary |
//! |---|---|---|---|
//! | GitHub Actions (`GITHUB_ACTIONS`) | `::group::` | `::error file=…` (10 per type shown) | `$GITHUB_STEP_SUMMARY` |
//! | GitLab CI (`GITLAB_CI`) | `section_start` / `section_end` | Code Quality report (`gl-code-quality-report.json`) | - |
//! | Azure Pipelines (`TF_BUILD`) | `##[group]` | `##vso[task.logissue …]` | `##vso[task.uploadsummary]` |
//! | TeamCity (`TEAMCITY_VERSION`) | `##teamcity[blockOpened …]` | `##teamcity[message …]`, `buildProblem` | - |
//! | Buildkite (`BUILDKITE`) | `--- ` headers | plain lines | `buildkite-agent annotate` |
//! | Bitbucket, CircleCI, Jenkins, `BITX_CI_FORMAT=plain` | `==> ` headers with timings | plain lines | - |
//! | any other `CI`, redirected output | `==> ` headers with timings | - (the command's own report) | - |
//!
//! Plain lines are `path:line:col: error CODE: message`, the form CI log parsers and problem matchers read. Every
//! path is workspace-relative (a capsule's path is mapped back to its component's directory; a path that can't be
//! is left out), nothing is timestamped (the CI adds its own) and the process's exit code is the command's.
//! `BITX_CI_FORMAT=github|gitlab|azure|teamcity|buildkite|plain` forces a format.
//!
//! Tests' structured channel on GitLab, Jenkins and CircleCI is JUnit: `bitx test --junit <file>` (the build's
//! tester task doesn't write one). Bitbucket gets no report file: its Code Insights take reports through its API only.

use crate::platform::Canonical;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The CI service bitx runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    GitHub,
    GitLab,
    Azure,
    TeamCity,
    Buildkite,
    Bitbucket,
    CircleCi,
    Jenkins,
    /// another CI (`CI` set), or output redirected to a file or a pipe
    Generic,
}

/// The markers bitx writes: a provider's own, or plain text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    GitHub,
    GitLab,
    Azure,
    TeamCity,
    Buildkite,
    Plain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ci {
    pub provider: Provider,
    pub format: Format,
    /// `BITX_CI_FORMAT` chose the format
    pub forced: bool,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Provider::GitHub => "GitHub Actions",
            Provider::GitLab => "GitLab CI",
            Provider::Azure => "Azure Pipelines",
            Provider::TeamCity => "TeamCity",
            Provider::Buildkite => "Buildkite",
            Provider::Bitbucket => "Bitbucket Pipelines",
            Provider::CircleCi => "CircleCI",
            Provider::Jenkins => "Jenkins",
            Provider::Generic => "CI",
        }
    }

    fn format(self) -> Format {
        match self {
            Provider::GitHub => Format::GitHub,
            Provider::GitLab => Format::GitLab,
            Provider::Azure => Format::Azure,
            Provider::TeamCity => Format::TeamCity,
            Provider::Buildkite => Format::Buildkite,
            Provider::Bitbucket | Provider::CircleCi | Provider::Jenkins | Provider::Generic => {
                Format::Plain
            }
        }
    }
}

impl Format {
    fn parse(v: &str) -> Option<Format> {
        Some(match v.trim().to_ascii_lowercase().as_str() {
            "github" | "github-actions" => Format::GitHub,
            "gitlab" => Format::GitLab,
            "azure" | "azure-pipelines" => Format::Azure,
            "teamcity" => Format::TeamCity,
            "buildkite" => Format::Buildkite,
            "plain" | "generic" => Format::Plain,
            _ => return None,
        })
    }

    fn provider(self) -> Provider {
        match self {
            Format::GitHub => Provider::GitHub,
            Format::GitLab => Provider::GitLab,
            Format::Azure => Provider::Azure,
            Format::TeamCity => Provider::TeamCity,
            Format::Buildkite => Provider::Buildkite,
            Format::Plain => Provider::Generic,
        }
    }
}

/// The CI bitx runs in, from the environment (`var`) and whether stdout is a terminal: `BITX_CI_FORMAT` forces a
/// format; else the provider's own variable; else `CI` or redirected output is the plain format; else None - a
/// developer's terminal, bitx's compact output.
pub fn detect_from(var: impl Fn(&str) -> Option<String>, terminal: bool) -> Option<Ci> {
    let set = |k: &str| var(k).is_some_and(|v| !v.is_empty() && v != "false" && v != "0");
    let provider = if var("GITHUB_ACTIONS").as_deref() == Some("true") {
        Some(Provider::GitHub)
    } else if set("GITLAB_CI") {
        Some(Provider::GitLab)
    } else if set("TF_BUILD") {
        Some(Provider::Azure)
    } else if set("TEAMCITY_VERSION") {
        Some(Provider::TeamCity)
    } else if set("BUILDKITE") {
        Some(Provider::Buildkite)
    } else if set("BITBUCKET_BUILD_NUMBER") {
        Some(Provider::Bitbucket)
    } else if set("CIRCLECI") {
        Some(Provider::CircleCi)
    } else if set("JENKINS_URL") {
        Some(Provider::Jenkins)
    } else if set("CI") || !terminal {
        Some(Provider::Generic)
    } else {
        None
    };
    if let Some(format) = var("BITX_CI_FORMAT").as_deref().and_then(Format::parse) {
        let provider = provider
            .filter(|p| p.format() == format)
            .unwrap_or(format.provider());
        return Some(Ci {
            provider,
            format,
            forced: true,
        });
    }
    provider.map(|provider| Ci {
        provider,
        format: provider.format(),
        forced: false,
    })
}

/// The CI this process runs in (None: a developer's terminal), detected once.
pub fn ci() -> Option<Ci> {
    static CI: OnceLock<Option<Ci>> = OnceLock::new();
    *CI.get_or_init(|| {
        use std::io::IsTerminal;
        detect_from(|k| std::env::var(k).ok(), std::io::stdout().is_terminal())
    })
}

pub fn format() -> Option<Format> {
    ci().map(|c| c.format)
}

/// Whether the output is a provider's (not plain): GitHub, GitLab, Azure, TeamCity or Buildkite.
pub fn native() -> bool {
    format().is_some_and(|f| f != Format::Plain)
}

/// Whether colors are wanted where stdout isn't a terminal: `FORCE_COLOR`, or a CI whose log renders ANSI (GitHub,
/// GitLab, Azure, Buildkite). `NO_COLOR` wins.
pub fn ansi() -> bool {
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if let Ok(v) = std::env::var("FORCE_COLOR") {
        return !matches!(v.as_str(), "0" | "false");
    }
    matches!(
        format(),
        Some(Format::GitHub | Format::GitLab | Format::Azure | Format::Buildkite)
    )
}

// ------------------------------------------------------------------------------------------------------------------
// output state

/// GitHub shows 10 error and 10 warning annotations per step: more are counted and summarized instead.
const GITHUB_CAP: usize = 10;
/// what the other channels show before summarizing (a log with thousands of errors helps nobody)
const CAP: usize = 50;

struct Open {
    title: String,
    /// GitLab's section name, TeamCity's block name
    name: String,
    started: Instant,
    /// plain output closes it with its time (a phase's group, not one printed at once)
    timed: bool,
}

#[derive(Default)]
struct State {
    group: Option<Open>,
    groups: usize,
    stderr: bool,
    /// annotations shown and left out, per level (error, warning)
    shown: [usize; 2],
    hidden: [usize; 2],
    /// the located ones, for GitLab's Code Quality report
    located: Vec<Annotation>,
    seen: std::collections::HashSet<String>,
}

fn state() -> std::sync::MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// One line of CI output, on stdout (stderr after [`to_stderr`]): the markers and the lines they enclose share a
/// stream, so a CI reading stdout and stderr apart can't reorder them.
pub fn line(text: &str) {
    let to_stderr = state().stderr;
    write_line(to_stderr, text);
}

fn write_line(to_stderr: bool, text: &str) {
    if to_stderr {
        let mut e = std::io::stderr().lock();
        let _ = writeln!(e, "{text}");
    } else {
        let mut o = std::io::stdout().lock();
        let _ = writeln!(o, "{text}");
        let _ = o.flush();
    }
}

/// CI output goes to stderr from now on: stdout carries a `--json` document.
pub fn to_stderr() {
    state().stderr = true;
}

// ------------------------------------------------------------------------------------------------------------------
// groups

/// Opens a collapsible group titled `title` (a section header in plain output), closing the one open: groups don't
/// nest (GitHub's can't), each phase is one. No-op outside CI.
pub fn group(title: &str) {
    open_group(title, true);
}

/// A group printed at once (results): plain output gives it no closing line, a time would say nothing.
pub fn group_untimed(title: &str) {
    open_group(title, false);
}

fn open_group(title: &str, timed: bool) {
    let Some(f) = format() else { return };
    let mut s = state();
    close(&mut s, f);
    s.groups += 1;
    let name = format!("bitx_{}_{}", s.groups, slug(title));
    let out = match f {
        Format::GitHub => format!("::group::{}", gh_data(title)),
        Format::GitLab => format!(
            "\x1b[0Ksection_start:{}:{name}[collapsed=true]\r\x1b[0K{title}",
            epoch()
        ),
        Format::Azure => format!("##[group]{}", one_line(title)),
        Format::TeamCity => format!("##teamcity[blockOpened name='{}']", tc(title)),
        Format::Buildkite => format!("--- {}", one_line(title)),
        Format::Plain => format!("==> {}", one_line(title)),
    };
    s.group = Some(Open {
        title: title.to_string(),
        name,
        started: Instant::now(),
        timed,
    });
    let to_stderr = s.stderr;
    drop(s);
    write_line(to_stderr, &out);
}

/// Closes the open group, if any.
pub fn end_group() {
    let Some(f) = format() else { return };
    let mut s = state();
    close(&mut s, f);
}

fn close(s: &mut State, f: Format) {
    let Some(g) = s.group.take() else { return };
    let took = duration(g.started.elapsed());
    let out = match f {
        Format::GitHub => Some("::endgroup::".to_string()),
        Format::GitLab => Some(format!(
            "\x1b[0Ksection_end:{}:{}\r\x1b[0K",
            epoch(),
            g.name
        )),
        Format::Azure => Some("##[endgroup]".to_string()),
        Format::TeamCity => Some(format!("##teamcity[blockClosed name='{}']", tc(&g.title))),
        // (a Buildkite group runs to the next header)
        Format::Buildkite => None,
        Format::Plain => g
            .timed
            .then(|| format!("==> {} · {took}", one_line(&g.title))),
    };
    if let Some(out) = out {
        write_line(s.stderr, &out);
    }
}

/// Whether a group is open.
pub fn in_group() -> bool {
    state().group.is_some()
}

/// A group open for as long as the value lives (closed when dropped, unless another group replaced it).
pub struct Group(usize);

impl Group {
    pub fn open(title: &str) -> Group {
        group(title);
        Group(state().groups)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        let Some(f) = format() else { return };
        let mut s = state();
        if s.groups == self.0 {
            close(&mut s, f);
        }
    }
}

// ------------------------------------------------------------------------------------------------------------------
// annotations

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Error,
    Warning,
}

impl Level {
    fn word(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warning => "warning",
        }
    }

    fn index(self) -> usize {
        match self {
            Level::Error => 0,
            Level::Warning => 1,
        }
    }
}

/// A problem to show on its source line: a type error, a lint error, a failed test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Annotation {
    pub level: Level,
    /// workspace-relative (None: the problem has no file, or its path couldn't be made workspace-relative)
    pub file: Option<String>,
    pub line: Option<u64>,
    pub col: Option<u64>,
    /// `TS2322`, an ESLint rule
    pub code: Option<String>,
    /// what it is and where: `TS2322 · my-scope/comp1`
    pub title: String,
    pub message: String,
}

impl Annotation {
    /// The plain form: `path:line:col: error CODE: message`, or `error: title: message` without a file.
    pub fn plain(&self) -> String {
        let msg = first_lines(&self.message, 1);
        let code = self
            .code
            .as_deref()
            .map(|c| format!(" {c}"))
            .unwrap_or_default();
        match &self.file {
            Some(f) => {
                let mut at = f.clone();
                if let Some(l) = self.line {
                    at.push_str(&format!(":{l}"));
                    if let Some(c) = self.col {
                        at.push_str(&format!(":{c}"));
                    }
                }
                format!("{at}: {}{code}: {msg}", self.level.word())
            }
            None => format!("{}{code}: {}: {msg}", self.level.word(), self.title),
        }
    }

    fn key(&self) -> String {
        format!(
            "{:?}|{:?}|{:?}|{:?}|{:?}|{}",
            self.level, self.file, self.line, self.col, self.code, self.message
        )
    }
}

/// Shows `a` the provider's way (GitHub's first 10 per level, the others' first 50; the rest counted for
/// [`finish`]'s note); a duplicate is shown once. Outside CI: nothing (the command printed the problem already).
/// An unrecognized CI or redirected output (not forced to plain) gets no lines: the command's own report has every
/// problem already, and a log read by a person shouldn't say each twice.
pub fn annotate(a: &Annotation) {
    let Some(Ci {
        provider,
        format: f,
        forced,
    }) = ci()
    else {
        return;
    };
    if provider == Provider::Generic && !forced {
        return;
    }
    let mut s = state();
    if !s.seen.insert(a.key()) {
        return;
    }
    if a.file.is_some() {
        s.located.push(a.clone());
    }
    let i = a.level.index();
    if s.shown[i] >= if f == Format::GitHub { GITHUB_CAP } else { CAP } {
        s.hidden[i] += 1;
        return;
    }
    s.shown[i] += 1;
    let out = render(f, a);
    let to_stderr = s.stderr;
    drop(s);
    write_line(to_stderr, &out);
}

/// `a` as provider `f` writes it.
fn render(f: Format, a: &Annotation) -> String {
    let msg = first_lines(&a.message, 20);
    match f {
        Format::GitHub => {
            let mut props = Vec::new();
            if let Some(file) = &a.file {
                props.push(format!("file={}", gh_prop(file)));
                if let Some(l) = a.line {
                    props.push(format!("line={l}"));
                }
                if let Some(c) = a.col {
                    props.push(format!("col={c}"));
                }
            }
            props.push(format!("title={}", gh_prop(&a.title)));
            format!(
                "::{} {}::{}",
                a.level.word(),
                props.join(","),
                gh_data(&msg)
            )
        }
        Format::Azure => {
            let mut props = vec![format!("type={}", a.level.word())];
            if let Some(file) = &a.file {
                props.push(format!("sourcepath={}", az_prop(file)));
                if let Some(l) = a.line {
                    props.push(format!("linenumber={l}"));
                }
                if let Some(c) = a.col {
                    props.push(format!("columnnumber={c}"));
                }
            }
            if let Some(c) = &a.code {
                props.push(format!("code={}", az_prop(c)));
            }
            format!(
                "##vso[task.logissue {}]{}",
                props.join(";"),
                az_data(&format!("{}: {msg}", a.title))
            )
        }
        Format::TeamCity => format!(
            "##teamcity[message text='{}' status='{}']",
            tc(&a.plain()),
            if a.level == Level::Error {
                "ERROR"
            } else {
                "WARNING"
            }
        ),
        Format::GitLab | Format::Buildkite | Format::Plain => a.plain(),
    }
}

/// The run ends (call it before printing a failure, and before exiting): the open group closed, a note on the
/// annotations left out, GitLab's Code Quality report written, TeamCity told of the problems.
pub fn finish(command: &str) {
    let Some(f) = format() else { return };
    let mut s = state();
    close(&mut s, f);
    let [errors, warnings] = std::mem::take(&mut s.hidden);
    let shown_errors = s.shown[0];
    let located = std::mem::take(&mut s.located);
    let to_stderr = s.stderr;
    drop(s);
    if errors + warnings > 0 {
        let what = [(errors, "error"), (warnings, "warning")]
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, w)| format!("{n} more {w}{}", if *n == 1 { "" } else { "s" }))
            .collect::<Vec<_>>()
            .join(" and ");
        let note = format!(
            "{what} not annotated: see the log above{}",
            if f == Format::GitHub {
                " and the job summary"
            } else {
                ""
            }
        );
        let out = match f {
            Format::GitHub => format!("::notice title=bitx {command}::{}", gh_data(&note)),
            Format::Azure => format!("##vso[task.logissue type=warning]{}", az_data(&note)),
            Format::TeamCity => {
                format!("##teamcity[message text='{}' status='WARNING']", tc(&note))
            }
            _ => format!("note: {note}"),
        };
        write_line(to_stderr, &out);
    }
    if f == Format::GitLab && !located.is_empty() {
        if let Err(e) = write_code_quality(&located) {
            write_line(
                to_stderr,
                &format!("note: couldn't write the Code Quality report: {e}"),
            );
        }
    }
    if f == Format::TeamCity && shown_errors + errors > 0 {
        let n = shown_errors + errors;
        write_line(
            to_stderr,
            &format!(
                "##teamcity[buildProblem description='{}' identity='bitx-{}']",
                tc(&format!(
                    "bitx {command}: {n} error{}",
                    if n == 1 { "" } else { "s" }
                )),
                slug(command)
            ),
        );
    }
}

// ------------------------------------------------------------------------------------------------------------------
// GitLab's Code Quality report

/// Where GitLab's Code Quality report goes: `BITX_CODEQUALITY_REPORT`, else `gl-code-quality-report.json` in the
/// current directory (the job's `artifacts:reports:codequality` names it).
pub fn code_quality_path() -> PathBuf {
    std::env::var_os("BITX_CODEQUALITY_REPORT")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("gl-code-quality-report.json"))
}

/// The report's entries for `located`: description, check name, fingerprint, severity and location, as GitLab's
/// merge request widget reads them.
pub fn code_quality(located: &[Annotation]) -> Vec<serde_json::Value> {
    located
        .iter()
        .filter_map(|a| {
            let path = a.file.as_ref()?;
            let check = a
                .code
                .clone()
                .unwrap_or_else(|| a.title.split(" · ").next().unwrap_or("bitx").to_string());
            let fingerprint = crate::hash::sha1_hex(
                format!("{path}|{:?}|{check}|{}", a.line, a.message).as_bytes(),
            );
            Some(serde_json::json!({
                "description": first_lines(&a.message, 1),
                "check_name": check,
                "fingerprint": fingerprint,
                "severity": if a.level == Level::Error { "major" } else { "minor" },
                "location": { "path": path, "lines": { "begin": a.line.unwrap_or(1) } },
            }))
        })
        .collect()
}

/// Writes the report, merged with the one an earlier bitx step of the job wrote (each fingerprint once).
fn write_code_quality(located: &[Annotation]) -> std::io::Result<()> {
    let path = code_quality_path();
    let mut entries: Vec<serde_json::Value> = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    for e in code_quality(located) {
        if !entries.iter().any(|x| x["fingerprint"] == e["fingerprint"]) {
            entries.push(e);
        }
    }
    std::fs::write(&path, serde_json::to_vec_pretty(&entries)?)
}

// ------------------------------------------------------------------------------------------------------------------
// the job summary and secrets

/// Adds `markdown` to the CI's job summary: GitHub's `$GITHUB_STEP_SUMMARY`, Azure's uploaded summary, a Buildkite
/// annotation (when `buildkite-agent` is there). Elsewhere the log's own summary block is the summary.
/// (`$GITHUB_STEP_SUMMARY` is written whenever it's set: the variable says where the summary goes.)
pub fn summary(markdown: &str) {
    let mut r = match std::env::var_os("GITHUB_STEP_SUMMARY").filter(|p| !p.is_empty()) {
        Some(p) => append(Path::new(&p), markdown),
        None => Ok(()),
    };
    if r.is_ok() {
        r = match format() {
            Some(Format::Azure) => azure_summary(markdown),
            Some(Format::Buildkite) => buildkite_annotate(markdown),
            _ => Ok(()),
        };
    }
    if let Err(e) = r {
        line(&format!("note: couldn't write the job summary: {e}"));
    }
}

fn append(path: &Path, text: &str) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    f.write_all(text.as_bytes())?;
    if !text.ends_with('\n') {
        f.write_all(b"\n")?;
    }
    Ok(())
}

/// Azure: the markdown in a file of the agent's temp directory, uploaded with the build.
fn azure_summary(markdown: &str) -> std::io::Result<()> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::var_os("AGENT_TEMPDIRECTORY")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let file = dir.join(format!(
        "bitx-summary-{}-{}.md",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::write(&file, markdown)?;
    line(&format!("##vso[task.uploadsummary]{}", file.display()));
    Ok(())
}

/// Buildkite: an annotation of the build, when the agent's CLI is on PATH.
fn buildkite_annotate(markdown: &str) -> std::io::Result<()> {
    let Some(agent) = crate::platform::which("buildkite-agent") else {
        return Ok(());
    };
    let mut child = std::process::Command::new(agent)
        .args(["annotate", "--context", "bitx", "--append"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(markdown.as_bytes())?;
    }
    child.wait()?;
    Ok(())
}

/// Asks the CI to hide `secret` wherever it would appear in the log (GitHub's `::add-mask::`, Azure's
/// `task.setsecret`); the other providers mask their own secret variables. On stderr, which both read commands from:
/// stdout may carry a `--json` document.
pub fn mask(secret: &str) {
    let secret = secret.trim();
    if secret.len() < 4 || secret.contains('\n') {
        return;
    }
    match format() {
        Some(Format::GitHub) => write_line(true, &format!("::add-mask::{secret}")),
        Some(Format::Azure) => write_line(true, &format!("##vso[task.setsecret]{secret}")),
        _ => {}
    }
}

// ------------------------------------------------------------------------------------------------------------------
// escaping

fn gh_data(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn gh_prop(s: &str) -> String {
    gh_data(s).replace(':', "%3A").replace(',', "%2C")
}

fn az_data(s: &str) -> String {
    s.replace('%', "%AZP25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn az_prop(s: &str) -> String {
    az_data(s).replace(';', "%3B").replace(']', "%5D")
}

fn tc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '|' => out.push_str("||"),
            '\'' => out.push_str("|'"),
            '\n' => out.push_str("|n"),
            '\r' => out.push_str("|r"),
            '[' => out.push_str("|["),
            ']' => out.push_str("|]"),
            c => out.push(c),
        }
    }
    out
}

fn one_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

fn slug(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    out.trim_matches('_').chars().take(40).collect()
}

/// The first `n` non-empty lines of `s`, trimmed at the end.
fn first_lines(s: &str, n: usize) -> String {
    s.lines()
        .filter(|l| !l.trim().is_empty())
        .take(n)
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

fn epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `0.4s`, `12s`, `2m 05s`
pub fn duration(d: std::time::Duration) -> String {
    let s = d.as_secs_f64();
    if s < 10.0 {
        format!("{s:.1}s")
    } else if s < 60.0 {
        format!("{}s", s.round() as u64)
    } else {
        let s = s.round() as u64;
        format!("{}m {:02}s", s / 60, s % 60)
    }
}

// ------------------------------------------------------------------------------------------------------------------
// paths

/// Maps the paths tools print (in a build's capsules, absolute in the workspace, relative to a component) to
/// workspace-relative ones.
pub struct PathMap {
    roots: Vec<PathBuf>,
    /// (capsule dir, its dir name, the component's rootDir)
    capsules: Vec<(PathBuf, String, String)>,
}

impl PathMap {
    pub fn new(ws_root: &Path) -> PathMap {
        let mut roots = vec![ws_root.to_path_buf()];
        if let Ok(real) = ws_root.canonical() {
            if real != ws_root {
                roots.push(real);
            }
        }
        PathMap {
            roots,
            capsules: Vec::new(),
        }
    }

    /// A capsule (`dir`, e.g. `…/capsules/<hash>/comp1`) of the component in `root_dir`.
    pub fn capsule(mut self, dir: &Path, root_dir: &str) -> PathMap {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        self.capsules.push((
            dir.to_path_buf(),
            name,
            root_dir.trim_end_matches('/').to_string(),
        ));
        self
    }

    /// `path` workspace-relative, `component` the rootDir of the component it's reported for (a relative path is
    /// that component's, or the capsules root's). None: outside the workspace and its capsules, or in node_modules.
    pub fn to_workspace(&self, path: &str, component: Option<&str>) -> Option<String> {
        let path = path.trim();
        let p = match path.strip_prefix("file://") {
            // a URL's path (Node's ESM frames): `/C:/…` on Windows is `C:/…`, and `%7E` (an 8.3 name's `~`) decoded
            Some(url) => {
                let url = percent_decoded(url);
                let b = url.as_bytes();
                if b.len() > 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
                    url[1..].to_string()
                } else {
                    url
                }
            }
            None => path.to_string(),
        }
        .replace('\\', "/");
        if p.is_empty()
            || p.contains("/node_modules/")
            || p.starts_with("node_modules/")
            || p.starts_with("node:")
            || p.starts_with("internal/")
        {
            return None;
        }
        let absolute = p.starts_with('/') || p.as_bytes().get(1) == Some(&b':');
        if absolute {
            for (dir, _, root) in &self.capsules {
                let real = dir.canonical().unwrap_or_else(|_| dir.clone());
                for d in [dir, &real] {
                    let d = d.to_string_lossy().replace('\\', "/");
                    if let Some(rest) = p.strip_prefix(&format!("{d}/")) {
                        return Some(join(root, rest));
                    }
                }
            }
            // a capsule of another build of the workspace (`…/capsules/<hash>/<name>/…`)
            if let Some(i) = p.find("/capsules/") {
                let after = &p[i + "/capsules/".len()..];
                if let Some((_, rest)) = after.split_once('/') {
                    if let Some(mapped) = self.from_capsules_root(rest) {
                        return Some(mapped);
                    }
                }
            }
            for r in &self.roots {
                let r = r.to_string_lossy().replace('\\', "/");
                if let Some(rest) = p.strip_prefix(&format!("{r}/")) {
                    return Some(rest.to_string());
                }
            }
            return None;
        }
        let p = p.trim_start_matches("./");
        if p.starts_with("../") {
            return None;
        }
        // relative to the capsules root (jest's frames: `comp1/index.spec.ts:3:15`)
        if let Some(mapped) = self.from_capsules_root(p) {
            return Some(mapped);
        }
        match component {
            Some(root)
                if !root.is_empty() && root != "." && !p.starts_with(&format!("{root}/")) =>
            {
                Some(join(root, p))
            }
            _ => Some(p.to_string()),
        }
    }

    /// `<capsule name>/<rest>` as the component's `<rootDir>/<rest>`.
    fn from_capsules_root(&self, p: &str) -> Option<String> {
        let (first, rest) = p.split_once('/')?;
        self.capsules
            .iter()
            .find(|(_, name, _)| name == first)
            .map(|(_, _, root)| join(root, rest))
    }
}

/// A URL's path with its `%XX` escapes decoded (one that isn't valid kept as it is).
fn percent_decoded(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn join(root: &str, rest: &str) -> String {
    if root.is_empty() || root == "." {
        rest.to_string()
    } else {
        format!("{root}/{rest}")
    }
}

// ------------------------------------------------------------------------------------------------------------------
// parsers

/// A problem a tool printed, its path as printed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub level: Level,
    pub file: Option<String>,
    pub line: Option<u64>,
    pub col: Option<u64>,
    pub code: Option<String>,
    /// a test's name (`suite › test`), for its title
    pub test: Option<String>,
    pub message: String,
}

/// TypeScript's diagnostics: `path(line,col): error TS2322: message` and the pretty `path:line:col - error TS2322:
/// message`; a message's continuation lines (indented) go with it.
pub fn parse_tsc(text: &str) -> Vec<Found> {
    let text = crate::ripple::strip_ansi(text);
    let mut out: Vec<Found> = Vec::new();
    let mut last: Option<usize> = None;
    for l in text.lines() {
        if let Some(f) = tsc_line(l) {
            out.push(f);
            last = Some(out.len() - 1);
            continue;
        }
        // a continuation: "  Type 'x' is missing the following properties …"
        match last {
            Some(i)
                if l.starts_with("  ")
                    && !l.trim().is_empty()
                    && !l.trim_start().starts_with(|c: char| c.is_ascii_digit())
                    && !l.contains('~') =>
            {
                let m = &mut out[i].message;
                m.push('\n');
                m.push_str(l.trim());
            }
            _ => last = None,
        }
    }
    out
}

fn tsc_line(l: &str) -> Option<Found> {
    let l = l.trim();
    for sev in ["error", "warning"] {
        // `path(line,col): error TS1234: message`
        if let Some(i) = l.find(&format!("): {sev} TS")) {
            let head = &l[..i];
            let open = head.rfind('(')?;
            let (file, pos) = (&head[..open], &head[open + 1..]);
            let (line, col) = pos.split_once(',')?;
            let rest = &l[i + 3 + sev.len() + 1..];
            let (code, message) = rest.split_once(": ")?;
            return Some(Found {
                level: level(sev),
                file: Some(file.to_string()),
                line: line.trim().parse().ok(),
                col: col.trim().parse().ok(),
                code: Some(code.to_string()),
                test: None,
                message: message.to_string(),
            });
        }
        // `path:line:col - error TS1234: message`
        if let Some(i) = l.find(&format!(" - {sev} TS")) {
            let head = &l[..i];
            let mut parts = head.rsplitn(3, ':');
            let col = parts.next()?.parse().ok();
            let line = parts.next()?.parse().ok();
            let file = parts.next()?;
            let rest = &l[i + 3 + sev.len() + 1..];
            let (code, message) = rest.split_once(": ")?;
            return Some(Found {
                level: level(sev),
                file: Some(file.to_string()),
                line,
                col,
                code: Some(code.to_string()),
                test: None,
                message: message.to_string(),
            });
        }
    }
    None
}

fn level(sev: &str) -> Level {
    if sev == "warning" {
        Level::Warning
    } else {
        Level::Error
    }
}

/// ESLint's (and oxlint's) stylish output: a file's path on its own line, then `  line:col  error  message  rule`.
pub fn parse_eslint(text: &str) -> Vec<Found> {
    let text = crate::ripple::strip_ansi(text);
    let mut out = Vec::new();
    let mut file: Option<String> = None;
    for l in text.lines() {
        if l.trim().is_empty() {
            continue;
        }
        if !l.starts_with(' ') && !l.starts_with('\t') {
            let t = l.trim();
            file = (!t.starts_with('✖')
                && !t.contains("problem")
                && (t.contains('/') || t.contains('.')))
            .then(|| t.to_string());
            continue;
        }
        let Some(f) = &file else { continue };
        let t = l.trim();
        let mut words = t.splitn(2, char::is_whitespace);
        let Some((line, col)) = words.next().and_then(|p| p.split_once(':')) else {
            continue;
        };
        let (Ok(line), Ok(col)) = (line.parse::<u64>(), col.parse::<u64>()) else {
            continue;
        };
        let rest = words.next().unwrap_or("").trim_start();
        let (sev, rest) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if sev != "error" && sev != "warning" {
            continue;
        }
        // the rule is the last column, after two or more spaces
        let rest = rest.trim();
        let (message, rule) = match rest.rfind("  ") {
            Some(i) => (rest[..i].trim(), Some(rest[i..].trim().to_string())),
            None => (rest, None),
        };
        out.push(Found {
            level: level(sev),
            file: Some(f.clone()),
            line: Some(line),
            col: Some(col),
            code: rule.filter(|r| !r.is_empty()),
            test: None,
            message: message.to_string(),
        });
    }
    out
}

/// ESLint's JSON results (`[{ filePath, messages: [{ line, column, severity, message, ruleId }] }]`), as legacy's
/// `bit lint --json` keeps them per component.
pub fn eslint_json(results: &serde_json::Value) -> Vec<Found> {
    let mut out = Vec::new();
    for r in results.as_array().into_iter().flatten() {
        let file = r["filePath"].as_str().map(String::from);
        for m in r["messages"].as_array().into_iter().flatten() {
            let sev = m["severity"].as_u64().unwrap_or(0);
            if sev == 0 {
                continue;
            }
            out.push(Found {
                level: if sev >= 2 || m["fatal"] == true {
                    Level::Error
                } else {
                    Level::Warning
                },
                file: file.clone(),
                line: m["line"].as_u64(),
                col: m["column"].as_u64(),
                code: m["ruleId"].as_str().map(String::from),
                test: None,
                message: m["message"].as_str().unwrap_or("").to_string(),
            });
        }
    }
    out
}

/// The failed tests in a test runner's output - Jest's `● suite › test`, Mocha's `1) suite test:`, Vitest's
/// `FAIL path > suite > test` - each with its first message line and its location: the first stack frame outside
/// node_modules (`at … (path:line:col)`, `❯ path:line:col`).
pub fn parse_test_failures(text: &str) -> Vec<Found> {
    let text = crate::ripple::strip_ansi(text);
    let lines: Vec<&str> = text.lines().collect();
    let mut starts: Vec<(usize, String)> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        if let Some(name) = t.strip_prefix("● ") {
            // (not Jest's "● Console" blocks, nor the "Test suite failed to run" header's)
            if name != "Console" {
                starts.push((i, name.trim().to_string()));
            }
        } else if let Some(name) = t.strip_prefix("FAIL ").filter(|n| n.contains(" > ")) {
            starts.push((i, name.split(" > ").skip(1).collect::<Vec<_>>().join(" › ")));
        } else if let Some(name) = mocha_failure(t, lines.get(i + 1).copied()) {
            starts.push((i, name));
        }
    }
    let mut out = Vec::new();
    for (k, (i, name)) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map(|s| s.0).unwrap_or(lines.len());
        let block = &lines[i + 1..end];
        let message = block
            .iter()
            .map(|l| l.trim())
            .find(|l| {
                !l.is_empty()
                    && frame(l).is_none()
                    && !l.starts_with('>')
                    && !l.starts_with(|c: char| c.is_ascii_digit() && l.contains(" | "))
                    && !l.ends_with(':')
            })
            .unwrap_or("failed")
            .to_string();
        let at = block
            .iter()
            .filter_map(|l| frame(l.trim()))
            .find(|(f, _, _)| {
                !f.contains("node_modules")
                    && !f.starts_with("node:")
                    && !f.starts_with("internal/")
            });
        let (file, line, col) = match at {
            Some((f, l, c)) => (Some(f), Some(l), c),
            None => (None, None, None),
        };
        out.push(Found {
            level: Level::Error,
            file,
            line,
            col,
            code: None,
            test: Some(name.clone()),
            message,
        });
    }
    out
}

/// A failed test as a runner's results report it (its name, its failure with the stack): located at the stack's
/// first frame outside node_modules, else in its spec file.
pub fn test_failure(name: &str, failure: &str, spec: &str) -> Found {
    let text = crate::ripple::strip_ansi(failure);
    let at = text
        .lines()
        .filter_map(|l| frame(l.trim()))
        .find(|(f, _, _)| {
            !f.contains("node_modules") && !f.starts_with("node:") && !f.starts_with("internal/")
        });
    let message = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && frame(l).is_none())
        .unwrap_or("failed")
        .to_string();
    let (file, line, col) = match at {
        Some((f, l, c)) => (Some(f), Some(l), c),
        None => (Some(spec.to_string()), None, None),
    };
    Found {
        level: Level::Error,
        file,
        line,
        col,
        code: None,
        test: Some(name.to_string()),
        message,
    }
}

/// A bundler's "Module build failed" errors (Rspack's / webpack's, as legacy's preview task reports them: `message:` with
/// the loader's error, `moduleName:`, `moduleIdentifier: <loaders>!<file>`): each at the module's file - its source in
/// the capsule, not the copy in dist/ the bundler read - and the line the loader reports, with the loader's own message
/// (`format-price.docs.mdx:12:2: Unexpected character …` → line 12, col 2, `Unexpected character …`).
pub fn parse_module_build_errors(text: &str) -> Vec<Found> {
    let text = crate::ripple::strip_ansi(text);
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let Some(id) = l.trim().strip_prefix("moduleIdentifier:") else {
            continue;
        };
        let Some(file) = id
            .trim()
            .rsplit('!')
            .next()
            .map(str::trim)
            .filter(|f| !f.is_empty())
        else {
            continue;
        };
        // the block's error: from its `message:` line up to this one
        let start = lines[..i]
            .iter()
            .rposition(|l| l.trim_start().starts_with("message:"))
            .unwrap_or(i);
        let header = module_error_line(lines[start]);
        let error = lines[start..i]
            .iter()
            .map(|l| module_error_line(l))
            .find(|l| {
                !l.is_empty()
                    && !l.starts_with("Module build failed")
                    && !l.starts_with("moduleName:")
            });
        let name = Path::new(file)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        // `<file>:<line>:<col>: <message>`, of the module's file (by its name)
        let at = error.as_deref().and_then(|e| {
            let (loc, msg) = e.split_once(": ")?;
            let mut parts = loc.rsplitn(3, ':');
            let col: u64 = parts.next()?.parse().ok()?;
            let line: u64 = parts.next()?.parse().ok()?;
            let named = parts.next()?;
            (Path::new(named)
                .file_name()
                .is_some_and(|n| n.to_string_lossy() == name))
            .then(|| (line, col, msg.trim().to_string()))
        });
        // a loader reports the source's line: the copy in dist/ is the source's (an MDX file the compiler copies as is)
        let file = match (&at, file.rfind("/dist/")) {
            (Some(_), Some(d)) if file[d + "/dist/".len()..] == name => {
                format!("{}/{name}", &file[..d])
            }
            _ => file.to_string(),
        };
        let (line, col, message) = match at {
            Some((l, c, m)) => (Some(l), Some(c), m),
            None => (None, None, error.unwrap_or(header)),
        };
        out.push(Found {
            level: Level::Error,
            file: Some(file),
            line,
            col,
            code: None,
            test: None,
            message,
        });
    }
    out
}

/// A line of a bundler's error without its decoration (`message:`, miette's `×` and `╰─▶`).
fn module_error_line(l: &str) -> String {
    let t = l.trim();
    let t = t.strip_prefix("message:").unwrap_or(t).trim();
    t.trim_start_matches(|c: char| {
        c == '×' || c == '╰' || c == '─' || c == '▶' || c == '│' || c.is_whitespace()
    })
    .trim()
    .to_string()
}

/// A bundler's error text for a reader (the pull request's comment, the terminal; the full text is in the build's
/// log): the loader of `Module build failed (from <path>)` named by its package, and `moduleName:` with the loader
/// chain of `moduleIdentifier:` as one `file:` line - the module's file in the workspace, at the loader's line.
fn readable_module_errors(text: &str, paths: &PathMap) -> String {
    if !text.contains("moduleIdentifier:") {
        return text.to_string();
    }
    let found = parse_module_build_errors(text);
    let mut at = found.iter();
    let mut out = Vec::new();
    for l in text.lines() {
        let t = l.trim_start();
        if t.starts_with("moduleName:") {
            continue;
        }
        if t.starts_with("moduleIdentifier:") {
            if let Some(f) = at.next() {
                let path = f.file.as_deref().unwrap_or_default();
                let file = paths.to_workspace(path, None).unwrap_or_else(|| {
                    Path::new(path)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default()
                });
                let pos = match (f.line, f.col) {
                    (Some(l), Some(c)) => format!(":{l}:{c}"),
                    (Some(l), None) => format!(":{l}"),
                    _ => String::new(),
                };
                out.push(format!("file: {file}{pos}"));
            }
            continue;
        }
        const FROM: &str = "Module build failed (from ";
        out.push(
            match l
                .find(FROM)
                .map(|i| i + FROM.len())
                .and_then(|from| l[from..].rfind(')').map(|end| (from, from + end)))
            {
                Some((from, end)) => {
                    format!("{}{}{}", &l[..from], package_of(&l[from..end]), &l[end..])
                }
                None => l.to_string(),
            },
        );
    }
    out.join("\n")
}

/// The package a file in node_modules is of (`./node_modules/.pnpm/@a+b@1/node_modules/@a/b/dist/index.js` → `@a/b`);
/// another path as it is.
fn package_of(path: &str) -> String {
    let p = path.replace('\\', "/");
    let Some(i) = p.rfind("node_modules/") else {
        return path.to_string();
    };
    let mut parts = p[i + "node_modules/".len()..].split('/');
    match (parts.next(), parts.next()) {
        (Some(scope), Some(name)) if scope.starts_with('@') => format!("{scope}/{name}"),
        (Some(name), _) if !name.is_empty() => name.to_string(),
        _ => path.to_string(),
    }
}

/// Mocha's failure header: `1) suite` followed by the test's line ending in `:` (or `1) suite test:` alone).
fn mocha_failure(t: &str, next: Option<&str>) -> Option<String> {
    let (n, rest) = t.split_once(") ")?;
    if n.is_empty() || !n.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if let Some(name) = rest.strip_suffix(':') {
        return Some(name.trim().to_string());
    }
    let test = next?.trim().strip_suffix(':')?;
    Some(format!("{} › {}", rest.trim(), test.trim()))
}

/// A stack frame's location: `at fn (path:line:col)`, `at path:line:col`, `❯ path:line:col`.
fn frame(t: &str) -> Option<(String, u64, Option<u64>)> {
    let loc = if let Some(rest) = t.strip_prefix("at ") {
        match (rest.rfind('('), rest.ends_with(')')) {
            (Some(i), true) => &rest[i + 1..rest.len() - 1],
            _ => rest,
        }
    } else if let Some(rest) = t.strip_prefix("❯ ") {
        rest.split_whitespace().next()?
    } else {
        return None;
    };
    let mut parts = loc.rsplitn(3, ':');
    let a = parts.next()?;
    let b = parts.next()?;
    match parts.next() {
        Some(file) => Some((file.to_string(), b.parse().ok()?, a.parse().ok())),
        None => Some((b.to_string(), a.parse().ok()?, None)),
    }
}

/// Every problem in a task's error text: TypeScript's diagnostics, ESLint's, failed tests (whichever it has).
pub fn parse_any(text: &str) -> Vec<Found> {
    // (a bundler's module errors and TypeScript's diagnostics can share a task's text: both)
    let mut found = parse_module_build_errors(text);
    found.extend(parse_tsc(text));
    if !found.is_empty() {
        return found;
    }
    let tests = parse_test_failures(text);
    if !tests.is_empty() {
        return tests;
    }
    parse_eslint(text)
}

// ------------------------------------------------------------------------------------------------------------------
// a build's results

/// The paths of a workspace's build: its capsules (bitx's capsules root, a dir per component) mapped to the
/// components' rootDirs.
pub fn build_paths(
    ws: &crate::workspace::Workspace,
    tasks: &[crate::local_build::TaskRun],
) -> PathMap {
    let mut ids: Vec<crate::models::ComponentId> = Vec::new();
    for (id, _) in tasks.iter().flat_map(|t| &t.components) {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    let names = crate::build_pipeline::capsule_dir_names(&ids);
    let root = crate::build_pipeline::capsules_root(ws);
    let root = root.canonical().unwrap_or(root);
    let bitmap = ws.bitmap().ok();
    let mut map = PathMap::new(&ws.root);
    for id in &ids {
        let root_dir = bitmap
            .as_ref()
            .and_then(|b| b.entries.iter().find(|e| e.id() == *id))
            .map(|e| e.root_dir().to_string());
        if let (Some(root_dir), Some(name)) = (root_dir, names.get(id)) {
            map = map.capsule(&root.join(name), &root_dir);
        }
    }
    map
}

/// The component's rootDir, for its relative paths.
fn root_dir_of(
    ws: &crate::workspace::Workspace,
    id: &crate::models::ComponentId,
) -> Option<String> {
    ws.bitmap()
        .ok()?
        .entries
        .iter()
        .find(|e| e.id() == *id)
        .map(|e| e.root_dir().to_string())
}

/// The annotations of `found` problems of a component (`id`, in `root_dir`) reported by `source` (a task's label,
/// `lint`, `check-types`).
pub fn annotations(
    found: &[Found],
    paths: &PathMap,
    id: &str,
    root_dir: Option<&str>,
    source: &str,
    level: Option<Level>,
) -> Vec<Annotation> {
    found
        .iter()
        .map(|f| {
            let what = match (&f.test, &f.code) {
                (Some(t), _) => format!("Test failed · {t}"),
                (None, Some(c)) => c.clone(),
                (None, None) => source.to_string(),
            };
            Annotation {
                level: level.unwrap_or(f.level),
                file: f
                    .file
                    .as_deref()
                    .and_then(|p| paths.to_workspace(p, root_dir)),
                line: f.line,
                col: f.col,
                code: f.code.clone(),
                title: format!("{what} · {id}"),
                message: f.message.clone(),
            }
        })
        .collect()
}

/// The problems of a build's failed tasks as annotations: each TypeScript diagnostic, lint error and failed test on
/// its source line (workspace-relative), else the component's first error line. A failure `--loose` lets through
/// is a warning.
pub fn build_annotations(
    ws: &crate::workspace::Workspace,
    tasks: &[crate::local_build::TaskRun],
    loose: bool,
) -> Vec<Annotation> {
    let paths = build_paths(ws, tasks);
    let mut out = Vec::new();
    for t in tasks {
        let level = if loose && t.is_loose_task() {
            Level::Warning
        } else {
            Level::Error
        };
        for (id, errors) in t.failed() {
            let text = errors.join("\n");
            let root = root_dir_of(ws, id);
            let found = parse_any(&text);
            if found.is_empty() {
                let first = text
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("failed");
                out.push(Annotation {
                    level,
                    file: None,
                    line: None,
                    col: None,
                    code: None,
                    title: format!("{} · {id}", t.label()),
                    message: map_paths(first, &paths, root.as_deref()),
                });
                continue;
            }
            out.extend(annotations(
                &found,
                &paths,
                &id.to_string(),
                root.as_deref(),
                &t.label(),
                Some(level),
            ));
        }
    }
    out
}

/// A build's error text with the capsule paths in it workspace-relative (`…/capsules/<hash>/ui.button/button.tsx(3,1)`
/// → `ui/button/button.tsx(3,1)`): a reader, and a problem matcher reading the log, find the file. A path outside
/// the workspace and its capsules is left as it is.
pub fn workspace_paths(
    ws: &crate::workspace::Workspace,
    tasks: &[crate::local_build::TaskRun],
    text: &str,
) -> String {
    let paths = build_paths(ws, tasks);
    map_text(&readable_module_errors(text, &paths), &paths)
}

/// `text`'s absolute paths workspace-relative, line by line (each line's indent kept); others left as they are.
fn map_text(text: &str, paths: &PathMap) -> String {
    text.lines()
        .map(|l| {
            let indent = &l[..l.len() - l.trim_start().len()];
            let mapped: Vec<String> = l
                .trim_start()
                .split(' ')
                .map(|w| map_word(w, paths, None).unwrap_or_else(|| w.to_string()))
                .collect();
            format!("{indent}{}", mapped.join(" "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A word that is (or starts with) an absolute path, the path workspace-relative; None when it isn't one, or isn't
/// the workspace's.
fn map_word(w: &str, paths: &PathMap, root: Option<&str>) -> Option<String> {
    let (lead, p, tail) = split_path(w)?;
    paths
        .to_workspace(p, root)
        .map(|mapped| format!("{lead}{mapped}{tail}"))
}

/// `text` with each absolute path in it workspace-relative (or its file name, when it isn't the workspace's).
fn map_paths(text: &str, paths: &PathMap, root: Option<&str>) -> String {
    text.split(' ')
        .map(|w| {
            let Some((lead, p, tail)) = split_path(w) else {
                return w.to_string();
            };
            let mapped = paths.to_workspace(p, root).unwrap_or_else(|| {
                Path::new(&p.replace('\\', "/"))
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default()
            });
            format!("{lead}{mapped}{tail}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A word that is (or starts with) an absolute path - `/x/y` or, on Windows, `C:\x\y` / `C:/x/y` - as what's before
/// it, the path, and what follows it (`(3,1): …`). Only a path's own word, maybe quoted or in parentheses: not a
/// component id (`acme.shop/button`) nor the end of a relative path; a relative one (`./x`, `../../x`) only into a
/// capsule (its dots dropped).
fn split_path(w: &str) -> Option<(&str, &str, &str)> {
    let b = w.as_bytes();
    let drive = |i: usize| {
        b[i].is_ascii_alphabetic()
            && b.get(i + 1) == Some(&b':')
            && matches!(b.get(i + 2), Some(b'\\' | b'/'))
    };
    let start = (0..b.len()).find(|&i| b[i] == b'/' || drive(i))?;
    let (lead, rest) = w.split_at(start);
    if rest.len() < 2 || lead.chars().any(char::is_alphanumeric) {
        return None;
    }
    // (past a drive's `C:`: its colon isn't the end)
    let skip = if rest.starts_with('/') { 0 } else { 2 };
    let end = rest[skip..]
        .find(['(', ':', '\'', '"', ','])
        .map_or(rest.len(), |e| e + skip);
    let (p, tail) = rest.split_at(end);
    let (lead, relative) = split_dots(lead);
    if relative && !p.replace('\\', "/").contains("/capsules/") {
        return None;
    }
    Some((lead, p, tail))
}

/// A word's lead before its first `/` without the dots of a relative path (`(..` → `(`), and whether it had them.
fn split_dots(lead: &str) -> (&str, bool) {
    let kept = lead.trim_end_matches('.');
    (kept, kept.len() != lead.len())
}

/// Legacy's closing count: `✔ Total 44 tasks. 44 succeeded. 0 failed. 0 skipped.` (`✖` when a task failed).
pub fn legacy_total(tasks: &[crate::local_build::TaskRun]) -> String {
    let (total, failed, skipped) = counts(tasks);
    format!(
        "{} Total {total} tasks. {} succeeded. {failed} failed. {skipped} skipped.",
        if failed > 0 { "✖" } else { "✔" },
        total - failed - skipped
    )
}

/// (tasks, failed, skipped)
fn counts(tasks: &[crate::local_build::TaskRun]) -> (usize, usize, usize) {
    let skipped = tasks.iter().filter(|t| t.skipped.is_some()).count();
    let failed = tasks
        .iter()
        .filter(|t| t.skipped.is_none() && t.failed().next().is_some())
        .count();
    (tasks.len(), failed, skipped)
}

/// The envs of a build in their first-seen order, each with its tasks.
pub fn by_env(
    tasks: &[crate::local_build::TaskRun],
) -> Vec<(String, Vec<&crate::local_build::TaskRun>)> {
    let mut envs: Vec<(String, Vec<&crate::local_build::TaskRun>)> = Vec::new();
    for t in tasks {
        let env = t.env.clone().unwrap_or_else(|| "(no env)".into());
        match envs.iter_mut().find(|(e, _)| *e == env) {
            Some((_, mine)) => mine.push(t),
            None => envs.push((env, vec![t])),
        }
    }
    envs
}

/// An env's group title: `teambit.harmony/node · 2 components · 10 tasks: 9 passed, 1 failed · 17s`.
pub fn env_title(env: &str, tasks: &[&crate::local_build::TaskRun]) -> String {
    let components = tasks.iter().map(|t| t.components.len()).max().unwrap_or(0);
    let failed = tasks
        .iter()
        .filter(|t| t.skipped.is_none() && t.failed().next().is_some())
        .count();
    let skipped = tasks.iter().filter(|t| t.skipped.is_some()).count();
    let ms: u64 = tasks.iter().map(|t| t.ms()).sum();
    let mut result = vec![format!("{} passed", tasks.len() - failed - skipped)];
    if failed > 0 {
        result.push(format!("{failed} failed"));
    }
    if skipped > 0 {
        result.push(format!("{skipped} skipped"));
    }
    format!(
        "{} {env} · {components} component{} · {} tasks: {} · {}",
        if failed > 0 { "✖" } else { "✔" },
        if components == 1 { "" } else { "s" },
        tasks.len(),
        result.join(", "),
        duration(std::time::Duration::from_millis(ms))
    )
}

/// A build's results as markdown, for the job summary: per env its components and tasks passed, failed and skipped
/// and its time; the failed components with their task and first error (located, workspace-relative).
pub fn build_markdown(
    tasks: &[crate::local_build::TaskRun],
    annotations: &[Annotation],
    loose: bool,
) -> String {
    let mut md = String::from(
        "| Env | Components | Passed | Failed | Skipped | Time |\n|---|---:|---:|---:|---:|---:|\n",
    );
    for (env, mine) in by_env(tasks) {
        let components = mine.iter().map(|t| t.components.len()).max().unwrap_or(0);
        let failed = mine
            .iter()
            .filter(|t| t.skipped.is_none() && t.failed().next().is_some())
            .count();
        let skipped = mine.iter().filter(|t| t.skipped.is_some()).count();
        let ms: u64 = mine.iter().map(|t| t.ms()).sum();
        md.push_str(&format!(
            "| `{env}` | {components} | {} | {failed} | {skipped} | {} |\n",
            mine.len() - failed - skipped,
            duration(std::time::Duration::from_millis(ms))
        ));
    }
    let mut rows: Vec<String> = Vec::new();
    for t in tasks {
        for (id, errors) in t.failed() {
            let id = id.to_string();
            let first = annotations
                .iter()
                .find(|a| a.title.ends_with(&format!(" · {id}")))
                .map(|a| {
                    if a.file.is_some() {
                        a.plain()
                    } else {
                        first_lines(&a.message, 1)
                    }
                })
                .unwrap_or_else(|| {
                    errors
                        .iter()
                        .flat_map(|e| e.lines())
                        .map(str::trim)
                        .find(|l| !l.is_empty())
                        .unwrap_or("")
                        .to_string()
                });
            let first: String = if first.chars().count() > 160 {
                format!("{}…", first.chars().take(160).collect::<String>())
            } else {
                first
            };
            let allowed = if loose && t.is_loose_task() {
                " (allowed by --loose)"
            } else {
                ""
            };
            rows.push(format!(
                "| `{id}` | `{}`{allowed} | {} |",
                t.label(),
                md_cell(&first)
            ));
        }
    }
    if !rows.is_empty() {
        md.push_str(
            "\n**Failed components**\n\n| Component | Task | First error |\n|---|---|---|\n",
        );
        md.push_str(&rows.join("\n"));
        md.push('\n');
    }
    md
}

/// `s` safe in a markdown table cell.
fn md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ").replace('`', "'")
}

/// The job summary of a `bitx build`: its verdict, legacy's counts, the per-env table and the failures.
pub fn build_summary(
    tasks: &[crate::local_build::TaskRun],
    annotations: &[Annotation],
    components: usize,
    loose: bool,
    took: std::time::Duration,
) -> String {
    let (total, failed, skipped) = counts(tasks);
    let failing = tasks.iter().any(|t| {
        t.skipped.is_none() && t.failed().next().is_some() && !(loose && t.is_loose_task())
    });
    let envs = by_env(tasks).len();
    format!(
        "### bitx build · {}\n\n{components} component{} · {envs} env{} · Total {total} tasks. {} succeeded. {failed} failed. {skipped} skipped. · {}\n\n{}\n",
        if failing { "❌ failed" } else { "✅ succeeded" },
        if components == 1 { "" } else { "s" },
        if envs == 1 { "" } else { "s" },
        total - failed - skipped,
        duration(took),
        build_markdown(tasks, annotations, loose)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn detects_the_provider_and_a_forced_format() {
        let d = |pairs: &[(&str, &str)], terminal| {
            detect_from(env(pairs), terminal).map(|c| (c.provider, c.format))
        };
        assert_eq!(
            d(&[("GITHUB_ACTIONS", "true"), ("CI", "true")], false),
            Some((Provider::GitHub, Format::GitHub))
        );
        assert_eq!(
            d(&[("GITLAB_CI", "true")], false),
            Some((Provider::GitLab, Format::GitLab))
        );
        assert_eq!(
            d(&[("TF_BUILD", "True")], false),
            Some((Provider::Azure, Format::Azure))
        );
        assert_eq!(
            d(&[("TEAMCITY_VERSION", "2024.1")], false),
            Some((Provider::TeamCity, Format::TeamCity))
        );
        assert_eq!(
            d(&[("BUILDKITE", "true")], false),
            Some((Provider::Buildkite, Format::Buildkite))
        );
        assert_eq!(
            d(&[("BITBUCKET_BUILD_NUMBER", "7")], false),
            Some((Provider::Bitbucket, Format::Plain))
        );
        assert_eq!(
            d(&[("CIRCLECI", "true")], false),
            Some((Provider::CircleCi, Format::Plain))
        );
        assert_eq!(
            d(&[("JENKINS_URL", "http://ci")], false),
            Some((Provider::Jenkins, Format::Plain))
        );
        assert_eq!(
            d(&[("CI", "1")], true),
            Some((Provider::Generic, Format::Plain))
        );
        // redirected output reads like CI; a developer's terminal is bitx's own
        assert_eq!(d(&[], false), Some((Provider::Generic, Format::Plain)));
        assert_eq!(d(&[("CI", "false")], true), None);
        assert_eq!(
            d(
                &[("GITHUB_ACTIONS", "true"), ("BITX_CI_FORMAT", "plain")],
                false
            ),
            Some((Provider::Generic, Format::Plain))
        );
        assert_eq!(
            d(&[("BITX_CI_FORMAT", "github")], true),
            Some((Provider::GitHub, Format::GitHub))
        );
        assert_eq!(
            d(
                &[("BITX_CI_FORMAT", "nonsense"), ("GITLAB_CI", "true")],
                false
            ),
            Some((Provider::GitLab, Format::GitLab))
        );
    }

    fn ts_error() -> Annotation {
        Annotation {
            level: Level::Error,
            file: Some("comp1/index.ts".into()),
            line: Some(3),
            col: Some(7),
            code: Some("TS2322".into()),
            title: "TS2322 · my-scope/comp1".into(),
            message: "Type 'string' is not assignable to type 'number'.".into(),
        }
    }

    #[test]
    fn renders_each_providers_annotation() {
        let a = ts_error();
        assert_eq!(render(Format::GitHub, &a), "::error file=comp1/index.ts,line=3,col=7,title=TS2322 · my-scope/comp1::Type 'string' is not assignable to type 'number'.");
        assert_eq!(render(Format::Azure, &a), "##vso[task.logissue type=error;sourcepath=comp1/index.ts;linenumber=3;columnnumber=7;code=TS2322]TS2322 · my-scope/comp1: Type 'string' is not assignable to type 'number'.");
        assert_eq!(render(Format::TeamCity, &a), "##teamcity[message text='comp1/index.ts:3:7: error TS2322: Type |'string|' is not assignable to type |'number|'.' status='ERROR']");
        assert_eq!(
            render(Format::Plain, &a),
            "comp1/index.ts:3:7: error TS2322: Type 'string' is not assignable to type 'number'."
        );
        let mut multi = a.clone();
        multi.message = "50% done\nnext: line".into();
        multi.title = "a, b: c".into();
        assert!(
            render(Format::GitHub, &multi).ends_with("title=a%2C b%3A c::50%25 done%0Anext: line"),
            "{}",
            render(Format::GitHub, &multi)
        );
    }

    #[test]
    fn code_quality_entries_have_gitlabs_fields() {
        let e = &code_quality(&[ts_error()])[0];
        assert_eq!(
            e["description"],
            "Type 'string' is not assignable to type 'number'."
        );
        assert_eq!(e["check_name"], "TS2322");
        assert_eq!(e["severity"], "major");
        assert_eq!(e["location"]["path"], "comp1/index.ts");
        assert_eq!(e["location"]["lines"]["begin"], 3);
        assert_eq!(e["fingerprint"].as_str().unwrap().len(), 40);
    }

    #[test]
    fn parses_typescripts_diagnostics() {
        let text = "/tmp/caps/abc/comp1/index.ts(1,14): error TS2322: Type 'string' is not assignable to type 'number'.\n\
                    src/b.ts:4:2 - error TS2554: Expected 1 arguments, but got 0.\n\
                    \x1b[96msrc/c.ts\x1b[0m(9,1): warning TS6133: 'x' is declared but its value is never read.\n\
                    src/d.ts(2,3): error TS2741: Property 'a' is missing in type '{}'.\n  Property 'a' is declared here.\n";
        let f = parse_tsc(text);
        assert_eq!(f.len(), 4, "{f:?}");
        assert_eq!(
            (
                f[0].file.as_deref(),
                f[0].line,
                f[0].col,
                f[0].code.as_deref()
            ),
            (
                Some("/tmp/caps/abc/comp1/index.ts"),
                Some(1),
                Some(14),
                Some("TS2322")
            )
        );
        assert_eq!(
            f[0].message,
            "Type 'string' is not assignable to type 'number'."
        );
        assert_eq!(
            (
                f[1].file.as_deref(),
                f[1].line,
                f[1].col,
                f[1].code.as_deref()
            ),
            (Some("src/b.ts"), Some(4), Some(2), Some("TS2554"))
        );
        assert_eq!(
            (f[2].file.as_deref(), f[2].level),
            (Some("src/c.ts"), Level::Warning)
        );
        assert_eq!(
            f[3].message,
            "Property 'a' is missing in type '{}'.\nProperty 'a' is declared here."
        );
    }

    #[test]
    fn parses_eslints_stylish_output() {
        let text = "\n/ws/comp1/index.ts\n  1:7   error    'unused' is assigned a value but never used  no-unused-vars\n  4:1   warning  Unexpected console statement                  no-console\n\n✖ 2 problems (1 error, 1 warning)\n";
        let f = parse_eslint(text);
        assert_eq!(f.len(), 2, "{f:?}");
        assert_eq!(
            (f[0].file.as_deref(), f[0].line, f[0].col, f[0].level),
            (Some("/ws/comp1/index.ts"), Some(1), Some(7), Level::Error)
        );
        assert_eq!(
            (f[0].message.as_str(), f[0].code.as_deref()),
            (
                "'unused' is assigned a value but never used",
                Some("no-unused-vars")
            )
        );
        assert_eq!(
            (f[1].level, f[1].code.as_deref()),
            (Level::Warning, Some("no-console"))
        );
        let json = serde_json::json!([{ "filePath": "/ws/comp1/index.ts", "messages": [{ "line": 2, "column": 3, "severity": 2, "message": "bad", "ruleId": "no-var" }, { "line": 5, "column": 1, "severity": 1, "message": "meh", "ruleId": null }] }]);
        let f = eslint_json(&json);
        assert_eq!(
            (f[0].line, f[0].col, f[0].level, f[0].code.as_deref()),
            (Some(2), Some(3), Level::Error, Some("no-var"))
        );
        assert_eq!((f[1].level, f[1].code.as_deref()), (Level::Warning, None));
    }

    #[test]
    fn parses_jest_mocha_and_vitest_failures() {
        let jest = "  ● comp2 › adds\n\n    expect(received).toBe(expected) // Object.is equality\n\n    Expected: 2\n    Received: 1\n\n    > 3 |     expect(1).toBe(2);\n        |               ^\n\n      at Object.toBe (comp2/comp2.spec.js:3:15)\n      at node_modules/jest-circus/build/utils.js:298:28\n";
        let f = parse_test_failures(jest);
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(
            (
                f[0].test.as_deref(),
                f[0].file.as_deref(),
                f[0].line,
                f[0].col
            ),
            (
                Some("comp2 › adds"),
                Some("comp2/comp2.spec.js"),
                Some(3),
                Some(15)
            )
        );
        assert_eq!(
            f[0].message,
            "expect(received).toBe(expected) // Object.is equality"
        );
        let mocha = "  1) comp3\n       fails:\n     AssertionError: expected 1 to equal 2\n      at Context.<anonymous> (/ws/comp3/comp3.spec.js:5:20)\n      at process.processImmediate (node:internal/timers:476:21)\n";
        let f = parse_test_failures(mocha);
        assert_eq!(
            (f[0].test.as_deref(), f[0].file.as_deref(), f[0].line),
            (
                Some("comp3 › fails"),
                Some("/ws/comp3/comp3.spec.js"),
                Some(5)
            )
        );
        assert_eq!(f[0].message, "AssertionError: expected 1 to equal 2");
        let vitest = " FAIL  comp4/comp4.spec.ts > comp4 > works\nAssertionError: expected 1 to be 2\n ❯ comp4/comp4.spec.ts:4:15\n";
        let f = parse_test_failures(vitest);
        assert_eq!(
            (
                f[0].test.as_deref(),
                f[0].file.as_deref(),
                f[0].line,
                f[0].col
            ),
            (
                Some("comp4 › works"),
                Some("comp4/comp4.spec.ts"),
                Some(4),
                Some(15)
            )
        );
    }

    #[test]
    fn build_errors_name_workspace_files_not_capsules() {
        let m = PathMap::new(Path::new("/ws")).capsule(
            Path::new("/cache/capsules/abc/ui.price-tag"),
            "shop/ui/price-tag",
        );
        let text = "Failed task 1: \"compiler:TypescriptCompile\"\ncomponent: acme/ui/price-tag\n/home/runner/cache/capsules/de41/ui.price-tag/price-tag.tsx(16,39): error TS2322: Type 'number'\n  at (/cache/capsules/abc/ui.price-tag/x.ts:3:1)\nsee /etc/passwd and a/b/c";
        assert_eq!(
            map_text(text, &m),
            "Failed task 1: \"compiler:TypescriptCompile\"\ncomponent: acme/ui/price-tag\nshop/ui/price-tag/price-tag.tsx(16,39): error TS2322: Type 'number'\n  at (shop/ui/price-tag/x.ts:3:1)\nsee /etc/passwd and a/b/c"
        );
    }

    /// An MDX docs file's syntax error in the preview's bundle, as legacy's preview task reports it (rspack's error
    /// fields: the loader's message, moduleName relative to the workspace, the loader chain ending at the capsule's file).
    const MDX_ERROR: &str = "Failed task 1: \"teambit.preview/preview:GeneratePreview\" of env \"bitdev.node/node-env@6.0.29\"\ncomponent: acme/utils/format-price\nmessage:   × Module build failed (from ./node_modules/.pnpm/@teambit+mdx.modules.mdx-pre-loader@0.0.1/node_modules/@teambit/mdx.modules.mdx-pre-loader/dist/index.js):\n  ╰─▶   × format-price.docs.mdx:12:2: Unexpected character `!` (U+0021) before name, expected a character that can start a name, such as a letter, `$`, or `_` (note: to create a comment in MDX, use `{/* text */}`)\n      \nmoduleName: ../../../Library/Caches/bitx/capsules/de41/utils.format-price/dist/format-price.docs.mdx\nmoduleIdentifier: /ws/node_modules/.pnpm/babel-loader@9.1.3/node_modules/babel-loader/lib/index.js??ruleSet[1].rules[3].use[0]!/ws/node_modules/.pnpm/@mdx-js+loader@3.1.1/node_modules/@mdx-js/loader/index.cjs??ruleSet[1].rules[3].use[1]!/home/u/Library/Caches/bitx/capsules/de41/utils.format-price/dist/format-price.docs.mdx\n\nFound 1 errors in 1 components";

    #[test]
    fn an_mdx_build_error_is_at_the_docs_file_s_line() {
        let f = parse_any(MDX_ERROR);
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!((f[0].file.as_deref(), f[0].line, f[0].col), (Some("/home/u/Library/Caches/bitx/capsules/de41/utils.format-price/format-price.docs.mdx"), Some(12), Some(2)));
        assert!(
            f[0].message
                .starts_with("Unexpected character `!` (U+0021) before name"),
            "{}",
            f[0].message
        );
        let m = PathMap::new(Path::new("/ws")).capsule(
            Path::new("/home/u/Library/Caches/bitx/capsules/de41/utils.format-price"),
            "shop/utils/format-price",
        );
        let a = annotations(
            &f,
            &m,
            "acme/utils/format-price",
            Some("shop/utils/format-price"),
            "[Preview: GeneratePreview]",
            None,
        );
        assert_eq!(
            (a[0].file.as_deref(), a[0].line, a[0].col),
            (
                Some("shop/utils/format-price/format-price.docs.mdx"),
                Some(12),
                Some(2)
            )
        );
        // for a reader: the loader by its package, the module's file in the workspace at the line; no loader chain
        let text = map_text(&readable_module_errors(MDX_ERROR, &m), &m);
        assert!(
            text.contains(
                "message:   × Module build failed (from @teambit/mdx.modules.mdx-pre-loader):\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("\nfile: shop/utils/format-price/format-price.docs.mdx:12:2\n"),
            "{text}"
        );
        assert!(
            text.contains("╰─▶   × format-price.docs.mdx:12:2: Unexpected character"),
            "{text}"
        );
        assert!(
            !text.contains("moduleIdentifier")
                && !text.contains("moduleName")
                && !text.contains(".pnpm")
                && !text.contains("capsules"),
            "{text}"
        );
    }

    #[test]
    fn a_bundler_error_and_a_type_error_are_both_found() {
        let text = format!("{MDX_ERROR}\n/ws/comp1/index.ts(1,14): error TS2322: Type 'string' is not assignable to type 'number'.");
        let f = parse_any(&text);
        assert_eq!(f.len(), 2, "{f:?}");
        assert_eq!((f[0].line, f[0].col), (Some(12), Some(2)));
        assert_eq!(
            (f[1].file.as_deref(), f[1].line, f[1].code.as_deref()),
            (Some("/ws/comp1/index.ts"), Some(1), Some("TS2322"))
        );
    }

    #[test]
    fn a_relative_path_is_not_read_as_an_absolute_one() {
        let m = PathMap::new(Path::new("/ws")).capsule(
            Path::new("/cache/capsules/abc/ui.button"),
            "components/button",
        );
        // (it was `.index.js` and `..components/…`)
        assert_eq!(
            map_paths("failed (from ./node_modules/x/index.js):", &m, None),
            "failed (from ./node_modules/x/index.js):"
        );
        assert_eq!(
            map_text("moduleName: ../../cache/capsules/abc/ui.button/a.mdx", &m),
            "moduleName: components/button/a.mdx"
        );
        assert_eq!(map_text("see ./src/a.ts", &m), "see ./src/a.ts");
    }

    #[test]
    fn a_component_id_is_not_read_as_a_path() {
        let m = PathMap::new(Path::new("/ws"))
            .capsule(Path::new("/cache/capsules/abc/oven"), "packages/oven");
        let text = "not compiled: its dependency cocycles.slice/oven failed to compile, so there are no declarations to type-check it with";
        assert_eq!(map_paths(text, &m, None), text);
        assert_eq!(
            map_paths(
                "see bitdev.node/node-env@6.0.29 (/cache/capsules/abc/oven/x.ts:3:1)",
                &m,
                None
            ),
            "see bitdev.node/node-env@6.0.29 (packages/oven/x.ts:3:1)"
        );
    }

    /// A Windows path - backslashes or forward slashes after its drive - is mapped too: its drive's colon isn't the
    /// end of it, and a word with a scheme (`https://…`) still isn't one.
    #[test]
    fn a_windows_path_is_mapped_to_the_workspace() {
        let m =
            PathMap::new(Path::new("/ws")).capsule(Path::new("/cache/capsules/abc/comp2"), "comp2");
        let ts = r"C:\Users\me\AppData\Local\bitx\capsules\ee67\comp2\index.js(1,1): error TS2322: Type 'string' is not assignable to type 'number'.";
        assert_eq!(
            map_text(ts, &m),
            "comp2/index.js(1,1): error TS2322: Type 'string' is not assignable to type 'number'."
        );
        assert_eq!(
            map_text(
                "at (C:/Users/me/AppData/Local/bitx/capsules/ee67/comp2/a.ts:3:15)",
                &m
            ),
            "at (comp2/a.ts:3:15)"
        );
        assert_eq!(
            map_paths(r"from C:\elsewhere\x.js:", &m, None),
            "from x.js:"
        );
        assert_eq!(
            map_text("see https://bit.dev/x", &m),
            "see https://bit.dev/x"
        );
        // a frame's file URL (Node's ESM): its drive after a slash, an 8.3 name's `~` escaped
        let m = PathMap::new(Path::new("C:/Users/RUNNER~1/ws"));
        assert_eq!(
            m.to_workspace("file:///C:/Users/RUNNER%7E1/ws/comp1/comp1.spec.ts", None)
                .as_deref(),
            Some("comp1/comp1.spec.ts")
        );
        assert_eq!(m.to_workspace("file:///home/u/x%zz.ts", None), None);
    }

    #[test]
    fn maps_capsule_and_absolute_paths_to_the_workspace() {
        let ws = Path::new("/home/u/ws");
        let m = PathMap::new(ws).capsule(
            Path::new("/cache/capsules/abc/ui.button"),
            "components/button",
        );
        assert_eq!(
            m.to_workspace("/cache/capsules/abc/ui.button/index.ts", None)
                .as_deref(),
            Some("components/button/index.ts")
        );
        assert_eq!(
            m.to_workspace("/other/capsules/def/ui.button/src/a.ts", None)
                .as_deref(),
            Some("components/button/src/a.ts")
        );
        assert_eq!(
            m.to_workspace("ui.button/button.spec.tsx", None).as_deref(),
            Some("components/button/button.spec.tsx")
        );
        assert_eq!(
            m.to_workspace("/home/u/ws/comp1/index.ts", None).as_deref(),
            Some("comp1/index.ts")
        );
        assert_eq!(
            m.to_workspace("index.ts", Some("comp1")).as_deref(),
            Some("comp1/index.ts")
        );
        assert_eq!(
            m.to_workspace("comp1/index.ts", Some("comp1")).as_deref(),
            Some("comp1/index.ts")
        );
        // never a machine's path, nor a dependency's
        assert_eq!(m.to_workspace("/usr/lib/node/x.js", None), None);
        assert_eq!(
            m.to_workspace("/home/u/ws/node_modules/x/index.d.ts", None),
            None
        );
    }
}
