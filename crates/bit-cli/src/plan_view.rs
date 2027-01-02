//! What `switch` and `checkout` do to each component (bit-core's `local_changes`): the plan (`--dry-run`, and after
//! the operation), the safety stash line, and a refusal as a JSON error for `--json`.

use bit_core::local_changes::{counts_line, versions_line, ComponentPlan, SafetyStash};
use serde_json::{json, Value};

use crate::pretty::Style;

/// The plan's lines: one per component worth one (unsnapped changes, conflicts, removals, going back to an older
/// version), every moved one with `verbose`; the rest counted (`count_rest`).
pub fn print_plan(st: &Style, plan: &[ComponentPlan], verbose: bool, count_rest: bool) {
    let (shown, rest): (Vec<&ComponentPlan>, Vec<&ComponentPlan>) = plan.iter().partition(|c| verbose || c.is_notable());
    for c in &shown {
        let mark = if !c.conflicts.is_empty() || c.component_removed { st.yellow("!") } else if c.older { st.yellow("↶") } else { st.magenta("↻") };
        let versions = versions_line(c).replace("⚠ older", &st.yellow("⚠ older"));
        println!("   {mark} {}  {}", c.id, st.dim(&versions));
        let counts = counts_line(c);
        if !counts.is_empty() {
            println!("       {}", st.dim(&counts));
        }
    }
    if count_rest && !rest.is_empty() {
        let files: usize = rest.iter().map(|c| c.changed.len() + c.removed.len()).sum();
        println!("   {} {} other component{} move{} ({} file{})", st.dim("·"), rest.len(), if rest.len() == 1 { "" } else { "s" }, if rest.len() == 1 { "s" } else { "" }, files, if files == 1 { "" } else { "s" });
    }
}

/// `saved your 15 changed files as stash-3 (bitx stash load stash-3 restores them)`.
pub fn print_safety_stash(st: &Style, s: &Option<SafetyStash>) {
    if let Some(s) = s {
        println!(
            "   {} saved your {} changed file{} as {} {}",
            st.cyan("⤓"),
            s.files,
            if s.files == 1 { "" } else { "s" },
            st.bold(&s.id),
            st.dim(&format!("({} stash load {} restores them)", bit_core::program::name(), s.id))
        );
    }
}

/// An error with a reason (`local-changes-conflict`...) as the JSON the API returns (`{"error": {code, message,
/// reason, details}}`), printed on stdout, then the process exits with the code's exit code. Other errors return.
pub fn exit_json_if_reasoned(e: &anyhow::Error) {
    let Some(c) = bit_core::error::reasoned(e) else { return };
    let code = match c.code {
        bit_core::error::Code::InvalidInput => "invalid_input",
        bit_core::error::Code::NotFound => "not_found",
        bit_core::error::Code::Conflict => "conflict",
        bit_core::error::Code::PreconditionFailed => "precondition_failed",
        bit_core::error::Code::PermissionDenied => "permission_denied",
    };
    let out = json!({ "error": { "code": code, "message": c.message, "reason": c.reason, "details": c.details } });
    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    let exit = if c.code == bit_core::error::Code::InvalidInput { 2 } else { 1 };
    bit_core::diag::end(exit, Some(e));
    std::process::exit(exit);
}

/// The plan as JSON (the safety stash, a dry run's refusal).
pub fn plan_json(r: &bit_core::checkout::CheckoutReport) -> Value {
    json!({
        "dryRun": r.dry_run,
        "plan": r.plan,
        "safetyStash": r.safety_stash,
        "refusal": r.refusal,
    })
}
