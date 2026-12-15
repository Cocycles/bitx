//! `bitx clone` (a new workspace from bit.cloud: a workspace, a component, a scope, an org or a lane), `bitx remote`
//! (scope remotes, the workspace's or the global ones) and `bitx cat-lane`. `clone` is Bit's only: a git url or a
//! path is refused (a git repository is cloned with git, then `bitx init`). `remote` is git's command too: Bit's runs
//! when the arguments are Bit's (a remote url alone, `-g`, `del`), git's otherwise - `bitx git <cmd>` always runs git.

use bit_core::platform::Canonical;
use std::ffi::OsString;
use std::path::Path;

use anyhow::{anyhow, bail, Result};
use clap::Parser;
use serde_json::Value;

use bit_core::repo::Repository;
use bit_core::workspace::Workspace;

/// `bitx clone`'s options that take a value (their value is no positional).
const CLONE_VALUE_OPTIONS: &[&str] = &["-l", "--lane", "--remote", "-p", "--pattern"];

/// The positionals of `bitx clone <args>`, option values left out.
fn clone_positionals(args: &[OsString]) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.iter().map(|a| a.to_string_lossy().to_string());
    while let Some(a) = it.next() {
        if CLONE_VALUE_OPTIONS.contains(&a.as_str()) {
            it.next();
        } else if !a.starts_with('-') || a == "-" {
            out.push(a);
        }
    }
    out
}

fn has_lane(args: &[OsString]) -> bool {
    args.iter()
        .filter_map(|a| a.to_str())
        .any(|a| a == "-l" || a == "--lane" || a.starts_with("--lane="))
}

/// Whether an argument is a git repository's url or a local path rather than a Bit id: a url (`https://`,
/// `ssh://`, `file://`), scp-like `git@host:path` (any `:`), a `.git` suffix, a path (`./`, `../`, `/`, `~`, `\`, or an
/// existing path with a `/`).
pub fn looks_like_git_or_path(a: &str) -> bool {
    a.contains(':')
        || a.starts_with(['.', '/', '~', '\\'])
        || a.contains('\\')
        || a.split('@').next().unwrap_or(a).ends_with(".git")
        || (a.contains('/') && Path::new(a).exists())
}

/// Whether `bitx clone <args>` is Bit's clone (from bit.cloud): an id - a workspace, a component, a scope or an org -
/// or `--lane` alone (a directory may follow it). A git url or a local path isn't (refused: `not_a_bit_clone`).
pub fn is_bit_clone(args: &[OsString]) -> bool {
    let pos = clone_positionals(args);
    // a url anywhere (after git's own options, like `--depth 1 <url>`)
    if pos
        .iter()
        .any(|p| p.contains("://") || p.starts_with("git@"))
    {
        return false;
    }
    match pos.first() {
        None => has_lane(args),
        // `--lane <lane> <dir>`: the directory may be any path
        Some(_) if has_lane(args) && pos.len() == 1 => true,
        Some(first) => !looks_like_git_or_path(first),
    }
}

/// Whether `bitx remote <args>` is Bit's: `-g`/`--global`, `del`, `add <url>` with the url alone, or no arguments
/// outside a git repository.
pub fn is_bit_remote(args: &[OsString]) -> bool {
    let a: Vec<&str> = args.iter().filter_map(|a| a.to_str()).collect();
    if a.iter()
        .any(|x| *x == "-g" || *x == "--global" || *x == "-h" || *x == "--help")
    {
        return true;
    }
    match a.first().copied() {
        Some("del") => true,
        Some("add") => a[1..].iter().filter(|x| !x.starts_with('-')).count() == 1,
        // listing: Bit's in a Bit workspace (git's `git remote` is `bitx git remote` there)
        None | Some("list") => !in_git_repo() || in_bit_workspace(),
        _ => false,
    }
}

fn in_bit_workspace() -> bool {
    std::env::current_dir()
        .ok()
        .is_some_and(|d| Workspace::find(&d).is_ok())
}

