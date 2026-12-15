//! A failed Ripple CI job's errors as `ci --wait` shows them: each failed component's errors per failed task - the
//! extraction `bitx ripple errors` has ([`FailedContainer::task_errors`]) - bounded per component and overall, with
//! where the whole log is. The same errors go to the job log, the CI's annotations and the pull request's comment.
//!
//! A log that couldn't be fetched (the request failed, timed out or came back empty: `container_log` never fails)
//! is said, and the report stays what it was without it: the components, their failed tasks and the job's link.

use bit_core::ci_format::{Annotation, Level};
use bit_core::ripple::{self, FailedContainer};
use serde_json::{json, Value};

use crate::impact_markdown as imd;

/// How much of the errors a report shows: lines per component, lines overall (past it, the failed components are
/// listed only) and characters per line.
#[derive(Clone, Copy, Debug)]
pub(super) struct Caps {
    pub per_component: usize,
    pub total: usize,
    pub line_chars: usize,
}

/// The job log's.
pub(super) const JOB_LOG: Caps = Caps {
    per_component: 25,
    total: 150,
    line_chars: 400,
};
/// The pull request comment's, the check run's and the job summary's (GitHub cuts a comment at 65536 characters).
pub(super) const COMMENT: Caps = Caps {
    per_component: 20,
    total: 100,
    line_chars: 300,
};

/// Why a failed component shows no error: its log couldn't be fetched.
pub(super) const NO_LOG: &str =
    "the build log isn't available (it couldn't be fetched): see the full log";

/// One failed component's (container's) errors, capped.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Failure {
    pub ids: Vec<String>,
    /// its failed tasks, as Ripple CI names them (else as its log does)
    pub tasks: Vec<String>,
    /// the lines shown per failed task (None: the log names no task)
    pub groups: Vec<(Option<String>, Vec<String>)>,
    /// the lines left out by the caps
    pub hidden: usize,
    /// why no error is shown: no log, or a log without an error in it
    pub note: Option<String>,
}

/// A job's failed components and their errors.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Errors {
    pub failures: Vec<Failure>,
    /// the failed components past the overall cap: named, their errors left to the full log
    pub omitted: Vec<String>,
    /// the job's page, where the whole log is
    pub url: Option<String>,
}

impl Errors {
    pub fn is_empty(&self) -> bool {
        self.failures.is_empty() && self.omitted.is_empty()
    }
}

fn clip(line: &str, chars: usize) -> String {
    match line.char_indices().nth(chars) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line.to_string(),
    }
}

/// The errors of `failed`, each component's failed tasks from `failed_tasks` (Ripple CI's build summary), within
/// `caps`. Secrets of the environment are masked.
pub(super) fn collect(
    failed: &[FailedContainer],
    failed_tasks: &[(String, Vec<String>)],
    url: Option<&str>,
    caps: &Caps,
) -> Errors {
    let mut out = Errors {
        failures: Vec::new(),
        omitted: Vec::new(),
        url: url.map(String::from),
    };
    let mut left = caps.total;
    for f in failed {
        if left == 0 {
            out.omitted.extend(f.component_ids.iter().cloned());
            continue;
        }
        let summary_tasks = f
            .component_ids
            .iter()
            .find_map(|c| {
                failed_tasks
                    .iter()
                    .find(|(id, _)| {
                        ripple::strip_component_version(id) == ripple::strip_component_version(c)
                    })
                    .map(|(_, t)| t.clone())
            })
            .filter(|t| !t.is_empty());
        let mut failure = Failure {
            ids: f.component_ids.clone(),
            tasks: summary_tasks.clone().unwrap_or_default(),
            groups: Vec::new(),
            hidden: 0,
            note: None,
        };
        if f.log.is_none() {
            failure.note = Some(NO_LOG.into());
            left -= 1;
        } else if let Some(u) = f.uncaptured_failure() {
            let last = if u.last_step.is_empty() {
                String::new()
            } else {
                format!(
                    " Last logged: {}",
                    clip(&super::report::redact_log(&u.last_step), caps.line_chars)
                )
            };
            failure.note = Some(format!("{}{last}", u.reason()));
            left -= 1;
        } else {
            let mut budget = caps.per_component.min(left);
            for g in f.task_errors() {
                let shown: Vec<String> = g
                    .lines
                    .iter()
                    .take(budget)
                    .map(|l| clip(&super::report::redact_log(l), caps.line_chars))
                    .collect();
                budget -= shown.len();
                left -= shown.len();
                failure.hidden += g.lines.len() - shown.len();
                // (a task past the budget still shows its name: what failed is never cut)
                failure.groups.push((g.task, shown));
            }
            if summary_tasks.is_none() {
                failure.tasks = failure
                    .groups
                    .iter()
                    .filter_map(|(t, _)| t.clone())
                    .collect();
            }
        }
        out.failures.push(failure);
    }
    out
}

