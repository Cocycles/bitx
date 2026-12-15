//! `bitx templates` and `bitx create`: the generator's templates (the configured envs', else Bit's core ones)
//! and new components from them.

use anyhow::Result;
use bit_core::program::BIT;
use serde_json::json;

use bit_core::generator::{CreateOptions, TemplateInfo};
use bit_core::workspace::Workspace;

use crate::pretty::Style;

/// legacy getFriendlyName: `teambit.react/react` → `React`, `teambit.mdx/mdx` → `MDX`; others as they are
fn friendly(aspect_id: &str) -> String {
    if !aspect_id.starts_with("teambit.") {
        return aspect_id.to_string();
    }
    let last = aspect_id.rsplit('/').next().unwrap_or(aspect_id);
    if last.eq_ignore_ascii_case("mdx") {
        return "MDX".into();
    }
    last.split('-')
        .filter(|p| !p.is_empty())
        .map(|p| p[..1].to_uppercase() + &p[1..])
        .collect::<Vec<_>>()
        .join(" ")
}

/// The configured generator envs not installed yet, installed first (legacy loads them for templates and create,
/// importing what the workspace lacks); best effort - an env that still can't load is left out with a warning.
fn ensure_generator_envs(ws: &Workspace) {
    let missing = bit_core::generator::missing_envs(ws);
    if missing.is_empty() {
        return;
    }
    let prog = crate::progress_view::Progress::start(&format!(
        "installing the generator env{} {}",
        if missing.len() == 1 { "" } else { "s" },
        missing.join(", ")
    ));
    let r = bit_core::install::install(
        ws,
        &bit_core::remote::Remote::new(),
        false,
        false,
        false,
        false,
    );
    prog.finish();
    if let Err(e) = r {
        eprintln!(" · installing the generator envs failed: {e:#}");
    }
}