fn in_git_repo() -> bool {
    let Ok(cwd) = std::env::current_dir() else {
        return false;
    };
    cwd.ancestors().any(|d| d.join(".git").exists())
}

#[derive(Parser)]
#[command(name = bit_core::cmds!("{BIT} clone"), about = "create a workspace from bit.cloud: a workspace, a component, a scope, an org, or a lane")]
struct CloneArgs {
    /// what to clone: a workspace (its workspace-root component, org.scope/workspace), a component
    /// (org.scope/name[@version]), a scope (org.scope) or an org (org). none with --lane: the lane itself
    id: Option<String>,
    /// where to create the workspace (must be empty or absent). defaults to the last part of the id: the component,
    /// scope, org or lane name
    dir: Option<String>,
    /// clone as of this lane (org.scope/lane): the components at their heads there, the workspace on the lane. with no
    /// id, the lane itself: exactly its components
    #[arg(short, long)]
    lane: Option<String>,
    /// only the components of the scope or org matching this pattern (as `bitx pattern`: "ui/**", "org.scope/*")
    #[arg(short, long)]
    pattern: Option<String>,
    /// clone an org's components without asking, however many
    #[arg(short, long)]
    yes: bool,
    /// url of the scope hosting the components, when it is not a known remote
    #[arg(long)]
    remote: Option<String>,
    /// do not install the dependencies after the clone
    #[arg(short = 'x', long)]
    skip_dependency_installation: bool,
}

/// Whether `bitx clone <args>` asks for help (`-h`, `--help`).
pub fn wants_help(args: &[OsString]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

/// `bitx clone --help`: the forms (a workspace, a component, a scope, an org, a lane), examples, the options, and
/// where a git repository goes instead.
pub fn clone_help(name: &str) {
    use clap::CommandFactory;
    let n = name;
    let usage = format!(
        "{n} clone <org.scope/workspace> [DIR]       a workspace: its root files, and every component it lists\n       \
         {n} clone <org.scope/name[@version]> [DIR]  a component, in a new workspace\n       \
         {n} clone <org.scope> [DIR]                 a scope: all its components\n       \
         {n} clone <org> [DIR]                       an org: the components of all its scopes\n       \
         {n} clone --lane <org.scope/lane> [DIR]     a lane: its components, the workspace on the lane"
    );
    let after = format!(
        "Examples:\n  \
         {n} clone acme.design/workspace\n  \
         {n} clone acme.design/ui/button@1.2.0 button-sandbox\n  \
         {n} clone acme.design --pattern \"ui/**\"\n  \
         {n} clone acme --yes -x\n  \
         {n} clone --lane acme.design/new-theme\n  \
         {n} clone acme.design/workspace --lane acme.design/new-theme\n\n\
         The new workspace is installed (-x skips it); then: cd <DIR>, {n} status, {n} start.\n\
         An org with more than {} components asks first (--yes doesn't; without a terminal, it refuses). With --lane and \
         no id, a lone name is the directory: an org as of a lane needs its directory too.\n\n\
         A git repository: git clone <url>, then {n} init (or {n} install if it's already a Bit workspace).",
        bit_core::clone::ORG_CONFIRM_ABOVE
    );
    let mut cmd = crate::commands::with_command_refs(CloneArgs::command())
        .bin_name(format!("{n} clone"))
        .about("Clone from bit.cloud into a new workspace: a workspace, a component, a scope, an org, or a lane")
        .override_usage(usage)
        .after_help(after);
    print!("{}", cmd.render_help());
}

/// `bitx clone <a git url or a path>`: bitx clones from bit.cloud (a git repository is git's to clone).
pub fn not_a_bit_clone(name: &str) -> anyhow::Error {
    anyhow!("{name} clone clones from bit.cloud: {name} clone <workspace | component | scope | org>. For a git repository: git clone <url>, then {name} init (or {name} install if it's already a Bit workspace).")
}

/// The org's plan, and - more than `ORG_CONFIRM_ABOVE` components and no `--yes` - the question (no terminal: refused).
fn confirm_org(plan: &bit_core::clone::OrgPlan, yes: bool) -> Result<()> {
    use std::io::IsTerminal;
    let st = crate::pretty::Style::detect();
    let n_scopes = plan.scopes.len();
    println!(
        " {} org {}: {} component{} in {n_scopes} scope{}",
        st.cyan("›"),
        st.bold(&plan.org),
        plan.components,
        if plan.components == 1 { "" } else { "s" },
        if n_scopes == 1 { "" } else { "s" }
    );
    for (s, c) in &plan.scopes {
        println!(
            "   {s}  {}",
            st.dim(&format!("{c} component{}", if *c == 1 { "" } else { "s" }))
        );
    }
    for (s, why) in &plan.failed {
        println!(
            "   {} {s}  {}",
            st.yellow("⚠"),
            st.dim(&format!("not listed: {why}"))
        );
    }
    if plan.components <= bit_core::clone::ORG_CONFIRM_ABOVE || yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!(
            "org {} has {} components in {n_scopes} scopes: cloning more than {} needs a yes - pass --yes (or narrow it with --pattern)",
            plan.org,
            plan.components,
            bit_core::clone::ORG_CONFIRM_ABOVE
        );
    }
    print!(
        " {} clone all {} components? [y/N] ",
        st.yellow("?"),
        plan.components
    );
    std::io::Write::flush(&mut std::io::stdout())?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    if !matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        bail!("aborted: nothing cloned (--pattern narrows an org's clone)");
    }
    Ok(())
}