impl Failure {
    /// `ci-scope/comp1 · TypeScript`
    /// `code`: markdown (the ids in code spans, the task names escaped: they come from the log)
    fn title(&self, code: bool) -> String {
        let ids = self
            .ids
            .iter()
            .map(|c| if code { imd::code(c) } else { c.clone() })
            .collect::<Vec<_>>()
            .join(", ");
        let what = if !self.tasks.is_empty() {
            let tasks = self.tasks.join(", ");
            if code {
                imd::text(&tasks)
            } else {
                tasks
            }
        } else if self.note.as_deref() == Some(NO_LOG) {
            "no error log".into()
        } else {
            "error log".into()
        };
        format!("{ids} · {what}")
    }

    fn more(&self) -> Option<String> {
        (self.hidden > 0).then(|| {
            format!(
                "… {} more line{}",
                self.hidden,
                if self.hidden == 1 { "" } else { "s" }
            )
        })
    }
}

fn omitted_line(ids: &[String]) -> String {
    format!(
        "… {} more failed component{}: {}",
        ids.len(),
        if ids.len() == 1 { "" } else { "s" },
        ids.join(", ")
    )
}

/// What a job-log line is, for its color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Component,
    Task,
    Error,
    Note,
}

/// The job log's lines (indented, without color).
pub(super) fn log_lines(e: &Errors) -> Vec<(Kind, String)> {
    let mut out = Vec::new();
    for f in &e.failures {
        out.push((Kind::Component, format!("✖ {}", f.title(false))));
        for (task, lines) in &f.groups {
            let pad = if let Some(t) = task {
                out.push((Kind::Task, format!("  {t}")));
                "    "
            } else {
                "  "
            };
            out.extend(lines.iter().map(|l| (Kind::Error, format!("{pad}{l}"))));
        }
        if let Some(m) = f.more() {
            out.push((Kind::Note, format!("  {m}")));
        }
        if let Some(n) = &f.note {
            out.push((Kind::Note, format!("  {n}")));
        }
    }
    if !e.omitted.is_empty() {
        out.push((Kind::Note, omitted_line(&e.omitted)));
    }
    if let (Some(u), false) = (&e.url, e.is_empty()) {
        out.push((Kind::Note, format!("full log: {u}")));
    }
    out
}

/// The job log's lines as printed: on GitHub between `::stop-commands::<token>` and `::<token>::`, so a line of the
/// build log can't run a workflow command; Azure's `##vso[` and TeamCity's `##teamcity[` service messages anywhere
/// in a line are broken up, whatever the CI.
pub(super) fn guarded(lines: Vec<String>, github_token: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = lines
        .into_iter()
        .map(|l| {
            l.replace("##vso[", "##vso [")
                .replace("##teamcity[", "##teamcity [")
        })
        .collect();
    if let Some(t) = github_token {
        out.insert(0, format!("::stop-commands::{t}"));
        out.push(format!("::{t}::"));
    }
    out
}

