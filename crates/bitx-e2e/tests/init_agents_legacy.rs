//! AI agents in `bitx init` and `bitx mcp` (legacy's `mcp-server` name too): legacy's `bit init --agent [type]`, the Bit Cloud MCP step of its
//! interactive mode (scopes/harmony/host-initializer: init-cmd.ts, host-initializer.main.runtime.ts) and the Cloud
//! MCP configs of components/mcp/mcp-config-writer (its mcp-config-writer.spec.ts cases are bit-core's unit tests;
//! here they run through the commands). bitx's own: `init --mcp <editor>` (the interactive MCP answer, for
//! scripts), `mcp-server setup|rules` writing the Cloud MCP setup (bitx runs no local stdio MCP server).
//! Nothing contacts mcp.bit.cloud: these only write files.

use crate::common;

use common::*;
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

const URL: &str = "https://mcp.bit.cloud/mcp";
const DEFAULT_MCP_JSON: &str = "{\n  \"mcpServers\": {\n    \"bit-cloud\": {\n      \"type\": \"http\",\n      \"url\": \"https://mcp.bit.cloud/mcp\"\n    }\n  }\n}";
const AGENTS_TEMPLATE: &str = include_str!("../../bit-core/templates/agents-template.md");
const AGENTS_TEMPLATE_GIT: &str = include_str!("../../bit-core/templates/agents-template-git.md");

/// A case whose workspace directory is empty (no `init` run yet).
fn bare() -> Helper {
    let h = Helper::new();
    for e in fs::read_dir(&h.ws).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            fs::remove_dir_all(p).unwrap();
        } else {
            fs::remove_file(p).unwrap();
        }
    }
    h
}

fn git_init(h: &Helper) {
    let ok = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&h.ws)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .status()
        .unwrap();
    assert!(ok.success(), "git init failed");
}

