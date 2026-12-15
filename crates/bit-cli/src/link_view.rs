//! `bitx link`: the workspace components' packages in node_modules again (legacy `bit link`).

use std::time::Instant;

use anyhow::Result;
use bit_core::workspace::Workspace;
use serde_json::json;

use crate::pretty::Style;

/// `bitx link --rewire`: the components' relative imports of other workspace components replaced by their package
/// names (legacy's rewire row: each component with its files changed; nothing printed with `json`), before the link.
pub fn rewire(names: &[String], json: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let patterns: Vec<String> = names
        .iter()
        .flat_map(|n| n.split(','))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let changed = bit_core::rename::rewire_relative_imports(&ws, &patterns)?;
    if changed.is_empty() || json {
        return Ok(());
    }
    println!(" {} {}", st.green("✓"), st.bold("rewired"));
    for (id, files) in &changed {
        println!(
            "   {} {}",
            st.bold(&id.to_string()),
            st.dim(&files.join(", "))
        );
    }
    Ok(())
}

pub fn link(
    names: &[String],
    json: bool,
    target: Option<&str>,
    comp_summary: bool,
    peers: bool,
) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let started = Instant::now();
    let target = target
        .map(|t| std::env::current_dir().map(|d| d.join(t)))
        .transpose()?;
    if let Some(t) = &target {
        anyhow::ensure!(t.is_dir(), "{}: no such directory", t.display());
    }
    let patterns: Vec<String> = names
        .iter()
        .flat_map(|n| n.split(','))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    // Bit's core aspects the workspace links from Bit's runtime: `bitx link` is how they come before a build would
    // install it - installed now, or updated to Bit's release tree when it isn't (as `bitx install` does)
    let nm = ws.root.join("node_modules");
    if target.is_none() && bit_core::install::core_aspects_wanted(&nm) {
        if !json {
            crate::remote_cmds::runtime_for_workspace(&st, &ws);
        }
        // (BITX_RUNTIME=lazy, or --json: installed here, as `bitx link` always did)
        bit_core::ui::runtime::bit_core()?;
    }
    let r = bit_core::install::link(&ws, &patterns, target.as_deref())?;
    // the peers go with a link into another project only (legacy's includePeers with linkToDir)
    let peer_links = match (&target, peers) {
        (Some(t), true) => bit_core::install::link_peers(&ws, &patterns, t)?,
        _ => Vec::new(),
    };
    let shown = |p: &std::path::Path| {
        p.strip_prefix(&ws.root)
            .map(|r| format!("./{}", r.display()))
            .unwrap_or_else(|_| p.display().to_string())
    };
    if json {
        let out = json!({
            "componentsLinks": r.components.iter().map(|(id, pkg, at)| json!({ "componentId": id, "packageName": pkg, "path": at })).collect::<Vec<_>>(),
            "coreAspectsLinks": r.core_aspects.iter().map(|(pkg, to)| json!({ "packageName": pkg, "from": to })).collect::<Vec<_>>(),
            "peersLinks": peer_links.iter().map(|(pkg, from)| json!({ "packageName": pkg, "from": from })).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    let n = r.components.len();
    let core = if r.core_aspects.is_empty() {
        String::new()
    } else {
        format!(" and {} core aspects", r.core_aspects.len())
    };
    println!(
        " {} {}  {}",
        st.green("✓"),
        st.bold(&format!(
            "linked {n} component{}{core}",
            if n == 1 { "" } else { "s" }
        )),
        st.dim(&format!(
            "to {} · {} ms",
            target
                .as_ref()
                .map(|t| t.join("node_modules").display().to_string())
                .unwrap_or_else(|| "node_modules".into()),
            started.elapsed().as_millis()
        ))
    );
    if !comp_summary {
        let w = r
            .components
            .iter()
            .map(|(id, _, _)| id.len())
            .max()
            .unwrap_or(0);
        for (id, _, at) in &r.components {
            println!("   {id:<w$}  {}", st.dim(&format!("> {}", shown(at))));
        }
    }
    if !peer_links.is_empty() {
        let names: Vec<&str> = peer_links.iter().map(|(p, _)| p.as_str()).collect();
        println!("   {} {}", st.dim("peers:"), names.join(", "));
    }
    Ok(())
}
