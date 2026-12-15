//! AI agents and Bit Cloud MCP on the command line (legacy InitCmd's interactive mode and `--agent`, and the
//! `mcp` commands): which agent instructions and editor configs `bitx init` writes, the prompts of its
//! interactive setup in a Git repository, `bitx mcp setup|rules`. bitx runs no local MCP server: agents
//! connect to Bit Cloud's hosted one (see bit_core::agents).

use bit_core::program::BIT;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use bit_core::agents::{self, CloudEditor};
use bit_core::workspace::init::InitOptions;

use crate::pretty::Style;

/// Where interactive init puts new components (legacy runInteractiveMode).
const INTERACTIVE_DEFAULT_DIRECTORY: &str = "bit-components/{scope}/{name}";
const CI_SETUP_URL: &str =
    "https://bit.dev/docs/getting-started/collaborate/exporting-components#custom-ci/cd-setup";

/// The env choices of interactive init (legacy promptForEnvironment): None, or a generator env.
const ENV_CHOICES: [(Option<&str>, &str); 6] = [
    (None, "None (default)"),
    (Some("bitdev.node/node-env"), "Node.js environment"),
    (Some("bitdev.react/react-env"), "React environment"),
    (Some("bitdev.vue/vue-env"), "Vue environment"),
    (Some("bitdev.angular/angular-env"), "Angular environment"),
    (
        Some("bitdev.symphony/envs/symphony-env"),
        "Symphony environment",
    ),
];

/// `bitx init`'s agent flags.
pub struct InitAgentFlags {
    /// `--agent [type]`: `""` is the default file (AGENTS.md)
    pub agent: Option<String>,
    /// `--mcp <editor>` (bitx's own): interactive init's MCP answer, for scripts
    pub mcp: Option<String>,
    pub skip_interactive: bool,
}

/// The answers of interactive init (legacy InteractiveConfig).
struct Interactive {
    generator: Option<&'static str>,
    external_package_manager: bool,
    editor: Option<CloudEditor>,
}

/// What `bitx init` does for agents, settled before the workspace is written.
pub struct InitAgentSetup {
    /// `init --manifest` or a manifest-mode workspace: no agent instructions or `.mcp.json` unless asked for (`--agent`, `--mcp`)
    pub only_asked: bool,
    agent: Option<String>,
    /// --agent, --mcp or the interactive setup asked for agent files (plain `bitx init` writes none)
    pub requested: bool,
    interactive: Option<Interactive>,
    editor: Option<CloudEditor>,
    /// the instructions file the MCP step wrote
    rules_written: Option<String>,
}

/// `vscode` is GitHub Copilot's editor (legacy's rules editor for Copilot).
fn parse_editor(name: &str) -> Result<CloudEditor> {
    CloudEditor::parse(if name.eq_ignore_ascii_case("vscode") {
        "copilot"
    } else {
        name
    })
}

/// Before the workspace is written (legacy InitCmd.handleInteractiveMode): flags checked, the interactive setup run
/// in a Git repository on a terminal, and the chosen agent connected to Bit Cloud MCP. A failed interactive setup is
/// a warning (init goes on without it); a failed `--mcp` stops init before it writes anything.
pub fn before_init(
    dir: &Path,
    opts: &mut InitOptions,
    flags: &InitAgentFlags,
) -> Result<InitAgentSetup> {
    let agent = flags.agent.clone().filter(|a| !a.is_empty());
    agents::validate_agent(agent.as_deref())?;
    let mcp = flags.mcp.as_deref().map(parse_editor).transpose()?;
    let st = Style::detect();
    let mut interactive = None;
    if mcp.is_none() && runs_interactive(dir, opts, flags) {
        println!(
            "{}\n",
            st.cyan("🔧 Interactive setup for existing Git repository")
        );
        let stdin = std::io::stdin();
        match prompt_all(&mut stdin.lock(), &mut std::io::stdout()).and_then(|i| {
            agents::update_gitignore(dir)?;
            Ok(i)
        }) {
            Ok(i) => interactive = Some(i),
            Err(e) => eprintln!(
                "{}",
                st.yellow(&format!("Warning: Interactive setup failed: {e:#}"))
            ),
        }
    }
    let editor = mcp.or(interactive.as_ref().and_then(|i| i.editor));
    let rules_written = match editor {
        Some(editor) => match connect(dir, editor, &st) {
            Ok(written) => written,
            Err(e) if interactive.is_some() => {
                eprintln!(
                    "{}",
                    st.yellow(&format!("Warning: Interactive setup failed: {e:#}"))
                );
                interactive = None;
                None
            }
            Err(e) => return Err(e),
        },
        None => None,
    };
    let editor = if interactive.is_some() || mcp.is_some() {
        editor
    } else {
        None
    };
    if interactive
        .as_ref()
        .is_some_and(|i| i.external_package_manager)
    {
        opts.external_package_manager = true;
    }
    Ok(InitAgentSetup {
        only_asked: opts.manifest && flags.agent.is_none() && mcp.is_none(),
        requested: flags.agent.is_some() || mcp.is_some() || interactive.is_some(),
        agent,
        interactive,
        editor,
        rules_written,
    })
}