/// A token for `::stop-commands::` no log can guess (the std hasher's per-process random keys).
pub(super) fn stop_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.write_u32(std::process::id());
    format!("bitx-{:016x}", h.finish())
}

/// The pull request's: each failed component folded, its errors per failed task, where the whole log is.
pub(super) fn markdown(e: &Errors) -> String {
    let full = e
        .url
        .as_deref()
        .map(|u| format!("\nThe full log: [the Ripple CI job]({u})\n"))
        .unwrap_or_default();
    let mut md = String::new();
    for f in &e.failures {
        let mut body = String::new();
        for (task, lines) in &f.groups {
            if let Some(t) = task {
                body.push_str(&format!("{}\n\n", imd::code(t)));
            }
            if !lines.is_empty() {
                body.push_str(&imd::fenced("", &lines.join("\n")));
            }
        }
        if let Some(m) = f.more() {
            body.push_str(&format!("{m}\n"));
        }
        if let Some(n) = &f.note {
            body.push_str(&format!("{}\n", imd::text(n)));
        }
        if body.is_empty() {
            body.push_str("No error output.\n");
        }
        md.push_str(&format!(
            "<details><summary>❌ {}</summary>\n\n{body}{full}\n</details>\n\n",
            f.title(true)
        ));
    }
    if !e.omitted.is_empty() {
        let ids: Vec<String> = e.omitted.iter().map(|c| imd::code(c)).collect();
        let link = e
            .url
            .as_deref()
            .map(|u| format!(": their errors are in [the Ripple CI job]({u})"))
            .unwrap_or_default();
        md.push_str(&format!("{}{link}\n\n", omitted_line(&ids)));
    }
    md
}

/// One annotation per failed component, with its errors (the CI shows its first lines) - the ones with a file and
/// line are annotated on their line besides ([`super::annotate::ripple_annotations`]).
pub(super) fn annotations(e: &Errors) -> Vec<Annotation> {
    let full = e.url.as_deref().map(|u| format!("full log: {u}"));
    let mut out: Vec<Annotation> = e
        .failures
        .iter()
        .map(|f| {
            let mut lines = Vec::new();
            for (task, ls) in &f.groups {
                if let Some(t) = task.as_ref().filter(|_| f.groups.len() > 1) {
                    lines.push(format!("[{t}]"));
                }
                lines.extend(ls.iter().cloned());
            }
            lines.extend(f.more());
            lines.extend(f.note.clone());
            lines.extend(full.clone());
            Annotation {
                level: Level::Error,
                file: None,
                line: None,
                col: None,
                code: None,
                title: format!("Ripple CI · {}", f.title(false)),
                message: lines.join("\n"),
            }
        })
        .collect();
    if !e.omitted.is_empty() {
        let message = [Some(omitted_line(&e.omitted)), full]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n");
        out.push(Annotation {
            level: Level::Error,
            file: None,
            line: None,
            col: None,
            code: None,
            title: "Ripple CI · more failed components".into(),
            message,
        });
    }
    out
}

