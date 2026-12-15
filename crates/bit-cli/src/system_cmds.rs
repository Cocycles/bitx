//! `bitx globals` and `bitx clear-cache`.

use anyhow::{bail, Result};
use serde_json::{Map, Value};

use crate::pretty::Style;

pub fn globals(as_json: bool) -> Result<()> {
    let dirs = bit_core::globals::known_dirs();
    if as_json {
        let m: Map<String, Value> = dirs
            .iter()
            .map(|(k, p)| (k.to_string(), Value::String(p.display().to_string())))
            .collect();
        println!("{}", serde_json::to_string_pretty(&m)?);
        return Ok(());
    }
    let st = Style::detect();
    println!(
        " {} {}",
        st.bold("globals"),
        st.dim("· set BIT_GLOBALS_DIR to move Bit's global directory")
    );
    let width = dirs.iter().map(|(k, _)| k.len()).max().unwrap_or(10);
    for (k, p) in &dirs {
        println!("   {}  {}", st.green(&format!("{k:<width$}")), p.display());
    }
    Ok(())
}

pub fn clear_cache(remote: Option<&str>) -> Result<()> {
    if let Some(r) = remote {
        bail!("bitx doesn't clear a remote scope's memory cache (\"{r}\") yet");
    }
    let st = Style::detect();
    let r = bit_core::globals::clear_cache_here(&std::env::current_dir()?)?;
    if r.cleared.is_empty() && r.failed.is_empty() {
        println!(" {} {}", st.green("✓"), st.bold("no caches to clear"));
    }
    if !r.cleared.is_empty() {
        println!(" {} {}", st.green("✓"), st.bold("caches cleared"));
        for c in &r.cleared {
            println!("   {} {c}", st.dim("·"));
        }
    }
    if !r.failed.is_empty() {
        println!(" {} {}", st.red("✗"), st.bold("caches failed to clear"));
        for f in &r.failed {
            println!("   {} {f}", st.red("·"));
        }
        bail!("some caches couldn't be cleared");
    }
    Ok(())
}

/// `bitx store prune`: what ~/.bitx keeps that nothing uses (bit_core::install::prune), removed and reported.
pub fn store_prune(max_age_days: Option<u64>, dry_run: bool, as_json: bool) -> Result<()> {
    use bit_core::install::prune;
    let max_age = max_age_days
        .map(|d| std::time::Duration::from_secs(d * 24 * 60 * 60))
        .unwrap_or_else(prune::max_age_from_env);
    let r = prune::prune(&prune::PruneOptions {
        max_age,
        runtime_grace: std::time::Duration::ZERO,
        dry_run,
    })?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(());
    }
    let st = Style::detect();
    let size = bit_core::globals::human_bytes(r.bytes());
    if r.bytes() == 0 && r.store_entries + r.runtime_projects.len() + r.leftovers == 0 {
        println!(
            " {} {} {}",
            st.green("✓"),
            st.bold("nothing to prune"),
            st.dim(&format!("· {} store packages in use", r.store_kept))
        );
        return Ok(());
    }
    let verb = if dry_run {
        "would reclaim"
    } else {
        "reclaimed"
    };
    println!(
        " {} {} {}",
        st.green("✓"),
        st.bold(&format!("{verb} {size}")),
        st.dim(&format!("· {} store packages kept", r.store_kept))
    );
    if !r.runtime_projects.is_empty() {
        println!(
            "   {} earlier runtimes: {} ({})",
            st.dim("·"),
            r.runtime_projects.join(", "),
            bit_core::globals::human_bytes(r.runtime_bytes)
        );
    }
    if r.store_entries > 0 {
        println!(
            "   {} store packages unused for {} days: {} ({})",
            st.dim("·"),
            max_age.as_secs() / 86400,
            r.store_entries,
            bit_core::globals::human_bytes(r.store_bytes)
        );
    }
    if r.leftovers > 0 {
        println!(
            "   {} leftovers of interrupted downloads and installs: {} ({})",
            st.dim("·"),
            r.leftovers,
            bit_core::globals::human_bytes(r.leftover_bytes)
        );
    }
    Ok(())
}

/// `bitx store install-runtime`: what commands install into ~/.bitx on first use (Bit's runtime, the default preview,
/// the core templates, the prebuilt UI), installed now (bit_core::ui::runtime::install_ahead), and reported.
pub fn store_install_runtime(version: Option<&str>, as_json: bool) -> Result<()> {
    let pinned = bit_core::install::bit_runtime_version();
    if let Some(v) = version
        .map(|v| v.trim().trim_start_matches('v'))
        .filter(|v| *v != pinned)
    {
        bail!(
            "bitx {} runs on Bit {pinned}'s runtime only, not {v}: its core templates, default preview, prebuilt UI and Bit's release lockfile are pinned to {pinned}, and no command would use another version's runtime (the next install or pruning would remove it as an earlier generation)",
            env!("CARGO_PKG_VERSION")
        );
    }
    let started = std::time::Instant::now();
    let r = bit_core::ui::runtime::install_ahead()?;
    let took = started.elapsed();
    if as_json {
        println!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(());
    }
    let st = Style::detect();
    let head = if r.updated {
        format!("Bit {}'s runtime updated to the release's tree", r.version)
    } else if r.installed {
        format!("Bit {}'s runtime installed", r.version)
    } else {
        format!("Bit {}'s runtime is current, nothing to install", r.version)
    };
    let took = if took.as_secs() >= 60 {
        format!("{}m {}s", took.as_secs() / 60, took.as_secs() % 60)
    } else {
        format!("{:.1}s", took.as_secs_f64())
    };
    println!(
        " {} {} {}",
        st.green("✓"),
        st.bold(&head),
        st.dim(&format!(
            "· {} in {} · {took}",
            bit_core::globals::human_bytes(r.bytes),
            r.path.display()
        ))
    );
    if r.installed || r.updated {
        for p in &r.components {
            let state = if p.installed {
                st.green("installed")
            } else {
                st.dim("already there")
            };
            println!(
                "   {} {} {} {state}",
                st.dim("·"),
                p.what,
                st.dim(&format!("({})", p.package))
            );
        }
    }
    if let Some(why) = &r.deferred {
        println!("   {} Bit's runtime is outdated and wasn't updated now: in use by {why}. Run again once that ends.", st.yellow("!"));
    }
    Ok(())
}