/// Interactive setup runs for a new workspace in a Git repository, on a terminal, unless a flag says what it would ask
/// (legacy's bypass flags; bitx adds --mcp).
fn runs_interactive(dir: &Path, opts: &InitOptions, flags: &InitAgentFlags) -> bool {
    !(opts.reset
        || opts.reset_new
        || opts.reset_hard
        || opts.standalone
        || opts.external_package_manager
        || opts.manifest
        || flags.skip_interactive)
        && dir.join(".git").exists()
        && !dir.join(bit_core::workspace::WORKSPACE_JSONC).exists()
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
}

/// Bit Cloud MCP in the editor's config and the agent instructions it loads, said as legacy does. The instructions
/// file written, if any.
/// (init never modifies an editor config or agent file the workspace already has: it's left as it is, and said how
/// to add Bit Cloud MCP to it)
fn connect(dir: &Path, editor: CloudEditor, st: &Style) -> Result<Option<String>> {
    println!(
        "\n{}",
        st.cyan(&format!(
            "Connecting Bit Cloud MCP to {}...",
            editor.display_name()
        ))
    );
    match agents::create_cloud_mcp_config(editor, dir)? {
        Some(_) => println!(
            "{} {}",
            st.green("✓"),
            st.green(&format!(
                "Bit Cloud MCP connected to {}",
                editor.display_name()
            ))
        ),
        None => println!(
            "   {}",
            st.dim(&format!(
                "{} exists: left as it is ({BIT} mcp setup {} adds Bit Cloud MCP to it)",
                shown(&editor.config_path(dir), dir),
                editor.key()
            ))
        ),
    }
    agents::create_mcp_agent_rules(editor, dir)
}

/// After the workspace is written (legacy HostInitializerMain.init and generateInitMessage): a new workspace gets the
/// interactive answers in workspace.jsonc, the agent instructions file (not in a Git repository) and `.mcp.json`
/// (unless the interactive setup said no to MCP); then what was written, and the interactive summary.
pub fn after_init(dir: &Path, created: bool, setup: &InitAgentSetup) -> Result<()> {
    let st = Style::detect();
    let mut agent_file = None;
    let mut mcp_file = None;
    // bitx's own projects (Bit's runtime, templates, previews under ~/.bitx) aren't anyone's workspace: no agent files
    let own_dir = {
        let bitx = bit_core::platform::bitx_dir();
        dir.starts_with(&bitx)
            || dir
                .canonicalize()
                .is_ok_and(|d| bitx.canonicalize().is_ok_and(|b| d.starts_with(b)))
    };
    if created && !own_dir && !setup.only_asked {
        if let Some(i) = &setup.interactive {
            apply_interactive(dir, i)?;
        }
        // every new workspace, as legacy's init (HostInitializerMain.init): the agent instructions (not in a Git
        // repository) and `.mcp.json`. A clone doesn't come through here (legacy skips both for it).
        {
            // (never fails init: legacy ignores a file it can't write)
            agent_file = agents::write_agent_instructions(dir, setup.agent.as_deref(), false)
                .ok()
                .flatten();
            let opted_out = setup
                .interactive
                .as_ref()
                .is_some_and(|i| i.editor.is_none());
            if !opted_out {
                // (only when the repository has none: an existing .mcp.json is never modified by init)
                mcp_file = agents::create_cloud_mcp_config(CloudEditor::ClaudeCode, dir)
                    .ok()
                    .flatten()
                    .map(|_| ".mcp.json");
            }
        }
    }
    if let Some(f) = setup.rules_written.as_deref().or(agent_file.as_deref()) {
        println!(
            "   Created {} — instructions for AI agents working in this workspace",
            st.cyan(f)
        );
    }
    if let Some(f) = mcp_file {
        println!(
            "   Created {} — Bit Cloud MCP for AI agents (picked up by Claude Code, Visual Studio)",
            st.cyan(f)
        );
    }
    let Some(i) = &setup.interactive else {
        if let Some(editor) = setup.editor {
            print_connected(editor, &st);
        }
        return Ok(());
    };
    println!("\n {}", st.bold("Additional Information"));
    println!(
        "   Components will be created in: {}",
        st.cyan(INTERACTIVE_DEFAULT_DIRECTORY)
    );
    println!("   For CI/CD setup, visit: {CI_SETUP_URL}");
    if let Some(env) = i.generator {
        println!("   Environment: {}", st.cyan(env));
    }
    if let Some(editor) = setup.editor {
        print_connected(editor, &st);
    }
    if i.external_package_manager {
        println!("   External package manager mode enabled");
        println!(
            "   Run {} (or {}/{}) to install dependencies",
            st.cyan("pnpm install"),
            st.cyan("yarn install"),
            st.cyan("npm install")
        );
    } else if i.generator.is_some() {
        println!(
            "   Run {} to install dependencies",
            st.cyan(bit_core::cmds!("{BIT} install"))
        );
    }
    Ok(())
}

