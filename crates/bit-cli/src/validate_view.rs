//! `bitx validate [pattern]` (legacy validator aspect): type checking, linting and testing in sequence over the same
//! components - the new and modified ones by default, every one with `--unmodified`, or the pattern's. Every check
//! runs unless `--fail-fast`; `--skip-tasks` leaves some out.
//!
//! Through the quality capability (docs/harmony-2.md): it selects and runs each check, the testers' output streamed;
//! this view prints. A read, no write lock.

use anyhow::{bail, Result};

use crate::pretty::Style;

use bitx_capabilities::build::VALIDATE_TASKS;

/// (the task's `--skip-tasks` name, its progress label), in the order they run
const CHECKS: [(&str, &str); 3] = [("check-types", "Type Checking"), ("lint", "Linting"), ("test", "Testing")];

pub struct Options<'a> {
    pub pattern: Option<&'a str>,
    pub all: bool,
    pub unmodified: bool,
    pub fail_fast: bool,
    pub continue_on_error: bool,
    pub skip_tasks: Option<&'a str>,
}

pub fn validate(o: Options) -> Result<()> {
    let st = Style::detect();
    let app = crate::cap_cmd::app()?;
    let quality = app.get::<bitx_capabilities::build::Quality>()?;
    let mut unmodified = o.unmodified;
    if o.all {
        unmodified = true;
        eprintln!("{}", st.yellow("--all is deprecated, use --unmodified instead"));
    }
    if o.continue_on_error {
        eprintln!("{}", st.yellow("--continue-on-error is deprecated and will be removed in a future version. This is now the default behavior."));
    }
    println!("\n{}\n", st.bold("Running validation checks..."));
    let started = std::time::Instant::now();
    let ids = quality.validate_select(o.pattern, unmodified)?;
    if ids.is_empty() {
        println!("{}", st.dim("No components found to validate"));
        return Ok(());
    }
    println!("Validating {} component(s)\n", ids.len());
    let skip: Vec<&str> = o.skip_tasks.map(|s| s.split(',').map(str::trim).filter(|t| !t.is_empty()).collect()).unwrap_or_default();
    let invalid: Vec<&str> = skip.iter().copied().filter(|t| !VALIDATE_TASKS.contains(t)).collect();
    if !invalid.is_empty() {
        bail!("unknown skip-tasks: {}. available tasks: {}", invalid.join(", "), VALIDATE_TASKS.join(", "));
    }
    let steps: Vec<(&str, &str)> = CHECKS.into_iter().filter(|(task, _)| !skip.contains(task)).collect();
    if steps.is_empty() {
        println!("\n{}\n", st.yellow("All validation tasks were skipped"));
        return Ok(());
    }
    let mut failed = false;
    for (i, (task, label)) in steps.iter().enumerate() {
        println!("{}", st.cyan(&format!("{}{}/{} {label}...", if i > 0 { "\n" } else { "" }, i + 1, steps.len())));
        // (an env that can't run its tests: said when the run reaches it, between the testers' output)
        let r = quality.validate_check(task, &ids, &mut |note| println!("{note}"), &harmony::Progress::silent())?;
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
    println!("\n {} {}\n", st.green("✓"), st.bold(&format!("All validation checks passed in {:.2} seconds", started.elapsed().as_secs_f32())));
    Ok(())
}
