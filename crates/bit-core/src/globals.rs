//! `bitx globals` and `bitx clear-cache`: where Bit and bitx keep their global data, and the caches that can be
//! dropped when something looks stale (legacy: global-config's getKnownGlobalDirs, clear-cache's CacheClearer).

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::remote::GlobalConfig;
use crate::workspace::Workspace;

/// (label, path), legacy's directories first (its labels), then bitx's own
pub fn known_dirs() -> Vec<(&'static str, PathBuf)> {
    // the global config is bitx's own (GlobalConfig::dir); the log, global scope and capsules are legacy's
    let root = GlobalConfig::dir();
    let legacy = GlobalConfig::legacy_dir();
    let capsules = GlobalConfig::load()
        .get("global_capsules_base_dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| legacy.join("capsules"));
    let bitx = crate::platform::bitx_dir();
    let store = crate::platform::store_dir();
    vec![
        ("Global Dir", root.clone()),
        ("Log file", legacy.join("logs").join("debug.log")),
        ("Global Scope Dir", legacy.join("scope")),
        ("Config Dir", root.join("config")),
        ("Capsules Dir", capsules),
        ("bitx Dir", bitx.clone()),
        ("bitx Log file", bitx.join("logs").join("bitx.log")),
        ("bitx Package Store", store.clone()),
        (
            "bitx Virtual Store",
            crate::install::global_virtual_store_root().unwrap_or_else(|| store.join("virtual")),
        ),
        ("bitx Runtimes", bitx.join("runtime")),
    ]
}

#[derive(Debug, Default)]
pub struct ClearReport {
    pub cleared: Vec<String>,
    pub failed: Vec<String>,
}

/// The caches a stale-data problem can come from - none of them data: the workspace's filesystem cache (legacy's
/// components cache, bitx's status cache), the compile cache and the install fingerprint (the next compile and
/// install redo everything), the build tasks' cached results (`task_cache`: preview bundles, lint results), and the
/// cached scope URLs. The scope index stays: bitx reads it as the scope's list
/// of components, it isn't rebuilt from the objects.
pub fn clear_cache(ws: Option<&Workspace>) -> ClearReport {
    let mut r = ClearReport::default();
    let mut remove = |label: &str, path: &Path| {
        let res = if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        match res {
            Ok(()) => r.cleared.push(label.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => r.failed.push(format!("{label} ({e})")),
        }
    };
    if let Some(ws) = ws {
        remove(
            "components cache on the filesystem",
            &ws.scope_path.join("cache"),
        );
        let nm = ws.root.join("node_modules");
        remove("compile cache", &nm.join(".bitx-compile.json"));
        remove(
            "install state (the next install plans everything again)",
            &nm.join(".bitx-install.json"),
        );
        remove(
            "build task cache (preview bundles, lint results)",
            &crate::task_cache::workspace_dir(ws),
        );
    }
    remove(
        "scope URLs",
        &crate::platform::bitx_dir().join("scope-urls.json"),
    );
    remove(
        "Node's compile cache",
        &crate::env_host::node_compile_cache(),
    );
    // what ~/.bitx keeps that nothing uses: earlier runtime generations, store entries no install used for 30 days,
    // interrupted work's leftovers (the store's other packages stay: they're downloads, not stale data)
    let opts = crate::install::prune::PruneOptions {
        max_age: crate::install::prune::max_age_from_env(),
        runtime_grace: std::time::Duration::ZERO,
        dry_run: false,
    };
    match crate::install::prune::prune(&opts) {
        Ok(p) if p.bytes() > 0 => r.cleared.push(format!(
            "{} of unused runtimes and packages in ~/.bitx ({})",
            human_bytes(p.bytes()),
            prune_summary(&p)
        )),
        Ok(_) => {}
        Err(e) => r.failed.push(format!("pruning ~/.bitx ({e:#})")),
    }
    r
}

/// `1.2 GB`, `288 MB`, `12 KB`
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else if v < 10.0 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

/// What a pruning removed, in words: `2 earlier runtimes (default-preview-1.0.10), 120 store entries, 3 leftovers`
pub fn prune_summary(p: &crate::install::prune::PruneReport) -> String {
    let mut parts = Vec::new();
    if !p.runtime_projects.is_empty() {
        parts.push(format!(
            "{} earlier runtime{} ({})",
            p.runtime_projects.len(),
            if p.runtime_projects.len() == 1 {
                ""
            } else {
                "s"
            },
            p.runtime_projects.join(", ")
        ));
    }
    if p.store_entries > 0 {
        parts.push(format!(
            "{} store entr{}",
            p.store_entries,
            if p.store_entries == 1 { "y" } else { "ies" }
        ));
    }
    if p.leftovers > 0 {
        parts.push(format!(
            "{} leftover{} of interrupted work",
            p.leftovers,
            if p.leftovers == 1 { "" } else { "s" }
        ));
    }
    parts.join(", ")
}

pub fn clear_cache_here(cwd: &Path) -> Result<ClearReport> {
    // a workspace that doesn't load is exactly when this runs: without one, the global caches only
    let ws = Workspace::find(cwd).ok();
    Ok(clear_cache(ws.as_ref()))
}