fn print_connected(editor: CloudEditor, st: &Style) {
    println!(
        "   Bit Cloud MCP connected to: {}",
        st.cyan(editor.display_name())
    );
    println!("   {}", verify_hint(editor, st));
}

/// The interactive answers in the new workspace.jsonc: components under bit-components/, the env's generator.
fn apply_interactive(dir: &Path, i: &Interactive) -> Result<()> {
    use bit_core::workspace::jsonc::set_value;
    let path = dir.join(bit_core::workspace::WORKSPACE_JSONC);
    let mut src = std::fs::read_to_string(&path)?;
    src = set_value(
        &src,
        &["teambit.workspace/workspace", "defaultDirectory"],
        &INTERACTIVE_DEFAULT_DIRECTORY.into(),
    )?;
    if let Some(env) = i.generator {
        src = set_value(
            &src,
            &["teambit.generator/generator", "envs"],
            &serde_json::json!([env]),
        )?;
    }
    std::fs::write(path, src)?;
    Ok(())
}

/// How to check the connection in the agent, where its OAuth sign-in starts (legacy getMcpVerifyHint).
fn verify_hint(editor: CloudEditor, st: &Style) -> String {
    match editor {
        CloudEditor::ClaudeCode => format!(
            "Run {} in Claude Code to verify the connection and authenticate",
            st.cyan("/mcp")
        ),
        CloudEditor::Cursor => format!(
            "Open {} to verify the connection and authenticate",
            st.cyan("Cursor Settings → MCP")
        ),
        CloudEditor::Windsurf => format!(
            "Open {} to verify the connection and authenticate",
            st.cyan("Windsurf Settings → MCP")
        ),
        CloudEditor::Copilot => format!(
            "Run {} from the VS Code command palette to verify the connection",
            st.cyan("MCP: List Servers")
        ),
        CloudEditor::Codex => {
            "Restart Codex to load the MCP server; it will prompt for authentication on first use"
                .to_string()
        }
    }
}

/// The three questions of legacy runInteractiveMode: env, package manager, Bit Cloud MCP.
fn prompt_all(input: &mut dyn BufRead, out: &mut dyn Write) -> Result<Interactive> {
    let labels: Vec<&str> = ENV_CHOICES.iter().map(|(_, l)| *l).collect();
    let generator = ENV_CHOICES[select(
        input,
        out,
        "Which environment would you like to use?",
        &labels,
    )?]
    .0;
    let external_package_manager = toggle(
        input,
        out,
        "Would you like to use your own package manager (npm/yarn/pnpm) instead of Bit?",
    )?;
    let editor = if toggle(
        input,
        out,
        "Would you like to connect Bit Cloud MCP to an AI coding agent?",
    )? {
        let labels: Vec<&str> = CloudEditor::ALL.iter().map(|e| e.display_name()).collect();
        Some(
            CloudEditor::ALL[select(
                input,
                out,
                "Which agent would you like to configure?",
                &labels,
            )?],
        )
    } else {
        None
    };
    Ok(Interactive {
        generator,
        external_package_manager,
        editor,
    })
}

/// One line of the user's answer; end of input is a canceled prompt (legacy's Ctrl+C).
fn read_answer(input: &mut dyn BufRead) -> Result<String> {
    let mut line = String::new();
    if input.read_line(&mut line)? == 0 {
        bail!("The prompt has been canceled");
    }
    Ok(line.trim().to_ascii_lowercase())
}

/// A numbered choice; Enter takes the first. Asked again on an answer that isn't one.
fn select(
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    question: &str,
    choices: &[&str],
) -> Result<usize> {
    let st = Style::detect();
    writeln!(out, " {} {question}", st.yellow("?"))?;
    for (i, c) in choices.iter().enumerate() {
        writeln!(out, "   {}. {c}", i + 1)?;
    }
    loop {
        write!(out, "   choose 1-{} [1]: ", choices.len())?;
        out.flush()?;
        let answer = read_answer(input)?;
        if answer.is_empty() {
            return Ok(0);
        }
        if let Some(i) = answer
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .filter(|i| *i < choices.len())
        {
            return Ok(i);
        }
    }
}

