//! `bitx script [name] [--list]` (legacy script.cmd.ts / ScriptsMain) and `bitx env get <component>` (legacy
//! GetEnvCmd, the services bitx describes: the env's scripts).

use anyhow::{bail, Result};
use bit_core::env_host::EnvHost;
use bit_core::scripts::{self, Groups};
use bit_core::workspace::Workspace;

use crate::pretty::Style;

fn workspace() -> Result<Workspace> {
    Workspace::find(&std::env::current_dir()?)
}

/// legacy getConfigErrorMessage
const NO_CONFIG: &str = "no envs configured. Add to workspace.jsonc:\n{\n  \"teambit.workspace/scripts\": {\n    \"envs\": [\"your-scope/your-env\"]\n  }\n}";

pub fn script(name: Option<&str>, list: bool) -> Result<()> {
    let st = Style::detect();
    if !list && name.is_none() {
        bail!("script name is required. Use --list to see available scripts.");
    }
    let ws = workspace()?;
    let groups = match scripts::groups(&ws)? {
        Groups::NoConfig => {
            println!("{}", st.yellow(NO_CONFIG));
            return Ok(());
        }
        Groups::NoComponents => {
            println!("{}", st.yellow("no components found"));
            return Ok(());
        }
        Groups::Envs(g) => g,
    };
    let host = EnvHost::new();
    let mut out: Vec<String> = Vec::new();
    if list {
        for g in &groups {
            let Some(list) = scripts::env_scripts(&host, g)?.filter(|l| !l.is_empty()) else {
                continue;
            };
            if out.is_empty() {
                out.push(st.green("Available scripts:\n"));
            }
            out.push(st.cyan(&format!("\nEnvironment: {}", g.env_id)));
            out.push(st.dim(&format!("  (used by {} component(s))", g.components.len())));
            for s in list {
                let handler = s
                    .command
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| st.dim("[function]"));
                out.push(format!("  {}: {handler}", st.bold(&s.name)));
            }
        }
        if out.is_empty() {
            println!(
                "{}",
                st.yellow("no scripts defined in the configured environments")
            );
        } else {
            println!("{}", out.join("\n"));
        }
        return Ok(());
    }
    let name = name.unwrap_or_default();
    for g in &groups {
        let Some(list) = scripts::env_scripts(&host, g)? else {
            continue;
        };
        let Some(s) = list.iter().find(|s| s.name == name) else {
            bail!(
                "script \"{name}\" was not found in environment \"{}\"",
                g.env_id
            );
        };
        out.push(st.green(&format!(
            "\nRunning script \"{name}\" for {} component(s) with env {}:",
            g.components.len(),
            g.env_id
        )));
        out.push(match &s.command {
            Some(c) => match scripts::run_shell(&ws, c) {
                Ok(o) => o,
                Err(e) => st.red(&format!("Error executing script: {e}")),
            },
            None => {
                let (logs, failure) = scripts::run_function(&ws, &host, g, name)?;
                // what the function logged shows before the report, as it would have printed
                for l in logs {
                    println!("{l}");
                }
                match failure {
                    None => st.green("✓ Script function executed successfully"),
                    Some(e) => st.red(&format!("Error executing script function: {e}")),
                }
            }
        });
    }
    println!("{}", out.join("\n"));
    Ok(())
}

/// `bitx env get <component> [--services a,b]` (legacy GetEnvCmd): the env's id, then each of its services' section
/// (its id as a cyan bold underlined title, a blank line, what it rendered), as the installed Bit runtime renders them.
pub fn env_get(pattern: &str, services: Option<&str>) -> Result<()> {
    let st = Style::detect();
    let ws = workspace()?;
    let info = bit_core::env_get::env_get(&ws, pattern, services, st.color)?;
    let sections: Vec<String> = info
        .services
        .iter()
        .map(|s| format!("{}\n\n{}", st.paint("1;4;36", &s.id), s.content))
        .collect();
    println!(
        "{}\n{}",
        st.bold(&format!("Environment: {}", info.env)),
        sections.join("\n\n")
    );
    Ok(())
}
