//! Where bitx's blocks go in a provider's CI file (read without its blocks), by the file's own structure:
//!
//! - GitHub: `.github/workflows/bit.yml` is bitx's own file - one block, the whole workflow.
//! - GitLab: a top-level `bit` job; when the pipeline names its `stages:`, in the last one (the default `test` stage
//!   doesn't exist then).
//! - Azure: a `bit` job appended to the pipeline's `jobs:`, or a `bit` stage holding it appended to its `stages:`, or
//!   bitx's steps appended to its own `steps:` (a single-job pipeline: its checkout is the pipeline's, so bitx's
//!   steps fetch the history and the token themselves); a pipeline with none of them gets a `jobs:` block.
//! - Bitbucket: the `bitx-store` cache in `definitions.caches`, the anchored step in `definitions.steps`, and a
//!   `- step: *bitx-ci` in every pipeline of `pipelines.branches` and `pipelines.pull-requests`. A `'**'` pattern is
//!   added for the branches no pattern matches - or, when the pipeline has a `default:`, the step joins it instead
//!   (a `'**'` would take those pushes away from it).

use anyhow::{bail, Result};
use bit_core::program::BIT;

use super::managed::Insert;
use super::outline::{flow_scalars, Node, Outline};
use super::{yaml_quoted, Provider};

/// The rendered template parts a plan puts together.
pub struct Parts {
    pub provider: Provider,
    /// GitHub: the workflow; GitLab: the job; Azure: the header; Bitbucket: the anchored step
    pub main: String,
    /// Azure: the job's head (its steps follow); Bitbucket: the cache entry
    pub extra: String,
    /// Azure: the checkout, the prepare step (instead of the checkout), the steps after it
    pub checkout: String,
    pub prepare: String,
    pub steps: String,
}

/// The blocks for a file, and what the user should know about the file around them.
pub struct Plan {
    pub inserts: Vec<Insert>,
    pub warnings: Vec<String>,
}

/// `text` indented by `by` spaces (blank lines stay blank).
pub fn indent(text: &str, by: usize) -> String {
    let pad = " ".repeat(by);
    text.lines()
        .map(|l| {
            if l.is_empty() {
                "\n".to_string()
            } else {
                format!("{pad}{l}\n")
            }
        })
        .collect()
}

pub fn plan(o: &Outline, parts: &Parts) -> Result<Plan> {
    match parts.provider {
        Provider::GitHub => Ok(Plan {
            inserts: vec![Insert {
                at: 0,
                indent: 0,
                within: 0..=o.len(),
                content: parts.main.clone(),
            }],
            warnings: Vec::new(),
        }),
        Provider::GitLab => gitlab(o, parts),
        Provider::Azure => azure(o, parts),
        Provider::Bitbucket => bitbucket(o, parts),
    }
}

/// `content` as the last entry of `parent` (None: the file's top level).
fn append(o: &Outline, parent: Option<Node>, content: String, what: &str) -> Result<Insert> {
    let Some(n) = parent else {
        return Ok(Insert {
            at: o.len(),
            indent: 0,
            within: 0..=o.len(),
            content,
        });
    };
    let inline = o.inline_value(n);
    if !inline.is_empty() && !o.is_item(n) {
        bail!("{what} is written inline (`{}`): {BIT} ci init adds to a block-style one only - write it one entry per line and rerun", o.text(n.line).trim());
    }
    let kids = o.children(Some(n));
    let indent = kids.first().map(|k| k.col).unwrap_or(n.col + 2);
    let end = o.end(n);
    Ok(Insert {
        at: end,
        indent,
        within: n.line + 1..=end,
        content,
    })
}

/// `content` at the top level, before `n` and the comment lines right above it.
fn before(o: &Outline, n: Node, content: String) -> Insert {
    let mut at = n.line;
    while at > 0 && o.comment(at - 1) && o.indent(at - 1) == 0 {
        at -= 1;
    }
    Insert {
        at,
        indent: 0,
        within: 0..=o.len(),
        content,
    }
}

/// The items of a list that are a mapping with `key: value` (`- job: bit`).
fn has_named(o: &Outline, list: Node, key: &str, value: &str) -> bool {
    o.children(Some(list))
        .into_iter()
        .filter(|i| o.is_item(*i))
        .any(|i| {
            o.child(Some(i), key)
                .is_some_and(|k| o.inline_value(k).trim_matches(['\'', '"']) == value)
        })
}

fn gitlab(o: &Outline, parts: &Parts) -> Result<Plan> {
    if o.child(None, "bit").is_some() {
        bail!(".gitlab-ci.yml already has a job named `bit`, outside bitx's block: rename it (or, if it's a Bit job, rerun with --migrate)");
    }
    let mut job = parts.main.clone();
    if let Some(stages) = o.child(None, "stages") {
        let mut names = flow_scalars(&o.inline_value(stages));
        names.extend(
            o.children(Some(stages))
                .into_iter()
                .filter(|i| o.is_item(*i))
                .map(|i| o.item_scalar(i)),
        );
        if let Some(last) = names.last() {
            job = job.replacen(
                "\nbit:\n",
                &format!("\nbit:\n  stage: {}\n", yaml_quoted(last)),
                1,
            );
        }
    }
    let mut warnings = Vec::new();
    let mr = o
        .child(None, "workflow")
        .is_some_and(|w| (w.line..o.end(w)).any(|i| o.text(i).contains("merge_request_event")));
    if !mr && o.child(None, "workflow").is_some() {
        warnings.push("the pipeline's `workflow: rules` don't run merge request pipelines (`$CI_PIPELINE_SOURCE == \"merge_request_event\"`): without them a merge request gets no change request".into());
    }
    Ok(Plan {
        inserts: vec![append(o, None, job, "the pipeline")?],
        warnings,
    })
}

