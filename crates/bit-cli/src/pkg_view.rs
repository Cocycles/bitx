//! `bitx eject` and `bitx artifacts`.

use anyhow::Result;
use bit_core::remote::Remote;
use bit_core::workspace::Workspace;
use serde_json::json;

use crate::pretty::Style;

pub fn eject(
    pattern: &str,
    force: bool,
    keep_files: bool,
    skip_install: bool,
    as_json: bool,
) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let r = bit_core::eject::eject(&ws, pattern, force, keep_files, skip_install)?;
    let ids =
        |v: &[bit_core::models::ComponentId]| v.iter().map(|i| i.to_string()).collect::<Vec<_>>();
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ejectedComponents": r.ejected.iter().map(|(i, _)| i.to_string()).collect::<Vec<_>>(),
                "failedComponents": { "modifiedComponents": ids(&r.modified), "stagedComponents": ids(&r.staged), "notExportedComponents": ids(&r.not_exported), "selfHostedExportedComponents": [] },
            }))?
        );
    } else {
        if !r.ejected.is_empty() {
            println!(
                " {} {}",
                st.green("✓"),
                st.bold(&format!(
                    "ejected {} component{}",
                    r.ejected.len(),
                    if r.ejected.len() == 1 { "" } else { "s" }
                ))
            );
            for (id, pkg) in &r.ejected {
                println!(
                    "   {} {id}  {}",
                    st.magenta("⇢"),
                    st.dim(&format!("now the package {pkg}"))
                );
            }
        }
        let failed = [
            (
                &r.modified,
                bit_core::cmds!("local changes ({BIT} diff shows them; --force discards them)"),
            ),
            (
                &r.staged,
                "local versions not exported yet (--force drops them)",
            ),
            (&r.not_exported, "not exported yet"),
        ];
        for (list, why) in failed {
            for id in list {
                println!(
                    " {} {id}  {}",
                    st.yellow("⚠"),
                    st.dim(&format!("not ejected: {why}"))
                );
            }
        }
        if r.ejected.is_empty()
            && r.modified.is_empty()
            && r.staged.is_empty()
            && r.not_exported.is_empty()
        {
            println!(" {} nothing to eject", st.dim("·"));
        }
    }
    if !r.ejected.is_empty() && !skip_install {
        if !as_json {
            println!();
        }
        crate::remote_cmds::install(false, false, false, false, false, false)?;
    }
    Ok(())
}

pub fn artifacts(
    pattern: &str,
    aspect: Option<&str>,
    task: Option<&str>,
    files: Option<&str>,
    out_dir: Option<&str>,
) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    let out = out_dir.map(std::path::PathBuf::from);
    let (list, saved) = bit_core::artifacts::artifacts(
        &ws,
        &Remote::new(),
        pattern,
        &bit_core::artifacts::Filters {
            aspect,
            task,
            files,
        },
        out.as_deref(),
    )?;
    if list.iter().all(|c| c.artifacts.is_empty()) {
        println!(" {} no artifacts found for \"{pattern}\"", st.yellow("⚠"));
        return Ok(());
    }
    for c in list.iter().filter(|c| !c.artifacts.is_empty()) {
        println!("{}", st.cyan(&c.id));
        // by aspect, in the order they were recorded (like legacy)
        let mut by_aspect: Vec<(&str, Vec<&bit_core::artifacts::Artifact>)> = Vec::new();
        for a in &c.artifacts {
            match by_aspect.iter_mut().find(|(x, _)| *x == a.aspect) {
                Some((_, v)) => v.push(a),
                None => by_aspect.push((a.aspect.as_str(), vec![a])),
            }
        }
        for (aspect, arts) in by_aspect {
            println!("  {}", st.bold(aspect));
            for a in arts {
                println!("    {} ({})", a.task, a.name);
                for (f, _) in &a.files {
                    println!("      {}", st.dim(f));
                }
            }
        }
        println!();
    }
    if let Some(d) = out_dir {
        println!(" {} {saved} file(s) saved to \"{d}\"", st.green("✓"));
    }
    Ok(())
}