pub fn templates(aspect: Option<&str>, show_all: bool, as_json: bool) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?).ok();
    let st = Style::detect();
    if let Some(ws) = ws.as_ref() {
        ensure_generator_envs(ws);
    }
    let prog = crate::progress_view::Progress::start("templates");
    let r = bit_core::generator::templates(ws.as_ref(), aspect);
    prog.finish();
    let list: Vec<TemplateInfo> = r?.into_iter().filter(|t| show_all || !t.hidden).collect();
    if as_json {
        let out: Vec<_> = list
            .iter()
            .map(|t| {
                let mut v = json!({ "aspectId": t.aspect_id, "titlePrefix": t.title, "name": t.name, "description": t.description, "hidden": t.hidden, "env": t.env });
                // (legacy spreads the template object: the key is there when the template sets it)
                if let Some(i) = t.install_missing_dependencies {
                    v["installMissingDependencies"] = json!(i);
                }
                v
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    let usage = if ws.is_some() {
        bit_core::cmds!("{BIT} create <template> <component-name>")
    } else {
        bit_core::cmds!("{BIT} new <template> <workspace-name>")
    };
    println!(
        " {} {}  {}",
        st.bold("templates"),
        st.dim("·"),
        st.dim(usage)
    );
    // groups in the order they come, as legacy's groupBy
    let mut groups: Vec<(String, Vec<&TemplateInfo>)> = Vec::new();
    for t in &list {
        match groups.iter_mut().find(|(a, _)| *a == t.aspect_id) {
            Some((_, g)) => g.push(t),
            None => groups.push((t.aspect_id.clone(), vec![t])),
        }
    }
    let width = list
        .iter()
        .map(|t| t.name.chars().count())
        .max()
        .unwrap_or(10);
    for (aspect_id, items) in &groups {
        // the envs its templates set, the most used first
        let mut envs: Vec<(String, usize)> = Vec::new();
        for t in items.iter().filter_map(|t| t.env.as_ref()) {
            match envs.iter_mut().find(|(e, _)| e == t) {
                Some((_, n)) => *n += 1,
                None => envs.push((t.clone(), 1)),
            }
        }
        envs.sort_by(|a, b| b.1.cmp(&a.1));
        let title = items[0]
            .title
            .clone()
            .unwrap_or_else(|| friendly(aspect_id));
        let env_note = if envs.is_empty() {
            String::new()
        } else {
            format!(
                "  env: {}",
                envs.iter()
                    .map(|(e, _)| e.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        println!("\n {}{}", st.cyan(&st.bold(&title)), st.dim(&env_note));
        for t in items {
            println!("   {:<width$}  {}", t.name, st.dim(&t.description));
        }
    }
    println!(
        "\n {} {}",
        st.dim("more templates:"),
        st.dim("https://bit.dev/reference/generator/use-component-generator")
    );
    Ok(())
}

pub fn create(template: &str, names: &[String], opts: CreateOptions) -> Result<()> {
    let ws = Workspace::find(&std::env::current_dir()?)?;
    let st = Style::detect();
    ensure_generator_envs(&ws);
    let prog = crate::progress_view::Progress::start("create");
    let r = bit_core::generator::create(&ws, template, names, &opts);
    prog.finish();
    let r = r?;
    let n = r.created.len();
    println!(
        " {} {}",
        st.green("✓"),
        st.bold(&format!(
            "created {n} component{} from {template}",
            if n == 1 { "" } else { "s" }
        ))
    );
    let label = |l: &str| st.dim(&format!("{l:<9}"));
    for c in &r.created {
        println!("\n   {} {}", st.green("+"), st.bold(&c.id));
        println!(
            "     {} {}  {}",
            label("location"),
            c.dir,
            st.dim(&format!("{} files", c.files))
        );
        match &c.env {
            Some(e) => println!(
                "     {} {}  {}",
                label("env"),
                e,
                st.dim(&format!("set by {}", c.env_set_by))
            ),
            None => println!(
                "     {} {}",
                label("env"),
                st.dim("the workspace's default")
            ),
        }
        println!("     {} {}", label("package"), c.package);
    }
    if let Some(file) = &r.workspace_declared {
        println!("\n   {} {}", st.dim("·"), st.dim(&format!("the repo is a workspace now: {file} lists packages/* (your package manager installs it too; the root package stays a component)")));
    }
    println!();
    // a core env's component (Python, Rust, Java): nothing to link or install for it - its own tool builds it
    let core = r.created.iter().all(|c| {
        c.env
            .as_deref()
            .is_some_and(|e| e.starts_with(&format!("{}/", bit_core::env_policy::BITX_ENVS_SCOPE)))
    });
    if core {
        println!(
            " {} {}",
            st.dim("next ›"),
            st.bold("bitx test   then   bitx snap")
        );
        return Ok(());
    }
    // the new components linked, their env installed (legacy onComponentCreate), and what the template asks for
    if !r.dependencies.is_empty() {
        crate::remote_cmds::add_packages(&r.dependencies, false, "^")?;
    } else {
        crate::remote_cmds::install(false, false, false, false, false, false)?;
    }
    println!(
        "\n {} {}",
        st.dim("next ›"),
        st.bold(bit_core::cmds!("{BIT} snap   or   {BIT} start to see it"))
    );
    Ok(())
}

pub fn new(template: &str, name: &str, opts: bit_core::generator::NewOptions) -> Result<()> {
    let st = Style::detect();
    let cwd = std::env::current_dir()?;
    let prog = crate::progress_view::Progress::start("new");
    let r = bit_core::generator::new_workspace(&cwd, template, name, &opts);
    prog.finish();
    let r = r?;
    println!(
        " {} {}  {}",
        st.green("✓"),
        st.bold(&format!("created the workspace {name} from {template}")),
        st.dim(&r.path.display().to_string())
    );
    for id in r.forked.iter().chain(r.created.iter()) {
        println!("   {} {id}", st.green("+"));
    }
    println!();
    // its packages (legacy installs and compiles last)
    std::env::set_current_dir(&r.path)?;
    crate::remote_cmds::install(false, false, false, false, false, false)?;
    if let Ok(ws) = Workspace::find(&r.path) {
        let _ = bit_core::ws_config::write(&ws, &bit_core::ws_config::WsConfigOptions::default());
    }
    let mut next = vec![format!("cd {name}")];
    if let Some(app) = &r.app_name {
        next.push(format!("{BIT} run {app}"));
    }
    next.push(bit_core::cmds!("{BIT} start").into());
    println!("\n {} {}", st.dim("next ›"), st.bold(&next.join("   ")));
    Ok(())
}
