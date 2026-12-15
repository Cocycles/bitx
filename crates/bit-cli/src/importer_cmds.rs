//! `bitx importer-check` (hidden, debug): bit.cloud's importer against the scope servers, exhaustively.

use anyhow::Result;

use bit_core::models::ComponentId;
use bit_core::workspace::Workspace;

use crate::pretty::Style;

pub fn importer_check(ids: &[String], lanes: &[String], jobs: usize) -> Result<()> {
    let st = Style::detect();
    // default: the workspace's exported components
    let ids: Vec<ComponentId> = if ids.is_empty() {
        let ws = Workspace::find(&std::env::current_dir()?)?;
        ws.bitmap()?
            .entries
            .iter()
            .filter(|e| !e.is_new() && !e.id().scope.is_empty())
            .map(|e| e.id())
            .collect()
    } else {
        ids.iter().map(|i| ComponentId::parse(i).0).collect()
    };
    let started = std::time::Instant::now();
    let prog = crate::progress_view::Progress::start("importer-check");
    let r = bit_core::importer_check::check(
        &bit_core::remote::Remote::with_importer(),
        &ids,
        lanes,
        jobs,
    );
    prog.finish();
    let r = r?;
    let ok =
        r.differences.is_empty() && r.importer_failures.is_empty() && r.inconsistent.is_empty();
    println!(
        " {} {}  {}",
        if ok { st.green("✓") } else { st.red("✗") },
        st.bold(&format!("{} objects compared", r.objects_compared)),
        st.dim(&format!(
            "{} components · {} versions · {} scopes · {} lanes ({} components) · {}",
            r.components,
            r.versions,
            r.scopes,
            r.lanes,
            r.lane_components,
            crate::progress_view::duration(started.elapsed())
        ))
    );
    println!(
        "   differences {}   importer failures {}   inconsistent versions {}",
        r.differences.len(),
        r.importer_failures.len(),
        r.inconsistent.len()
    );
    for (scope, what) in r.differences.iter().take(10) {
        println!("   {} {scope}: {what}", st.red("≠"));
    }
    for (scope, e) in r.importer_failures.iter().take(10) {
        println!("   {} {scope}: {e}", st.yellow("!"));
    }
    for i in r.inconsistent.iter().take(10) {
        println!("   {} {i}", st.yellow("~"));
    }
    if !ok {
        anyhow::bail!("the importer answered differently");
    }
    Ok(())
}