/// A yes/no question, no by default (legacy's toggle starts on No). Asked again on another answer.
fn toggle(input: &mut dyn BufRead, out: &mut dyn Write, question: &str) -> Result<bool> {
    let st = Style::detect();
    loop {
        write!(out, " {} {question} [y/N] ", st.yellow("?"))?;
        out.flush()?;
        match read_answer(input)?.as_str() {
            "y" | "yes" => return Ok(true),
            "" | "n" | "no" => return Ok(false),
            _ => {}
        }
    }
}

/// Where `mcp setup|rules` write: the workspace's root, else the current directory.
fn target_dir() -> Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    Ok(bit_core::workspace::Workspace::find(&cwd)
        .map(|ws| ws.root)
        .unwrap_or(cwd))
}

/// A path to show: relative to `dir` when inside it, `~/…` in the home directory.
fn shown(path: &Path, dir: &Path) -> String {
    // (relative paths with '/' on Windows too, like the rest of the setup's messages: .cursor/mcp.json)
    if let Ok(rel) = path.strip_prefix(dir) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    match path.strip_prefix(bit_core::platform::home_dir()) {
        Ok(rel) => format!("~/{}", rel.to_string_lossy().replace('\\', "/")),
        Err(_) => path.display().to_string(),
    }
}

/// `bitx mcp setup [editor]` (legacy's Cloud MCP step of interactive init, for an existing workspace): the
/// editor's config gets the bit-cloud server, the workspace the agent instructions it loads.
pub fn setup(editor: &str) -> Result<()> {
    let editor = parse_editor(editor)?;
    let dir = target_dir()?;
    let st = Style::detect();
    let config = agents::setup_cloud_mcp(editor, &dir)?;
    println!(
        "{} {}",
        st.green("✓"),
        st.green(&format!(
            "Bit Cloud MCP connected to {}",
            editor.display_name()
        ))
    );
    println!(
        "   Configuration written to: {}",
        st.cyan(&shown(&config, &dir))
    );
    match agents::write_mcp_agent_rules(editor, &dir)? {
        Some(f) => println!(
            "   Created {} — instructions for AI agents working in this workspace",
            st.cyan(&f)
        ),
        None => println!(
            "   {}",
            st.dim(
                "the workspace has agent instructions already (AGENTS.md): left them as they are"
            )
        ),
    }
    println!("   {}", verify_hint(editor, &st));
    Ok(())
}

/// `bitx mcp rules [editor]`: the agent instructions an editor connected to Bit Cloud MCP loads (as setup and
/// interactive init write them), or with `--print` their content.
pub fn rules(editor: &str, print: bool) -> Result<()> {
    let editor = parse_editor(editor)?;
    let dir = target_dir()?;
    if print {
        print!("{}", agents::agents_template(&dir));
        return Ok(());
    }
    let st = Style::detect();
    match agents::write_mcp_agent_rules(editor, &dir)? {
        Some(f) => {
            println!(
                "{} {}",
                st.green("✓"),
                st.green(&format!(
                    "Successfully wrote {} Bit MCP rules file (workspace)",
                    editor.display_name()
                ))
            );
            println!("   File written to: {}", st.cyan(&f));
        }
        None => println!(
            " {} the workspace has agent instructions already (AGENTS.md): left them as they are",
            st.dim("·")
        ),
    }
    Ok(())
}

/// What bitx offers instead of legacy's local stdio MCP server.
pub fn no_local_server() -> &'static str {
    bit_core::cmds!("bitx doesn't run a local MCP server: AI agents connect to Bit Cloud's hosted MCP server at https://mcp.bit.cloud/mcp.\n\
connect one with:\n  {BIT} mcp setup <editor>   (claude-code, codex, cursor, windsurf, copilot)\n\
and write its agent instructions with `{BIT} mcp rules <editor>`. see https://bit.cloud/docs/connect")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answers(text: &str) -> Result<Interactive> {
        prompt_all(
            &mut std::io::Cursor::new(text.as_bytes().to_vec()),
            &mut Vec::new(),
        )
    }

    #[test]
    fn defaults_on_enter() {
        let i = answers("\n\n\n").unwrap();
        assert_eq!(
            (i.generator, i.external_package_manager, i.editor),
            (None, false, None)
        );
    }

    #[test]
    fn choices_and_retries() {
        let i = answers("3\nyes\ny\n9\nx\n3\n").unwrap();
        assert_eq!(
            (i.generator, i.external_package_manager, i.editor),
            (
                Some("bitdev.react/react-env"),
                true,
                Some(CloudEditor::Cursor)
            )
        );
    }

    #[test]
    fn end_of_input_cancels() {
        assert_eq!(
            answers("1\n").err().unwrap().to_string(),
            "The prompt has been canceled"
        );
    }
}