pub fn clone(args: Vec<OsString>) -> Result<()> {
    let name = bit_core::program::name().to_string();
    let mut a = CloneArgs::try_parse_from(std::iter::once(OsString::from("clone")).chain(args))
        .map_err(|e| anyhow!("{e}"))?;
    // `--lane <lane> <x>`: x is the directory unless it is an id - a component's (a `/`) or a scope's (a dot, or a
    // remote's name); a lone name is the directory (an org as of a lane gives its directory too)
    if a.lane.is_some() && a.dir.is_none() {
        if let Some(x) = a.id.clone() {
            let remote = bit_core::remote::Remote::new();
            let is_id = !looks_like_git_or_path(&x)
                && (x.contains('/') || x.contains('.') || remote.is_configured_remote(&x));
            if !is_id {
                a.dir = a.id.take();
            }
        }
    }
    if let Some(id) = &a.id {
        if looks_like_git_or_path(id) {
            return Err(not_a_bit_clone(&name));
        }
    }
    let cwd = std::env::current_dir()?;
    let yes = a.yes;
    let opts = bit_core::clone::CloneOptions {
        lane: a.lane.clone(),
        remote: a.remote.clone(),
        pattern: a.pattern.clone(),
        confirm: Some(Box::new(move |plan| confirm_org(plan, yes))),
    };
    let r = bit_core::clone::clone(a.id.as_deref(), a.dir.as_deref(), &opts)?;
    let st = crate::pretty::Style::detect();
    let rel = r
        .dir
        .strip_prefix(cwd.canonical().unwrap_or(cwd.clone()))
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| r.dir.display().to_string());
    let rel = if rel.is_empty() { ".".to_string() } else { rel };
    let (n, m) = (r.components.len(), r.scopes());
    let what = match r.kind {
        bit_core::clone::CloneKind::WorkspaceRoot => format!("workspace {}", r.root),
        bit_core::clone::CloneKind::Component => format!("component {}", r.root),
        bit_core::clone::CloneKind::Scope => format!("scope {}", r.root),
        bit_core::clone::CloneKind::Org => format!("org {}", r.root),
        bit_core::clone::CloneKind::Lane => format!("lane {}", r.root),
    };
    println!(
        " {} {}",
        st.green("✓"),
        st.bold(&format!(
            "cloned {what} into \"{rel}\": {n} component{} from {m} scope{}",
            if n == 1 { "" } else { "s" },
            if m == 1 { "" } else { "s" }
        ))
    );
    if let Some(l) = &r.lane {
        println!(
            "   {} the workspace is on lane {}",
            st.magenta("⎇"),
            st.bold(&l.to_string())
        );
    }
    if r.deprecated > 0 {
        println!(
            "   {}",
            st.dim(&format!(
                "{} deprecated component{} left out",
                r.deprecated,
                if r.deprecated == 1 { "" } else { "s" }
            ))
        );
    }
    for (s, why) in &r.failed_scopes {
        println!(
            " {} scope {s} could not be listed, the clone is without it: {}",
            st.yellow("⚠"),
            st.dim(why)
        );
    }
    if !r.missing.is_empty() {
        println!(" {} components not on their remote (never exported, or exported elsewhere - the clone is without them)", st.red("✗"));
        for m in &r.missing {
            println!("   ✗ {m}");
        }
    }
    if !r.pending.is_empty() {
        // the lane's remaining objects (histories, dependency graphs): a detached background process, as `lane import`
        if let (Ok(ws), Some(l)) = (Workspace::find(&r.dir), &r.lane) {
            let list = ws
                .scope_path
                .join("tmp")
                .join(format!("pending-fetch-{}.json", std::process::id()));
            std::fs::create_dir_all(list.parent().unwrap())?;
            std::fs::write(
                &list,
                serde_json::to_string(
                    &serde_json::json!({ "scope": l.scope, "lane": l.to_string(), "hashes": r.pending }),
                )?,
            )?;
            crate::background::spawn(
                &ws.root,
                &ws.scope_path,
                &["__complete-fetch".as_ref(), list.as_os_str()],
            )?;
        }
    }
    if !a.skip_dependency_installation && n > 0 {
        println!();
        if let Err(e) = crate::remote_cmds::install(false, false, false, false, false, false) {
            println!(" {} the dependencies were not installed: {e:#}\n   run \"{name} install\" in the workspace to retry", st.yellow("⚠"));
        }
    }
    println!("\n {}", st.dim("next ›"));
    if rel != "." {
        println!("   cd {rel}");
    }
    println!("   {name} status");
    println!("   {name} start");
    Ok(())
}