/// `bitx schema-artifacts`: each component's schema as bitx's build records it (its main file, its id at its
/// checked-out version), written where `bitx artifacts --out-dir` writes legacy's: a parity check. Prints
/// `<id> ok|error: …` per component.
pub fn schema_artifacts(
    pattern: Option<&str>,
    out_dir: &std::path::Path,
    versions_from: Option<&std::path::Path>,
    port: bool,
) -> Result<()> {
    let ignore =
        bit_core::workspace::files::WorkspaceIgnore::new(&std::env::current_dir()?, false)?;
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let bitmap = ws.bitmap()?;
    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
    let entries: Vec<_> = bitmap
        .entries
        .iter()
        .filter(|e| e.root_dir() != ".")
        .filter(|e| {
            pattern.is_none_or(|p| {
                e.id().to_string() == p
                    || e.id().to_string().starts_with(&format!("{p}/"))
                    || p == "**"
            })
        })
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let lines = std::sync::Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(e) = entries.get(i) else { break };
                let id = e.id();
                let r = (|| -> Result<()> {
                    let hash = bit_core::models::ModelComponent::load(&repo, &id)?.and_then(|m| m.resolve(e.version())).unwrap_or_default();
                    let main = bit_core::models::Version::load(&repo, &hash).ok().flatten().and_then(|v| v.main_file().map(String::from)).unwrap_or_else(|| "index.ts".into());
                    // the version as Ripple's build saw it: the snap's hash (a tag made from a built snap keeps that build)
                    let recorded = versions_from.and_then(|d| {
                        let p = d.join(id.to_string().replace(['/', '\\'], "_")).join("artifacts/schema.json");
                        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(p).ok()?).ok()?;
                        v["componentId"]["version"].as_str().map(String::from)
                    });
                    let version = recorded.unwrap_or_else(|| if hash.is_empty() { e.version().to_string() } else { hash.clone() });
                    let id_json = serde_json::json!({ "scope": id.scope, "name": id.name, "version": version });
                    let text = if port {
                        let v = bit_core::models::Version::load(&repo, &hash).ok().flatten();
                        let deps: Vec<serde_json::Value> = v.as_ref().map(bit_core::local_build::schema_deps).unwrap_or_default();
                        let nested: Vec<String> = bitmap.entries.iter().map(|x| x.root_dir().to_string()).filter(|d| d.starts_with(&format!("{}/", e.root_dir()))).collect();
                        let files: Vec<String> = bit_core::workspace::files::component_files(&ignore, e.root_dir(), &nested)?
                            .into_iter()
                            .map(|f| f.relative_path)
                            .filter(|f| f != "tsconfig.json" && !f.starts_with("types/"))
                            .collect();
                        // (a sandbox: its component directories made like legacy's capsules)
                        bit_core::local_build::capsule_tsconfig(&ws, &id, &ws.root.join(e.root_dir()))?;
                        bit_core::ui::artifacts::extract_component_schema(&ws.root, &ws.root.join(e.root_dir()), &main, &files, &id_json, &deps, &serde_json::Value::Null)?
                    } else {
                        bit_core::json::stringify_indent(&bit_core::ui::artifacts::extract_dir(&ws.root, &ws.root.join(e.root_dir()), &main, &id_json)?, 2)?
                    };
                    let path = out_dir.join(id.to_string().replace(['/', '\\'], "_")).join("artifacts/schema.json");
                    std::fs::create_dir_all(path.parent().unwrap())?;
                    std::fs::write(&path, text)?;
                    Ok(())
                })();
                lines.lock().unwrap().push(match r {
                    Ok(()) => format!("{id} ok"),
                    Err(e) => format!("{id} error: {}", format!("{e:#}").lines().next().unwrap_or_default()),
                });
            });
        }
    });
    let mut lines = lines.into_inner().unwrap();
    lines.sort();
    for l in lines {
        println!("{l}");
    }
    Ok(())
}