fn read_json(h: &Helper, rel: &str) -> Value {
    serde_json::from_str(&h.read(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn codex_config(h: &Helper) -> std::path::PathBuf {
    h.root.join("home").join(".codex").join("config.toml")
}

// ---------------------------------------------------------------------------------------------------------------
// --agent

/// `bit init --agent`: AGENTS.md (the lanes workflow template outside Git) and the baseline .mcp.json.
#[test]
fn agent_default_writes_agents_md_and_mcp_json() {
    let h = bare();
    let out = h.bit("init --bitmap --agent");
    assert_eq!(h.read("AGENTS.md"), AGENTS_TEMPLATE);
    assert_eq!(h.read(".mcp.json"), DEFAULT_MCP_JSON);
    assert!(out.contains("Created AGENTS.md"), "{out}");
    assert!(out.contains("Created .mcp.json"), "{out}");
}

/// `--agent claude|cursor|copilot`: legacy AGENT_FILE_MAP, Cursor's file with its frontmatter.
#[test]
fn agent_types_write_their_files() {
    for (agent, file, prefix) in [
        ("claude", "CLAUDE.md", ""),
        (
            "cursor",
            ".cursor/rules/bit.mdc",
            "---\ndescription: Bit workspace instructions\nalwaysApply: true\n---\n\n",
        ),
        ("copilot", ".github/copilot-instructions.md", ""),
    ] {
        let h = bare();
        h.bit(&format!("init --bitmap --agent {agent}"));
        assert_eq!(
            h.read(file),
            format!("{prefix}{AGENTS_TEMPLATE}"),
            "{agent}"
        );
        assert!(!h.path("AGENTS.md").exists(), "{agent}");
        assert!(h.path(".mcp.json").is_file(), "{agent}");
    }
}

/// An unknown `--agent` value is an error, before anything is written.
#[test]
fn agent_unknown_type_fails() {
    let h = bare();
    let out = h.fails("init --bitmap --agent vim");
    assert!(
        out.contains("unknown --agent value \"vim\". supported values: claude, cursor, copilot"),
        "{out}"
    );
    assert!(!h.path("workspace.jsonc").exists());
}

/// Agent instructions and an .mcp.json already there: init modifies neither (bitx's rule, unlike legacy's merge - a
/// repository's .mcp.json is often tracked, the team's servers in it).
#[test]
fn agent_existing_instructions_kept() {
    let h = bare();
    h.write("AGENTS.md", "mine");
    h.write(".mcp.json", r#"{"mcpServers":{"other":{"command":"x"}}}"#);
    let out = h.bit("init --bitmap --agent claude");
    assert_eq!(h.read("AGENTS.md"), "mine");
    assert!(!h.path("CLAUDE.md").exists());
    assert_eq!(
        h.read(".mcp.json"),
        r#"{"mcpServers":{"other":{"command":"x"}}}"#
    );
    assert!(!out.contains("Created .mcp.json"), "{out}");
}

/// A git repository with a tracked .mcp.json and agent rules: `init --mcp` leaves them byte for byte, and says how to
/// add Bit Cloud MCP to the config.
#[test]
fn init_leaves_a_tracked_mcp_json_and_agent_rules() {
    let h = bare();
    git_init(&h);
    let mcp = "{\n  \"mcpServers\": {\n    \"team\": { \"command\": \"x\" }\n  }\n}\n";
    h.write(".mcp.json", mcp);
    h.write(".claude/rules/bit.md", "our rules\n");
    let git = |args: &[&str]| {
        assert!(Command::new("git")
            .current_dir(&h.ws)
            .args(args)
            .output()
            .unwrap()
            .status
            .success())
    };
    git(&["add", ".mcp.json", ".claude/rules/bit.md"]);
    let out = h.bit("init --bitmap --mcp claude-code");
    assert_eq!(h.read(".mcp.json"), mcp);
    assert_eq!(h.read(".claude/rules/bit.md"), "our rules\n");
    assert!(
        out.contains(
            ".mcp.json exists: left as it is (bitx mcp setup claude-code adds Bit Cloud MCP to it)"
        ),
        "{out}"
    );
    let status = Command::new("git")
        .current_dir(&h.ws)
        .args(["status", "--porcelain", ".mcp.json", ".claude"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&status.stdout),
        "A  .claude/rules/bit.md\nA  .mcp.json\n"
    );
}

/// In a Git repository the agent file comes from the interactive flow, not `--agent` (legacy writeAgentInstructions'
/// git guard); .mcp.json is still written.
#[test]
fn agent_in_git_repo_writes_only_mcp_json() {
    let h = bare();
    git_init(&h);
    h.bit("init --bitmap --skip-interactive --agent claude");
    assert!(!h.path("CLAUDE.md").exists());
    assert_eq!(h.read(".mcp.json"), DEFAULT_MCP_JSON);
}

/// Re-initializing an existing workspace writes no agent files (legacy: only a created workspace gets them).
#[test]
fn agent_on_reinit_writes_nothing() {
    let h = Helper::new();
    // (the workspace's own init wrote them, as legacy's every new workspace gets them)
    std::fs::remove_file(h.path("AGENTS.md")).unwrap();
    std::fs::remove_file(h.path(".mcp.json")).unwrap();
    h.bit("init --agent");
    assert!(!h.path("AGENTS.md").exists());
    assert!(!h.path(".mcp.json").exists());
}

// ---------------------------------------------------------------------------------------------------------------
// init --mcp <editor>: interactive init's MCP answer without the prompt

/// Each Cloud MCP editor: its config file and entry shape, the instructions file it loads, the verify hint.
#[test]
fn mcp_flag_each_editor() {
    for (editor, config, servers, entry, rules, prefix, hint) in [
        (
            "claude-code",
            ".mcp.json",
            "mcpServers",
            json!({ "type": "http", "url": URL }),
            ".claude/rules/bit.md",
            "",
            "Run /mcp in Claude Code",
        ),
        (
            "cursor",
            ".cursor/mcp.json",
            "mcpServers",
            json!({ "url": URL }),
            ".cursor/rules/bit.rules.mdc",
            "---\ndescription: Bit MCP Agent Instructions\nalwaysApply: true\n---\n\n",
            "Cursor Settings → MCP",
        ),
        (
            "windsurf",
            ".windsurf/mcp.json",
            "mcpServers",
            json!({ "serverUrl": URL }),
            "AGENTS.md",
            "",
            "Windsurf Settings → MCP",
        ),
        (
            "copilot",
            ".vscode/mcp.json",
            "servers",
            json!({ "type": "http", "url": URL }),
            ".github/instructions/bit.instructions.md",
            "---\napplyTo: '**'\n---\n\n",
            "MCP: List Servers",
        ),
    ] {
        let h = bare();
        git_init(&h);
        let out = h.bit(&format!("init --bitmap --mcp {editor}"));
        assert_eq!(
            read_json(&h, config)[servers]["bit-cloud"],
            entry,
            "{editor}"
        );
        assert_eq!(
            h.read(rules),
            format!("{prefix}{AGENTS_TEMPLATE_GIT}"),
            "{editor}"
        );
        assert!(
            out.contains("Bit Cloud MCP connected to"),
            "{editor}: {out}"
        );
        assert!(out.contains(hint), "{editor}: {out}");
        // the baseline .mcp.json too (legacy writes it unless MCP was declined)
        assert!(
            read_json(&h, ".mcp.json")["mcpServers"]["bit-cloud"].is_object(),
            "{editor}"
        );
    }
}

/// Codex: a TOML table in the global ~/.codex/config.toml, appended to what's there, once.
#[test]
fn mcp_flag_codex_appends_toml_once() {
    let h = bare();
    git_init(&h);
    fs::create_dir_all(codex_config(&h).parent().unwrap()).unwrap();
    fs::write(
        codex_config(&h),
        "model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"x\"",
    )
    .unwrap();
    let out = h.bit("init --bitmap --mcp codex");
    let expected = format!("model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"x\"\n\n[mcp_servers.bit-cloud]\nurl = \"{URL}\"\n");
    assert_eq!(fs::read_to_string(codex_config(&h)).unwrap(), expected);
    assert_eq!(h.read("AGENTS.md"), AGENTS_TEMPLATE_GIT);
    assert!(out.contains("Restart Codex"), "{out}");
    // a second setup leaves it as it is
    h.bit("mcp-server setup codex");
    assert_eq!(fs::read_to_string(codex_config(&h)).unwrap(), expected);
}

/// The editor's existing config is never modified by init; `mcp setup` (asked for explicitly) merges into it: the
/// user's other servers and keys stay, a stale bit-cloud entry is replaced.
#[test]
fn mcp_flag_leaves_existing_config_and_setup_merges() {
    let h = bare();
    git_init(&h);
    let existing = r#"{"inputs":[],"servers":{"bit-cloud":{"url":"http://old"},"github":{"type":"http","url":"https://api.githubcopilot.com/mcp/"}}}"#;
    h.write(".vscode/mcp.json", existing);
    h.bit("init --bitmap --mcp copilot");
    assert_eq!(h.read(".vscode/mcp.json"), existing);
    h.bit("mcp setup copilot");
    let cfg = read_json(&h, ".vscode/mcp.json");
    assert_eq!(cfg["inputs"], json!([]));
    assert_eq!(
        cfg["servers"]["github"],
        json!({ "type": "http", "url": "https://api.githubcopilot.com/mcp/" })
    );
    assert_eq!(
        cfg["servers"]["bit-cloud"],
        json!({ "type": "http", "url": URL })
    );
    let keys: Vec<&String> = cfg["servers"].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["bit-cloud", "github"], "the order kept");
}

/// An editor config that isn't JSON is never touched: init leaves it and goes on.
#[test]
fn mcp_flag_unparsable_config_is_left_alone() {
    let h = bare();
    h.write(".cursor/mcp.json", "{ not json");
    h.bit("init --bitmap --mcp cursor");
    assert_eq!(h.read(".cursor/mcp.json"), "{ not json");
    assert!(h.path("workspace.jsonc").exists());
}

/// An unknown editor is legacy's setupCloudMcp error.
#[test]
fn mcp_flag_unknown_editor_fails() {
    let h = bare();
    let out = h.fails("init --bitmap --mcp emacs");
    assert!(out.contains("Editor \"emacs\" is not supported for Cloud MCP. Supported: claude-code, codex, cursor, windsurf, copilot"), "{out}");
    assert!(!h.path("workspace.jsonc").exists());
}

/// Outside Git too; the rules file and the --agent file both written (each its own target).
#[test]
fn mcp_flag_with_agent_outside_git() {
    let h = bare();
    h.bit("init --bitmap --mcp claude-code --agent cursor");
    assert_eq!(h.read(".claude/rules/bit.md"), AGENTS_TEMPLATE);
    assert!(h.path(".cursor/rules/bit.mdc").is_file());
    assert_eq!(
        read_json(&h, ".mcp.json")["mcpServers"]["bit-cloud"],
        json!({ "type": "http", "url": URL })
    );
}

// ---------------------------------------------------------------------------------------------------------------
// mcp-server setup | rules | start

/// `mcp-server setup <editor>` in an existing workspace (any directory of it: the files go to its root).
#[test]
fn mcp_server_setup_in_workspace() {
    let h = Helper::new();
    h.write("sub/x.txt", "");
    let r = Command::new(bin())
        .current_dir(h.path("sub"))
        .args(["mcp-server", "setup", "Cursor"])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap();
    let out = strip_ansi(&String::from_utf8_lossy(&r.stdout));
    assert!(
        r.status.success(),
        "{out}{}",
        String::from_utf8_lossy(&r.stderr)
    );
    assert_eq!(
        read_json(&h, ".cursor/mcp.json"),
        json!({ "mcpServers": { "bit-cloud": { "url": URL } } })
    );
    assert!(h
        .read(".cursor/rules/bit.rules.mdc")
        .ends_with(AGENTS_TEMPLATE));
    assert!(
        out.contains("Bit Cloud MCP connected to Cursor")
            && out.contains("Configuration written to: .cursor/mcp.json"),
        "{out}"
    );
    assert!(!h.path("sub/.cursor").exists());
}

/// `setup` with no editor: legacy's default, vscode (GitHub Copilot's .vscode/mcp.json).
#[test]
fn mcp_server_setup_defaults_to_vscode() {
    let h = Helper::new();
    h.bit("mcp setup");
    assert_eq!(
        read_json(&h, ".vscode/mcp.json")["servers"]["bit-cloud"],
        json!({ "type": "http", "url": URL })
    );
    assert!(h
        .read(".github/instructions/bit.instructions.md")
        .starts_with("---\napplyTo: '**'\n---\n\n"));
}

/// `setup windsurf` keeps an existing AGENTS.md (and says so).
#[test]
fn mcp_server_setup_keeps_existing_agents_md() {
    let h = Helper::new();
    h.write("AGENTS.md", "mine");
    let out = h.bit("mcp-server setup windsurf");
    assert_eq!(h.read("AGENTS.md"), "mine");
    assert!(out.contains("agent instructions already"), "{out}");
    assert_eq!(
        read_json(&h, ".windsurf/mcp.json")["mcpServers"]["bit-cloud"],
        json!({ "serverUrl": URL })
    );
}

/// `mcp-server rules <editor>`: the instructions alone (no config); `--print` writes nothing.
#[test]
fn mcp_server_rules() {
    let h = Helper::new();
    // the new workspace's .mcp.json (as legacy's init writes) out of the way: rules alone must not write one
    std::fs::remove_file(h.path(".mcp.json")).unwrap();
    let out = h.bit("mcp rules claude-code");
    assert_eq!(h.read(".claude/rules/bit.md"), AGENTS_TEMPLATE);
    assert!(
        out.contains("File written to: .claude/rules/bit.md"),
        "{out}"
    );
    assert!(!h.path(".mcp.json").exists());
    h.bit("mcp-server rules");
    assert!(h.path(".github/instructions/bit.instructions.md").is_file());
    let printed = h.bit("mcp-server rules cursor --print");
    assert_eq!(printed, AGENTS_TEMPLATE);
    assert!(!h.path(".cursor").exists());
    assert!(h
        .fails("mcp-server rules emacs")
        .contains("not supported for Cloud MCP"));
}

/// No local MCP server: `mcp-server` explains and points to the hosted one; `start` fails with that.
#[test]
fn mcp_server_has_no_local_server() {
    let h = Helper::new();
    let out = h.bit("mcp-server");
    assert!(
        out.contains("doesn't run a local MCP server")
            && out.contains(URL)
            && out.contains("bitx mcp setup <editor>"),
        "{out}"
    );
    let out = h.fails("mcp-server start --consumer-project");
    assert!(
        out.contains("doesn't run a local MCP server") && out.contains(URL),
        "{out}"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// interactive mode: a Git repository, on a terminal (a pseudo-terminal from script(1))

/// `bitx init <args>` on a pseudo-terminal, the answers typed in; its output.
fn init_on_tty(h: &Helper, args: &str, answers: &str) -> Option<String> {
    let bin = bin();
    let mut cmd = Command::new("script");
    if cfg!(target_os = "macos") {
        cmd.args(["-q", "/dev/null"])
            .arg(&bin)
            .arg("init")
            .args(args.split_whitespace());
    } else {
        cmd.args([
            "-qec",
            &format!("{} init {args}", bin.display()),
            "/dev/null",
        ]);
    }
    let child = cmd
        .current_dir(&h.ws)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut child) = child else { return None };
    // stdin stays open until bitx is done: script(1) would type its end as ^D, which may reach the terminal first
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(answers.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    drop(stdin);
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Some(strip_ansi(&String::from_utf8_lossy(&out.stdout)))
}

/// legacy 'interactive mode' > 'should run interactive mode by default in git repository', and its answers applied:
/// the env's generator, components under bit-components/, Claude Code connected (config, rules), .gitignore.
#[test]
fn interactive_connects_chosen_agent() {
    let h = bare();
    git_init(&h);
    let Some(out) = init_on_tty(&h, "--bitmap", "2\nn\ny\n1\n") else {
        return;
    };
    assert!(
        out.contains("Interactive setup for existing Git repository"),
        "{out}"
    );
    assert!(
        out.contains("Bit Cloud MCP connected to: Claude Code")
            && out.contains("Run /mcp in Claude Code"),
        "{out}"
    );
    assert_eq!(h.read(".claude/rules/bit.md"), AGENTS_TEMPLATE_GIT);
    assert_eq!(
        read_json(&h, ".mcp.json"),
        serde_json::from_str::<Value>(DEFAULT_MCP_JSON).unwrap()
    );
    let ws = h.read("workspace.jsonc");
    assert!(
        ws.contains("\"defaultDirectory\": \"bit-components/{scope}/{name}\""),
        "{ws}"
    );
    assert!(ws.contains("\"envs\": [\"bitdev.node/node-env\"]"), "{ws}");
    assert!(h.read(".gitignore").starts_with("# Bit\n.bit\n"));
    assert!(
        !h.path("AGENTS.md").exists(),
        "a Git repository's AGENTS.md comes from the MCP step only"
    );
    h.bit("status");
}

/// Declining MCP: no editor config, no .mcp.json (legacy skipDefaultMcp); external package manager mode on.
#[test]
fn interactive_declined_mcp_writes_no_mcp_json() {
    let h = bare();
    git_init(&h);
    let Some(out) = init_on_tty(&h, "--bitmap", "\ny\nn\n") else {
        return;
    };
    assert!(
        out.contains("External package manager mode enabled"),
        "{out}"
    );
    assert!(!h.path(".mcp.json").exists());
    assert!(!h.path(".claude").exists());
    assert!(h
        .read("workspace.jsonc")
        .contains("\"externalPackageManager\": true"));
    assert!(h.path(".gitignore").is_file());
}

/// `--skip-interactive` (and `--mcp`) on a terminal: no prompt.
#[test]
fn interactive_skipped_by_flags() {
    for args in ["--bitmap --skip-interactive", "--bitmap --mcp cursor"] {
        let h = bare();
        git_init(&h);
        let Some(out) = init_on_tty(&h, args, "") else {
            return;
        };
        assert!(!out.contains("Interactive setup"), "{args}: {out}");
        assert!(h.path("workspace.jsonc").is_file(), "{args}");
        assert!(!h.path(".gitignore").exists(), "{args}");
    }
}

/// A new workspace gets the agent instructions and `.mcp.json` without being asked (legacy's HostInitializerMain.init).
#[test]
fn plain_init_writes_the_agent_files() {
    let h = Helper::new();
    assert!(h.path("AGENTS.md").is_file());
    assert_eq!(h.read(".mcp.json"), DEFAULT_MCP_JSON);
}

/// bitx's own projects under ~/.bitx (Bit's runtime, templates) get no agent files from their init.
#[test]
fn init_under_bitx_dir_writes_no_agent_files() {
    let h = Helper::new();
    let own = h.root.join("home/.bitx/runtime/probe");
    std::fs::create_dir_all(&own).unwrap();
    let out = Command::new(bin())
        .current_dir(&own)
        .args(["init", "--skip-interactive"])
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .env("CI", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!own.join("AGENTS.md").exists() && !own.join(".mcp.json").exists());
}

/// A repository with packages (manifest mode): plain `init` writes none of the user's files - no agent instructions,
/// no .mcp.json (as `init --manifest`; `--agent` / `--mcp` still write them) - and lists each package under the id
/// `status` shows (`@slice/oven` → `slice.general/oven`: bit.cloud's mapping of an owner-only npm name to the owner's
/// default scope, as no defaultScope is set explicitly).
#[test]
fn manifest_mode_init_writes_no_agent_files_and_lists_status_ids() {
    let h = bare();
    git_init(&h);
    h.write("package.json", r#"{"name":"slice-kitchen","private":true}"#);
    h.write("pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    h.write(
        "packages/oven/package.json",
        r#"{"name":"@slice/oven","version":"2.3.0","main":"src/index.ts"}"#,
    );
    h.write("packages/oven/src/index.ts", "export const heat = 1;\n");
    let out = h.bit("init --skip-interactive");
    assert!(out.contains("1 component from manifests"), "{out}");
    assert!(out.contains("+ slice.general/oven"), "{out}");
    assert!(!h.path(".mcp.json").exists(), "{out}");
    assert!(
        !h.path("AGENTS.md").exists() && !h.path("CLAUDE.md").exists(),
        "{out}"
    );
    assert!(!out.contains("Created"), "{out}");
}
