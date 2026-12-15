//! `bitx whoami`, `login`, `logout`, `version`, `config`.

use anyhow::{bail, Result};
use bit_core::program::BIT;

use crate::pretty::Style;

pub fn whoami() -> Result<()> {
    let st = Style::detect();
    match bit_core::account::whoami()? {
        Some(u) => println!(" {} logged in as {}", st.green("✓"), st.bold(&u)),
        None => bail!("you're not logged in. run \"{BIT} login\""),
    }
    Ok(())
}

pub fn login(opts: &bit_core::account::LoginOptions) -> Result<()> {
    let st = Style::detect();
    // logged in already: like legacy, a new login only when asked (--refresh-token, or yes to the prompt); the saved
    // token stays until the new one arrives
    if !opts.refresh_token {
        if let Some(u) = bit_core::account::whoami()? {
            use std::io::IsTerminal;
            println!(" {} already logged in as {}", st.green("✓"), st.bold(&u));
            let stale_npmrc = !opts.skip_config_update && bit_core::account::npmrc_token_differs();
            if stale_npmrc {
                println!("   {} ~/.npmrc has another token for bit.cloud's registry - a new login replaces it", st.yellow("!"));
            }
            if !std::io::stdin().is_terminal() {
                println!("   {}", st.dim(bit_core::cmds!("{BIT} login --refresh-token logs in again (a new token, ~/.npmrc updated); {BIT} logout to switch accounts")));
                return Ok(());
            }
            eprint!(
                " log in again to refresh your access token? [{}] ",
                if stale_npmrc { "Y/n" } else { "y/N" }
            );
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            let answer = answer.trim().to_ascii_lowercase();
            let again = if answer.is_empty() {
                stale_npmrc
            } else {
                matches!(answer.as_str(), "y" | "yes")
            };
            if !again {
                return Ok(());
            }
        }
    }
    let pending = bit_core::account::start_login(opts)?;
    let opened = !opts.no_browser && open_browser(&pending.url);
    if opened {
        println!(
            " {} {}",
            st.dim("·"),
            st.dim("finish logging in in the browser that opened")
        );
    } else {
        println!(
            " {} open this URL to log in:\n   {}",
            st.dim("·"),
            pending.url
        );
    }
    let r = pending.finish(opts)?;
    println!(
        " {} logged in{}",
        st.green("✓"),
        r.username
            .as_deref()
            .map(|u| format!(" as {}", st.bold(u)))
            .unwrap_or_default()
    );
    if !r.npmrc.is_empty() {
        println!(
            "   {} ~/.npmrc: bit.cloud's registry for {} scopes",
            st.dim("·"),
            r.npmrc.len() - 1
        );
    }
    Ok(())
}

pub fn logout() -> Result<()> {
    let st = Style::detect();
    bit_core::account::logout()?;
    println!(" {} logged out", st.green("✓"));
    Ok(())
}

/// This build's version with its id as semver build metadata (`0.1.0+1a2b3c4d5e6f`), the plain version for a build
/// with no id (see build.rs).
pub fn build_version() -> String {
    let v = env!("CARGO_PKG_VERSION");
    match env!("BITX_BUILD_ID") {
        "" => v.to_string(),
        id => format!("{v}+{id}"),
    }
}