#[derive(Parser)]
#[command(name = bit_core::cmds!("{BIT} remote"), about = "the scopes this workspace (or, with -g, every workspace) imports from and exports to")]
struct RemoteArgs {
    #[command(subcommand)]
    cmd: Option<RemoteCmd>,
    /// the global remotes, not the workspace's
    #[arg(short, long, global = true)]
    global: bool,
}

#[derive(clap::Subcommand)]
enum RemoteCmd {
    /// add a scope directory (file://<path>) as a remote, named by its scope
    Add { url: String },
    /// remove a remote
    Del { name: String },
    /// list the remotes
    List,
}

pub fn remote(args: Vec<OsString>) -> Result<()> {
    let a = match RemoteArgs::try_parse_from(std::iter::once(OsString::from("remote")).chain(args))
    {
        Ok(a) => a,
        Err(e) if e.kind() == clap::error::ErrorKind::DisplayHelp => e.exit(),
        Err(e) => bail!("{e}"),
    };
    let path = if a.global {
        let p = bit_core::file_remote::global_remotes_path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        p
    } else {
        Workspace::find(&std::env::current_dir()?)?
            .scope_path
            .join("scope.json")
    };
    let read = |p: &Path| -> Value {
        let v: Value = std::fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        if a.global {
            v
        } else {
            v["remotes"].clone()
        }
    };
    let write = |p: &Path, f: &dyn Fn(&mut serde_json::Map<String, Value>)| -> Result<()> {
        if a.global {
            let mut v = read(p);
            if !v.is_object() {
                v = Value::Object(Default::default());
            }
            f(v.as_object_mut().expect("object"));
            std::fs::write(p, bit_core::json::stringify_indent(&v, 2)?)?;
            Ok(())
        } else {
            bit_core::file_remote::edit_scope_remotes(p, |m| f(m))
        }
    };
    match a.cmd.unwrap_or(RemoteCmd::List) {
        RemoteCmd::Add { url } => {
            let (name, url) = bit_core::file_remote::resolve_url(&url)?;
            write(&path, &|m| {
                m.insert(name.clone(), Value::String(url.clone()));
            })?;
            println!(
                " ✓ added remote {name} ({url}){}",
                if a.global { " globally" } else { "" }
            );
        }
        RemoteCmd::Del { name } => {
            if !read(&path).get(&name).is_some() {
                bail!(
                    "remote \"{name}\" not found{}",
                    if a.global {
                        " in the global remotes"
                    } else {
                        ""
                    }
                );
            }
            write(&path, &|m| {
                m.remove(&name);
            })?;
            println!(" ✓ removed remote {name}");
        }
        RemoteCmd::List => {
            // the workspace's remotes over the global ones, as legacy's getScopeRemotes merges them
            let mut m = if a.global {
                serde_json::Map::new()
            } else {
                bit_core::file_remote::global_remotes()
                    .as_object()
                    .cloned()
                    .unwrap_or_default()
            };
            m.extend(read(&path).as_object().cloned().unwrap_or_default());
            if m.is_empty() {
                println!("no remotes{}", if a.global { " (global)" } else { "" });
            }
            for (k, u) in m {
                println!("{k}\t{}", u.as_str().unwrap_or_default());
            }
        }
    }
    Ok(())
}

