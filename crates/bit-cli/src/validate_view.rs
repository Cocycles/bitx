//! `bitx validate [pattern]` (legacy validator aspect): type checking, linting and testing in sequence over the same
//! components - the new and modified ones by default, every one with `--unmodified`, or the pattern's. Every check
//! runs unless `--fail-fast`; `--skip-tasks` leaves some out.

use anyhow::{bail, Result};
use bit_core::models::ComponentId;
use bit_core::workspace::Workspace;

use crate::pretty::Style;

const VALID_TASKS: [&str; 3] = ["check-types", "lint", "test"];

type Check = fn(&Workspace, &[ComponentId]) -> Result<Step>;
/// (the task's `--skip-tasks` name, its progress label, the check), in the order they run
const CHECKS: [(&str, &str, Check); 3] = [
    ("check-types", "Type Checking", check_types),
    ("lint", "Linting", lint),
    ("test", "Testing", test),
];

pub struct Options<'a> {
    pub pattern: Option<&'a str>,
    pub all: bool,
    pub unmodified: bool,
    pub fail_fast: bool,
    pub continue_on_error: bool,
    pub skip_tasks: Option<&'a str>,
}

/// One check's outcome: whether it failed, and legacy's summary line.
struct Step {
    failed: bool,
    message: String,
}

pub fn validate(o: Options) -> Result<()> {
    let st = Style::detect();
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let mut unmodified = o.unmodified;
    if o.all {
        unmodified = true;
        eprintln!(
            "{}",
            st.yellow("--all is deprecated, use --unmodified instead")
        );
    }
    if o.continue_on_error {
        eprintln!("{}", st.yellow("--continue-on-error is deprecated and will be removed in a future version. This is now the default behavior."));
    }
    println!("\n{}\n", st.bold("Running validation checks..."));
    let started = std::time::Instant::now();
    let ids = bit_core::check_types::select(&ws, o.pattern, unmodified && o.pattern.is_none())?;
    if ids.is_empty() {
        println!("{}", st.dim("No components found to validate"));
        return Ok(());
    }
    println!("Validating {} component(s)\n", ids.len());
    let skip: Vec<&str> = o
        .skip_tasks
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let invalid: Vec<&str> = skip
        .iter()
        .copied()
        .filter(|t| !VALID_TASKS.contains(t))
        .collect();
    if !invalid.is_empty() {
        bail!(
            "unknown skip-tasks: {}. available tasks: {}",
            invalid.join(", "),
            VALID_TASKS.join(", ")
        );
    }
    let steps: Vec<(&str, Check)> = CHECKS
        .into_iter()
        .filter(|(task, _, _)| !skip.contains(task))
        .map(|(_, label, run)| (label, run))
        .collect();
    if steps.is_empty() {
        println!("\n{}\n", st.yellow("All validation tasks were skipped"));
        return Ok(());
    }
    let mut failed = false;
    for (i, (label, run)) in steps.iter().enumerate() {
        println!(
            "{}",
            st.cyan(&format!(
                "{}{}/{} {label}...",
                if i > 0 { "\n" } else { "" },
                i + 1,
                steps.len()
            ))
        );
        let r = run(&ws, &ids)?;
        println!("{}", r.message);
        failed |= r.failed;
        if r.failed && o.fail_fast {
            break;
        }
    }
    if failed {
        println!("\n{} Validation failed\n", st.red("✖"));
        bit_core::diag::exit(1);
    }
    println!(
        "\n {} {}\n",
        st.green("✓"),
        st.bold(&format!(
            "All validation checks passed in {:.2} seconds",
            started.elapsed().as_secs_f32()
        ))
    );
    Ok(())
}

fn check_types(ws: &Workspace, ids: &[ComponentId]) -> Result<Step> {
    // a type checker that can't run fails this check, not the command (legacy catches tsserver's errors)
    let r = match bit_core::check_types::check(ws, ids) {
        Ok(r) => r,
        Err(e) => {
            return Ok(Step {
                failed: true,
                message: format!("type checking failed: {e:#}"),
            })
        }
    };
    for d in &r.diagnostics {
        println!(
            "{}({},{}): {} TS{}: {}",
            d.file, d.line, d.col, d.category, d.code, d.text
        );
    }
    let mut files: Vec<&str> = r.diagnostics.iter().map(|d| d.file.as_str()).collect();
    files.dedup();
    Ok(Step {
        failed: !files.is_empty(),
        message: if files.is_empty() {
            "no type errors found".into()
        } else {
            format!("found errors in {} files", files.len())
        },
    })
}

fn lint(ws: &Workspace, ids: &[ComponentId]) -> Result<Step> {
    let r = bit_core::defender::run(
        ws,
        &bit_core::defender::Tool::Lint {
            fix: false,
            fix_types: None,
        },
        ids,
    )?;
    let (errors, warnings) = r
        .results
        .iter()
        .fold((0, 0), |a, c| (a.0 + c.errors, a.1 + c.warnings));
    let mut message: String = r
        .results
        .iter()
        .filter(|c| c.errors > 0)
        .map(|c| format!("{}\n{}\n\n", c.id, c.output.trim_end()))
        .collect();
    for (env, m) in &r.error_messages {
        message.push_str(&format!("linting failed ({env}): {m}\n\n"));
    }
    message.push_str(&if errors > 0 {
        format!("found {errors} error(s) and {warnings} warning(s)")
    } else if warnings > 0 {
        format!("found {warnings} warning(s), no errors")
    } else {
        "no linting issues found".into()
    });
    Ok(Step {
        failed: errors > 0 || !r.errors.is_empty(),
        message,
    })
}

fn test(ws: &Workspace, ids: &[ComponentId]) -> Result<Step> {
    let names: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
    let groups = bit_core::test_runner::plan(ws, &names, true)?;
    if groups
        .iter()
        .any(|g| matches!(g.runner, bit_core::test_runner::Runner::Jest { .. }))
    {
        bit_core::compile::compile(ws, &[], false)?;
    }
    let mut failed = false;
    for g in &groups {
        if let bit_core::test_runner::Runner::Unsupported(why) = &g.runner {
            println!("{}: not run ({why})", g.label);
            continue;
        }
        failed |= !bit_core::test_runner::run(ws, g, None)?;
    }
    Ok(Step {
        failed,
        message: if failed {
            "tests failed".into()
        } else {
            format!("all tests passed for {} component(s)", ids.len())
        },
    })
}