pub(super) fn to_json(e: &Errors) -> Value {
    let mut v: Vec<Value> = e
        .failures
        .iter()
        .map(|f| {
            let tasks: Vec<Value> = f.groups.iter().map(|(t, l)| json!({ "task": t, "lines": l })).collect();
            json!({ "ids": f.ids, "tasks": f.tasks, "errors": tasks, "moreLines": f.hidden, "note": f.note })
        })
        .collect();
    v.extend(e.omitted.iter().map(|id| json!({ "ids": [id], "tasks": [], "errors": [], "moreLines": 0, "note": "past the report's limit: see the full log" })));
    Value::Array(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(ids: &[&str], log: Option<Vec<String>>) -> FailedContainer {
        FailedContainer {
            container_name: format!("{}-c", ids[0]),
            component_ids: ids.iter().map(|s| s.to_string()).collect(),
            log,
        }
    }

    fn ts_log(n: usize) -> Vec<String> {
        let mut log = vec![
            "installing".to_string(),
            "The following errors were found while running the build pipeline".into(),
            "Failed task 1: \"compiler:TypescriptCompile\"".into(),
        ];
        log.extend((0..n).map(|i| format!("a.tsx({},1): error TS2322: bad {i}", i + 1)));
        log.push("Failed task 2: \"tester:JestTest\"".into());
        log.push("  ● a › renders".into());
        log.push(format!("Found {} errors in 1 components", n + 1));
        log
    }

    const URL: &str = "https://bit.cloud/s/~lane/l/~ripple-ci/job/j-1";

    #[test]
    fn errors_are_shown_per_failed_task_with_the_full_log() {
        let tasks = vec![(
            "s/a@1".to_string(),
            vec!["TypeScript".to_string(), "JestTest".to_string()],
        )];
        let e = collect(
            &[container(&["s/a@1"], Some(ts_log(2)))],
            &tasks,
            Some(URL),
            &JOB_LOG,
        );
        assert!(e.omitted.is_empty());
        let f = &e.failures[0];
        assert_eq!(f.tasks, vec!["TypeScript", "JestTest"]);
        assert_eq!(f.groups.len(), 2);
        let text: Vec<String> = log_lines(&e).into_iter().map(|(_, l)| l).collect();
        assert_eq!(
            text,
            vec![
                "✖ s/a@1 · TypeScript, JestTest",
                "  compiler:TypescriptCompile",
                "    a.tsx(1,1): error TS2322: bad 0",
                "    a.tsx(2,1): error TS2322: bad 1",
                "  tester:JestTest",
                "      ● a › renders",
                &format!("full log: {URL}"),
            ]
        );
        let md = markdown(&e);
        assert!(md.starts_with("<details><summary>❌ `s/a@1` · TypeScript, JestTest</summary>\n\n`compiler:TypescriptCompile`\n\n```\na.tsx(1,1)"), "{md}");
        assert!(
            md.contains("`tester:JestTest`\n\n```\n  ● a › renders\n```")
                && md.contains(&format!("The full log: [the Ripple CI job]({URL})"))
                && md.trim_end().ends_with("</details>"),
            "{md}"
        );
        let a = annotations(&e);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].title, "Ripple CI · s/a@1 · TypeScript, JestTest");
        assert!(
            a[0].message
                .starts_with("[compiler:TypescriptCompile]\na.tsx(1,1)")
                && a[0].message.ends_with(&format!("full log: {URL}")),
            "{}",
            a[0].message
        );
        assert_eq!(to_json(&e)[0]["errors"][1]["task"], "tester:JestTest");
    }

    #[test]
    fn a_component_and_the_whole_report_are_capped() {
        let caps = Caps {
            per_component: 5,
            total: 8,
            line_chars: 20,
        };
        let failed = [
            container(&["s/a"], Some(ts_log(10))),
            container(&["s/b"], Some(ts_log(10))),
            container(&["s/c"], Some(ts_log(10))),
            container(&["s/d"], Some(ts_log(1))),
        ];
        let e = collect(&failed, &[], Some(URL), &caps);
        // a: 5 of its 11 lines; b: the 3 left of the overall 8; c and d: named only
        assert_eq!(e.failures.len(), 2);
        assert_eq!(
            e.failures[0]
                .groups
                .iter()
                .map(|(_, l)| l.len())
                .sum::<usize>(),
            5
        );
        assert_eq!(e.failures[0].hidden, 6);
        assert_eq!(
            e.failures[0].tasks,
            vec!["compiler:TypescriptCompile", "tester:JestTest"],
            "the log's task names without Ripple CI's"
        );
        assert_eq!(
            e.failures[0].groups[1],
            (Some("tester:JestTest".into()), vec![]),
            "a task past the cap is still named"
        );
        assert_eq!(
            e.failures[1]
                .groups
                .iter()
                .map(|(_, l)| l.len())
                .sum::<usize>(),
            3
        );
        assert_eq!(e.omitted, vec!["s/c", "s/d"]);
        assert!(
            e.failures[0].groups[0]
                .1
                .iter()
                .all(|l| l.chars().count() <= 21),
            "{:?}",
            e.failures[0].groups[0].1
        );
        let text: Vec<String> = log_lines(&e).into_iter().map(|(_, l)| l).collect();
        assert!(
            text.contains(&"  … 6 more lines".to_string())
                && text.contains(&"… 2 more failed components: s/c, s/d".to_string()),
            "{text:?}"
        );
        assert_eq!(text.last().unwrap(), &format!("full log: {URL}"));
        let md = markdown(&e);
        assert!(md.contains("… 6 more lines") && md.contains(&format!("… 2 more failed components: `s/c`, `s/d`: their errors are in [the Ripple CI job]({URL})")), "{md}");
        assert_eq!(annotations(&e).len(), 3);
        assert_eq!(to_json(&e).as_array().unwrap().len(), 4);
    }

    #[test]
    fn a_log_that_couldnt_be_fetched_is_said() {
        let tasks = vec![("s/a".to_string(), vec!["TypeScript".to_string()])];
        let e = collect(&[container(&["s/a"], None)], &tasks, Some(URL), &COMMENT);
        let text: Vec<String> = log_lines(&e).into_iter().map(|(_, l)| l).collect();
        assert_eq!(
            text,
            vec![
                "✖ s/a · TypeScript".to_string(),
                format!("  {NO_LOG}"),
                format!("full log: {URL}")
            ]
        );
        assert!(
            markdown(&e).contains("the build log isn't available"),
            "{}",
            markdown(&e)
        );
        // without its tasks either: still the component and the link
        let e = collect(&[container(&["s/a"], None)], &[], None, &COMMENT);
        assert!(
            markdown(&e).starts_with("<details><summary>❌ `s/a` · no error log</summary>"),
            "{}",
            markdown(&e)
        );
        // a log without an error: why, not a tail that reads like a passing build
        let e = collect(
            &[container(
                &["s/a"],
                Some(vec!["  - (6/11) [Application: build_application]".into()]),
            )],
            &[],
            Some(URL),
            &COMMENT,
        );
        assert!(
            e.failures[0]
                .note
                .as_deref()
                .unwrap()
                .contains("Last logged: - (6/11) [Application: build_application]"),
            "{e:?}"
        );
    }

    #[test]
    fn a_log_cant_run_ci_commands() {
        let lines = vec![
            "::error::injected".to_string(),
            "x ##vso[task.setvariable variable=a]b".into(),
            "##teamcity[buildStatus status='SUCCESS']".into(),
        ];
        let out = guarded(lines.clone(), Some("bitx-0123"));
        assert_eq!(out.first().unwrap(), "::stop-commands::bitx-0123");
        assert_eq!(out.last().unwrap(), "::bitx-0123::");
        assert_eq!(out[1], "::error::injected");
        assert!(
            out.iter()
                .all(|l| !l.contains("##vso[") && !l.contains("##teamcity[")),
            "{out:?}"
        );
        assert_eq!(guarded(lines, None).len(), 3);
        assert_ne!(stop_token(), stop_token());
    }

    #[test]
    fn task_names_from_the_log_are_escaped_in_the_summary() {
        let f = Failure {
            ids: vec!["s/a".into()],
            tasks: vec!["<img src=x> *bold*".into()],
            groups: vec![],
            hidden: 0,
            note: None,
        };
        let md = markdown(&Errors {
            failures: vec![f],
            omitted: vec![],
            url: None,
        });
        assert!(!md.contains("<img") && !md.contains(" *bold*"), "{md}");
    }

    #[test]
    fn no_failures_show_nothing() {
        let e = collect(&[], &[], Some(URL), &JOB_LOG);
        assert!(
            e.is_empty()
                && log_lines(&e).is_empty()
                && markdown(&e).is_empty()
                && annotations(&e).is_empty()
        );
    }
}