/// `bitx cat-lane <lane>` (debug): the Lane object, as stored.
pub fn cat_lane(repo: &Repository, lane: &str) -> Result<()> {
    let id =
        bit_core::lanes::resolve(repo, lane)?.ok_or_else(|| anyhow!("main isn't a lane object"))?;
    let l = bit_core::heads::Lane::load(repo, &id)?
        .ok_or_else(|| anyhow!("lane {id} isn't in the local scope"))?;
    let obj = repo.load_required(&l.hash)?;
    println!(
        "{}",
        bit_core::json::stringify_indent(&obj.json_value()?, 2)?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }
    #[test]
    fn clone_routing() {
        assert!(is_bit_clone(&os(&["my-org.scope/ws-root", "."])));
        assert!(is_bit_clone(&os(&["remote-scope/ws-root@0.0.1", "-x"])));
        assert!(!is_bit_clone(&os(&["git@github.com:org/repo.git"])));
        assert!(!is_bit_clone(&os(&["https://github.com/org/repo"])));
        assert!(!is_bit_clone(&os(&["org/repo.git"])));
        assert!(!is_bit_clone(&os(&["../other"])));
        // a scope, an org, a lane alone (a directory, any path, may follow it)
        assert!(is_bit_clone(&os(&["my-org.scope"])));
        assert!(is_bit_clone(&os(&["my-org", "-y"])));
        assert!(is_bit_clone(&os(&["--lane", "my-org.scope/dev"])));
        assert!(is_bit_clone(&os(&["--lane", "my-org.scope/dev", "./here"])));
        assert!(is_bit_clone(&os(&["--remote", "file:///tmp/s", "s/comp"])));
        assert!(!is_bit_clone(&os(&[])));
        assert!(!is_bit_clone(&os(&[
            "--depth",
            "1",
            "https://github.com/org/repo"
        ])));
    }
    #[test]
    fn remote_routing() {
        assert!(is_bit_remote(&os(&["add", "file:///x", "-g"])));
        assert!(is_bit_remote(&os(&["add", "file:///x"])));
        assert!(is_bit_remote(&os(&["del", "x"])));
        assert!(!is_bit_remote(&os(&[
            "add",
            "origin",
            "git@github.com:o/r.git"
        ])));
        assert!(!is_bit_remote(&os(&["-v"])));
    }
}