pub fn version(json: bool, verbose: bool, build: bool) -> Result<()> {
    let v = env!("CARGO_PKG_VERSION");
    if build {
        println!("{}", build_version());
        return Ok(());
    }
    if !verbose {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({ "bitx": v, "build": env!("BITX_BUILD_ID") })
                )?
            );
        } else {
            println!("{v}");
        }
        return Ok(());
    }
    // --verbose: how this copy was installed, and the command that upgrades it
    let (exe, method) = crate::install_method::current();
    let upgrade = method.upgrade(&crate::install_method::default_installer_dir());
    if json {
        let out = serde_json::json!({
            "bitx": v,
            "build": env!("BITX_BUILD_ID"),
            "binary": exe.display().to_string(),
            "installedBy": method.name(),
            "upgrade": upgrade,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    let st = Style::detect();
    println!("{v}");
    if !env!("BITX_BUILD_ID").is_empty() {
        println!("   {}  {}", st.dim("build       "), env!("BITX_BUILD_ID"));
    }
    println!("   {}  {}", st.dim("binary      "), exe.display());
    println!("   {}  {}", st.dim("installed by"), method.describe());
    println!("   {}  {}", st.dim("upgrade     "), upgrade);
    Ok(())
}

/// The workspace around the current directory, if any: its workspace.jsonc and local scope hold the local configs.
fn config_workspace() -> Option<bit_core::workspace::Workspace> {
    bit_core::workspace::Workspace::find(&std::env::current_dir().ok()?).ok()
}

/// Every config, the local ones over the global; `--origin`: one origin's only, as stored.
pub fn config_list(origin: Option<&str>, json: bool) -> Result<()> {
    let ws = config_workspace();
    let all = match origin {
        Some(o) => bit_core::account::config_store_list(
            bit_core::account::ConfigOrigin::parse(o)?,
            ws.as_ref(),
        )?,
        None => bit_core::account::config_list_layered(ws.as_ref())?,
    };
    let all = bit_core::account::config_for_display(all);
    if json {
        let m: serde_json::Map<String, serde_json::Value> =
            all.into_iter().map(|(k, v)| (k, v.into())).collect();
        println!("{}", serde_json::to_string_pretty(&m)?);
        return Ok(());
    }
    let width = all.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
    for (k, v) in all {
        println!("{k:<width$}  {v}");
    }
    Ok(())
}

/// A config's value (the scope's, else the workspace's, else the global one); a key that isn't set prints
/// nothing, like legacy's `config get`.
pub fn config_get(key: &str) -> Result<()> {
    if let Some(v) = bit_core::account::config_get_layered(key, config_workspace().as_ref())? {
        println!("{v}");
    } else if key == "user.token" {
        // the token bitx authenticates with, wherever it lives (the OS credential store, or the legacy CLI's config
        // when the store is off) - legacy's `bit config get user.token` prints it
        if let Some(t) = bit_core::remote::GlobalConfig::load().token() {
            println!("{t}");
        }
    }
    Ok(())
}

/// Saves a config globally, or with `--local` in the local scope's scope.json, `--local-track` in workspace.jsonc.
pub fn config_set(key: &str, value: &str, local: bool, local_track: bool) -> Result<()> {
    use bit_core::account::ConfigOrigin;
    let origin = if local {
        ConfigOrigin::Scope
    } else if local_track {
        ConfigOrigin::Workspace
    } else {
        ConfigOrigin::Global
    };
    bit_core::account::config_set_in(origin, key, value, config_workspace().as_ref())?;
    println!(" {} {key} set", Style::detect().green("✓"));
    Ok(())
}

/// Deletes a config from `--origin`, else from the first origin that has it.
pub fn config_del(key: &str, origin: Option<&str>) -> Result<()> {
    let origin = origin
        .map(bit_core::account::ConfigOrigin::parse)
        .transpose()?;
    bit_core::account::config_del_in(key, origin, config_workspace().as_ref())?;
    println!(" {} {key} removed", Style::detect().green("✓"));
    Ok(())
}

/// The system's browser on `url`; false when none could be started.
pub(crate) fn open_browser(url: &str) -> bool {
    let (cmd, args): (&str, Vec<&str>) = if cfg!(target_os = "macos") {
        ("open", vec![url])
    } else if cfg!(windows) {
        // not `cmd /c start "" <url>`: cmd splits the line at the URL's `&`, so the browser got only `…?port=8888`
        ("rundll32", vec!["url.dll,FileProtocolHandler", url])
    } else {
        ("xdg-open", vec![url])
    };
    std::process::Command::new(cmd)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}