fn azure(o: &Outline, parts: &Parts) -> Result<Plan> {
    let job = format!(
        "{}{}",
        parts.extra,
        indent(&format!("{}{}", parts.checkout, parts.steps), 4)
    );
    let header = &parts.main;
    if let Some(stages) = o.child(None, "stages") {
        if has_named(o, stages, "stage", "bit") {
            bail!("azure-pipelines.yml already has a stage named `bit`, outside bitx's block: rename it (or, if it's a Bit stage, rerun with --migrate)");
        }
        let stage = format!(
            "{header}- stage: bit\n  displayName: Bit\n  jobs:\n{}",
            indent(&job, 4)
        );
        return Ok(Plan {
            inserts: vec![append(o, Some(stages), stage, "the pipeline's `stages:`")?],
            warnings: Vec::new(),
        });
    }
    if let Some(jobs) = o.child(None, "jobs") {
        if has_named(o, jobs, "job", "bit") {
            bail!("azure-pipelines.yml already has a job named `bit`, outside bitx's block: rename it (or, if it's a Bit job, rerun with --migrate)");
        }
        return Ok(Plan {
            inserts: vec![append(
                o,
                Some(jobs),
                format!("{header}{job}"),
                "the pipeline's `jobs:`",
            )?],
            warnings: Vec::new(),
        });
    }
    if let Some(steps) = o.child(None, "steps") {
        let warning = "bitx's steps were added after the pipeline's own `steps:` - they run on its pool, after its other steps (a failing step before them skips them)".to_string();
        return Ok(Plan {
            inserts: vec![append(
                o,
                Some(steps),
                format!("{header}{}{}", parts.prepare, parts.steps),
                "the pipeline's `steps:`",
            )?],
            warnings: vec![warning],
        });
    }
    if o.child(None, "extends").is_some() {
        bail!("azure-pipelines.yml extends a template: {BIT} ci init can't add a job to it - add bitx's job to the template, or give the pipeline its own `jobs:`");
    }
    Ok(Plan {
        inserts: vec![append(
            o,
            None,
            format!("{header}jobs:\n{}", indent(&job, 2)),
            "the pipeline",
        )?],
        warnings: Vec::new(),
    })
}

fn bitbucket(o: &Outline, parts: &Parts) -> Result<Plan> {
    const STEP: &str = "- step: *bitx-ci\n";
    let (cache, step_def) = (&parts.extra, &parts.main);
    let defs = o.child(None, "definitions");
    let pipes = o.child(None, "pipelines");
    let mut inserts = Vec::new();
    let mut warnings = Vec::new();
    match defs {
        Some(d) if pipes.is_some_and(|p| p.line < d.line) => {
            bail!("bitbucket-pipelines.yml has `definitions:` after `pipelines:`: move it above, so bitx's step is defined before the pipelines use it, and rerun")
        }
        Some(d) => {
            match o.child(Some(d), "caches") {
                Some(c) => inserts.push(append(o, Some(c), cache.clone(), "definitions.caches")?),
                None => inserts.push(append(
                    o,
                    Some(d),
                    format!("caches:\n{}", indent(cache, 2)),
                    "definitions",
                )?),
            }
            match o.child(Some(d), "steps") {
                Some(s) => inserts.push(append(o, Some(s), step_def.clone(), "definitions.steps")?),
                None => inserts.push(append(
                    o,
                    Some(d),
                    format!("steps:\n{}", indent(step_def, 2)),
                    "definitions",
                )?),
            }
        }
        None => {
            let content = format!(
                "definitions:\n  caches:\n{}  steps:\n{}",
                indent(cache, 4),
                indent(step_def, 4)
            );
            inserts.push(match pipes {
                Some(p) => before(o, p, content),
                None => append(o, None, content, "the pipeline")?,
            });
        }
    }
    let Some(p) = pipes else {
        inserts.push(append(o, None, format!("pipelines:\n  branches:\n    '**':\n      {STEP}  pull-requests:\n    '**':\n      {STEP}"), "the pipeline")?);
        return Ok(Plan { inserts, warnings });
    };
    let default = o.child(Some(p), "default");
    if let Some(d) = default {
        inserts.push(append(o, Some(d), STEP.into(), "pipelines.default")?);
    }
    for (section, fallback) in [("branches", default.is_none()), ("pull-requests", true)] {
        let Some(s) = o.child(Some(p), section) else {
            if fallback {
                inserts.push(append(
                    o,
                    Some(p),
                    format!("{section}:\n  '**':\n    {STEP}"),
                    "pipelines",
                )?);
            }
            continue;
        };
        let mut catch_all = false;
        for pattern in o.children(Some(s)) {
            let name = o.key(pattern).unwrap_or_default();
            catch_all |= name == "**";
            if o.children(Some(pattern))
                .first()
                .is_some_and(|i| o.is_item(*i))
            {
                inserts.push(append(o, Some(pattern), STEP.into(), "a pipeline")?);
            } else {
                warnings.push(format!("pipelines.{section}.{name} isn't a list of steps: bitx's step wasn't added to it"));
            }
        }
        if fallback && !catch_all {
            inserts.push(append(
                o,
                Some(s),
                format!("'**':\n  {STEP}"),
                &format!("pipelines.{section}"),
            )?);
        }
    }
    Ok(Plan { inserts, warnings })
}
