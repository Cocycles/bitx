//! `bitx app list`: the workspace's apps, read statically (no env or aspect loading).

use bit_core::program::BIT;
use std::time::Instant;

use anyhow::Result;
use bit_core::workspace::Workspace;
use serde_json::json;

use crate::list_view::{short, truncate, vlen};
use crate::pretty::Style;

pub fn list(json_out: bool) -> Result<()> {
    let started = Instant::now();
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let list = bit_core::apps::list(&ws)?;
    let elapsed = started.elapsed();
    if json_out {
        let out: Vec<_> = list
            .apps
            .iter()
            .map(|a| {
                json!({
                    "name": a.name, "id": if a.version.is_empty() { a.id.to_string() } else { format!("{}@{}", a.id, a.version) }, "type": a.app_type,
                    "env": a.env, "rootDir": a.root_dir, "file": a.file, "port": a.port,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }

    let st = Style::detect();
    let name = ws
        .root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let left = format!(
        " {} {} {}",
        st.bold(bit_core::cmds!("{BIT} app list")),
        st.dim("·"),
        st.cyan(&name)
    );
    let n = list.apps.len();
    let right = st.dim(&format!(
        "{n} app{} · {} app types · {} ms",
        if n == 1 { "" } else { "s" },
        list.app_types.len(),
        elapsed.as_millis()
    ));
    let pad = st
        .width
        .saturating_sub(vlen(&left) + vlen(&right) + 1)
        .max(2);
    println!("{left}{}{right}", " ".repeat(pad));
    if list.apps.is_empty() {
        println!(
            "\n {}",
            st.dim(&format!(
                "no apps · looked for {}",
                list.app_types
                    .iter()
                    .map(|t| format!("*.{t}.*"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        );
        return Ok(());
    }

    let name_w = list
        .apps
        .iter()
        .map(|a| a.name.chars().count())
        .max()
        .unwrap_or(4)
        .clamp(4, 32);
    let type_w = list
        .apps
        .iter()
        .map(|a| a.app_type.chars().count())
        .max()
        .unwrap_or(4)
        .max(4);
    let comp_w = list
        .apps
        .iter()
        .map(|a| a.id.to_string().chars().count())
        .max()
        .unwrap_or(9)
        .clamp(9, 56);
    println!(
        "\n{}",
        st.dim(&format!(
            "   {:<name_w$}  {:<type_w$}  {:<comp_w$}  {:<10}  {}",
            "APP", "TYPE", "COMPONENT", "VERSION", "ENV"
        ))
    );
    for a in &list.apps {
        let env = a
            .env
            .as_deref()
            .map(|e| e.rsplit('/').next().unwrap_or(e).to_string())
            .unwrap_or_default();
        let app_name = format!("{:<name_w$}", truncate(&a.name, name_w));
        println!(
            " {} {}  {}  {}  {}  {}",
            st.green("▸"),
            if a.inferred_name {
                st.bold(&app_name) + &st.dim("?")
            } else {
                st.bold(&app_name)
            },
            st.magenta(&format!("{:<type_w$}", a.app_type)),
            st.cyan(&format!("{:<comp_w$}", truncate(&a.id.to_string(), comp_w))),
            st.dim(&format!("{:<10}", short(&a.version))),
            st.dim(&env),
        );
        let mut detail = format!("{}/{}", a.root_dir, a.file);
        if let Some(p) = a.port {
            detail.push_str(&format!("  · port {p}"));
        }
        println!(
            "   {}  {}",
            " ".repeat(name_w),
            st.dim(&format!("└ {detail}"))
        );
    }
    println!(
        "\n {}",
        st.dim(&format!("run one with  {BIT} run {}", list.apps[0].name))
    );
    Ok(())
}
