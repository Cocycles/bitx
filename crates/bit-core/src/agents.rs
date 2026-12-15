//! AI agents in a workspace (legacy HostInitializerMain + McpConfigWriter's Cloud MCP part): the agent instructions
//! file (`AGENTS.md`, `CLAUDE.md`, …) and the editor configs that connect an agent to Bit Cloud's hosted MCP server
//! (`https://mcp.bit.cloud/mcp`, HTTP transport: no local process). Configs are merged into what the editor already
//! has - the user's other servers stay. Nothing here contacts the server.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};

pub const BIT_CLOUD_MCP_URL: &str = "https://mcp.bit.cloud/mcp";
pub const BIT_CLOUD_SERVER_NAME: &str = "bit-cloud";

const AGENTS_TEMPLATE: &str = include_str!("../templates/agents-template.md");
const AGENTS_TEMPLATE_GIT: &str = include_str!("../templates/agents-template-git.md");

/// Agent instructions files and directories: one of them there means the workspace already has instructions
/// (legacy ALL_AGENT_FILES).
const EXISTING_AGENT_FILES: [&str; 5] = [
    "AGENTS.md",
    "CLAUDE.md",
    ".cursorrules",
    ".cursor/rules",
    ".github/copilot-instructions.md",
];

/// `--agent <type>`'s targets (legacy AGENT_FILE_MAP); none: `AGENTS.md`.
const AGENT_FILE_MAP: [(&str, &str); 3] = [
    ("claude", "CLAUDE.md"),
    ("cursor", ".cursor/rules/bit.mdc"),
    ("copilot", ".github/copilot-instructions.md"),
];

/// An AI coding agent Bit Cloud MCP can be connected to (legacy CloudMcpEditor).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudEditor {
    ClaudeCode,
    Codex,
    Cursor,
    Windsurf,
    Copilot,
}

impl CloudEditor {
    /// In legacy's prompt order.
    pub const ALL: [CloudEditor; 5] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::Cursor,
        Self::Windsurf,
        Self::Copilot,
    ];

    /// The editor named (any case); legacy's error otherwise.
    pub fn parse(name: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|e| e.key() == name.to_ascii_lowercase())
            .ok_or_else(|| {
                let supported: Vec<&str> = Self::ALL.iter().map(|e| e.key()).collect();
                anyhow!(
                    "Editor \"{name}\" is not supported for Cloud MCP. Supported: {}",
                    supported.join(", ")
                )
            })
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
            Self::Copilot => "copilot",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Cursor => "Cursor",
            Self::Windsurf => "Windsurf",
            Self::Copilot => "GitHub Copilot",
        }
    }

    /// The config file the editor reads its MCP servers from: the workspace's, except Codex's (global only).
    pub fn config_path(self, dir: &Path) -> PathBuf {
        match self {
            Self::ClaudeCode => dir.join(".mcp.json"),
            Self::Cursor => dir.join(".cursor").join("mcp.json"),
            Self::Windsurf => dir.join(".windsurf").join("mcp.json"),
            Self::Copilot => dir.join(".vscode").join("mcp.json"),
            Self::Codex => crate::platform::home_dir()
                .join(".codex")
                .join("config.toml"),
        }
    }

    /// The JSON editors' server map key and bit-cloud entry (legacy CLOUD_JSON_RECIPES); Codex's is TOML.
    fn json_recipe(self) -> Option<(&'static str, Value)> {
        match self {
            Self::ClaudeCode => Some((
                "mcpServers",
                json!({ "type": "http", "url": BIT_CLOUD_MCP_URL }),
            )),
            Self::Cursor => Some(("mcpServers", json!({ "url": BIT_CLOUD_MCP_URL }))),
            Self::Windsurf => Some(("mcpServers", json!({ "serverUrl": BIT_CLOUD_MCP_URL }))),
            Self::Copilot => Some((
                "servers",
                json!({ "type": "http", "url": BIT_CLOUD_MCP_URL }),
            )),
            Self::Codex => None,
        }
    }
}

/// The agent instructions body: the Git variant in a Git repository (branches, CI snaps and exports), else Bit's
/// lanes workflow (legacy loadAgentsTemplate).
pub fn agents_template(dir: &Path) -> &'static str {
    if dir.join(".git").exists() {
        AGENTS_TEMPLATE_GIT
    } else {
        AGENTS_TEMPLATE
    }
}

/// `--agent`'s value checked: claude, cursor, copilot, or none (`AGENTS.md`).
pub fn validate_agent(agent: Option<&str>) -> Result<()> {
    if let Some(a) = agent {
        if !AGENT_FILE_MAP.iter().any(|(k, _)| *k == a) {
            let supported: Vec<&str> = AGENT_FILE_MAP.iter().map(|(k, _)| *k).collect();
            bail!(
                "unknown --agent value \"{a}\". supported values: {}",
                supported.join(", ")
            );
        }
    }
    Ok(())
}

/// The agent instructions file (legacy writeAgentInstructions): `agent`'s file, else `AGENTS.md`. Not in a Git
/// repository unless `skip_git_check` (Git repositories get theirs from init's interactive MCP step), and never when
/// the workspace has any agent instructions already. The relative path written, None when skipped.
pub fn write_agent_instructions(
    dir: &Path,
    agent: Option<&str>,
    skip_git_check: bool,
) -> Result<Option<String>> {
    validate_agent(agent)?;
    if !skip_git_check && dir.join(".git").exists() {
        return Ok(None);
    }
    if EXISTING_AGENT_FILES.iter().any(|f| dir.join(f).exists()) {
        return Ok(None);
    }
    let target = agent
        .and_then(|a| AGENT_FILE_MAP.iter().find(|(k, _)| *k == a))
        .map(|(_, f)| *f)
        .unwrap_or("AGENTS.md");
    let body = agents_template(dir);
    let content = if target == ".cursor/rules/bit.mdc" {
        format!("---\ndescription: Bit workspace instructions\nalwaysApply: true\n---\n\n{body}")
    } else {
        body.to_string()
    };
    write_file(&dir.join(target), &content)?;
    Ok(Some(target.to_string()))
}

/// Bit Cloud MCP in `editor`'s config (legacy setupCloudMcp): the bit-cloud entry merged into the JSON file's server
/// map, or for Codex a TOML table appended unless one is there. The config file's path.
pub fn setup_cloud_mcp(editor: CloudEditor, dir: &Path) -> Result<PathBuf> {
    let path = editor.config_path(dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = match fs::read_to_string(&path) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let updated = match editor.json_recipe() {
        Some((servers_key, entry)) => Some(merge_json_config(
            existing.as_deref(),
            &path,
            servers_key,
            entry,
        )?),
        None => build_codex_config_update(existing.as_deref().unwrap_or_default()),
    };
    if let Some(content) = updated {
        fs::write(&path, content)?;
    }
    Ok(path)
}

/// What `bitx init` does for Bit Cloud MCP: the editor's config created with the bit-cloud server only when the
/// workspace has none - an existing one (often tracked in git, the team's own servers in it) is never modified by
/// init (`bitx mcp setup <editor>` merges into it when asked). The config written, or None when it was left alone.
/// (Codex's config is the user's global one, not the workspace's: setup_cloud_mcp's own rules apply.)
pub fn create_cloud_mcp_config(editor: CloudEditor, dir: &Path) -> Result<Option<PathBuf>> {
    let path = editor.config_path(dir);
    if path.starts_with(dir) && path.exists() {
        return Ok(None);
    }
    setup_cloud_mcp(editor, dir).map(Some)
}

/// `write_mcp_agent_rules` for `bitx init`: only when the workspace has no such file yet - existing agent files are
/// never modified by init.
pub fn create_mcp_agent_rules(editor: CloudEditor, dir: &Path) -> Result<Option<String>> {
    let rel = match editor {
        CloudEditor::ClaudeCode => ".claude/rules/bit.md",
        CloudEditor::Cursor => ".cursor/rules/bit.rules.mdc",
        CloudEditor::Copilot => ".github/instructions/bit.instructions.md",
        // (AGENTS.md: write_agent_instructions leaves a workspace with agent instructions alone)
        CloudEditor::Codex | CloudEditor::Windsurf => "",
    };
    if !rel.is_empty() && dir.join(rel).exists() {
        return Ok(None);
    }
    write_mcp_agent_rules(editor, dir)
}

/// The JSON config with `servers_key.bit-cloud` set to `entry`, everything else kept (`JSON.stringify(cfg, null, 2)`,
/// as legacy writes it).
fn merge_json_config(
    existing: Option<&str>,
    path: &Path,
    servers_key: &str,
    entry: Value,
) -> Result<String> {
    let file = path
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut cfg: Value = match existing {
        Some(s) => serde_json::from_str(s).map_err(|e| anyhow!("Failed to parse {file}: {e}"))?,
        None => json!({}),
    };
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| anyhow!("Failed to parse {file}: not a JSON object"))?;
    let servers = obj
        .entry(servers_key)
        .or_insert_with(|| Value::Object(Map::new()));
    let servers = servers
        .as_object_mut()
        .ok_or_else(|| anyhow!("{file}: \"{servers_key}\" isn't an object, left it as it is"))?;
    servers.insert(BIT_CLOUD_SERVER_NAME.to_string(), entry);
    crate::json::stringify_indent(&cfg, 2)
}

/// A Codex `config.toml` with the bit-cloud table appended, None when it has one already (legacy
/// buildCodexConfigUpdate): `[mcp_servers.bit-cloud]`, `[mcp_servers."bit-cloud"]` or `[mcp_servers.'bit-cloud']`,
/// spaces inside the brackets allowed, at a line's start (not in a comment).
pub fn build_codex_config_update(existing: &str) -> Option<String> {
    if existing.split('\n').any(is_codex_bit_cloud_header) {
        return None;
    }
    let block = format!("[mcp_servers.{BIT_CLOUD_SERVER_NAME}]\nurl = \"{BIT_CLOUD_MCP_URL}\"\n");
    let separator = if existing.is_empty() {
        ""
    } else if existing.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    Some(format!("{existing}{separator}{block}"))
}

/// Whether the line starts the bit-cloud MCP table (legacy's `^\[\s*mcp_servers\.(["']?)bit-cloud\1\s*\]`).
fn is_codex_bit_cloud_header(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('[') else {
        return false;
    };
    let Some(rest) = rest.trim_start().strip_prefix("mcp_servers.") else {
        return false;
    };
    let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'');
    let rest = match quote {
        Some(q) => &rest[q.len_utf8()..],
        None => rest,
    };
    let Some(rest) = rest.strip_prefix(BIT_CLOUD_SERVER_NAME) else {
        return false;
    };
    let rest = match quote {
        Some(q) => match rest.strip_prefix(q) {
            Some(r) => r,
            None => return false,
        },
        None => rest,
    };
    rest.trim_start().starts_with(']')
}

/// The Bit Cloud MCP agent instructions for `editor` (legacy writeMcpAgentRules): the AGENTS.md body where the
/// editor loads it by itself - Claude Code `.claude/rules/bit.md`, Cursor `.cursor/rules/bit.rules.mdc` (always
/// applied), GitHub Copilot `.github/instructions/bit.instructions.md` (applied to every file); Codex and Windsurf
/// read `AGENTS.md` (written unless the workspace has agent instructions). The relative path written, if any.
pub fn write_mcp_agent_rules(editor: CloudEditor, dir: &Path) -> Result<Option<String>> {
    let body = agents_template(dir);
    let (rel, content) = match editor {
        CloudEditor::ClaudeCode => (".claude/rules/bit.md", body.to_string()),
        CloudEditor::Cursor => (
            ".cursor/rules/bit.rules.mdc",
            format!(
                "---\ndescription: Bit MCP Agent Instructions\nalwaysApply: true\n---\n\n{body}"
            ),
        ),
        CloudEditor::Copilot => (
            ".github/instructions/bit.instructions.md",
            format!("---\napplyTo: '**'\n---\n\n{body}"),
        ),
        CloudEditor::Codex | CloudEditor::Windsurf => {
            return write_agent_instructions(dir, None, true)
        }
    };
    write_file(&dir.join(rel), &content)?;
    Ok(Some(rel.to_string()))
}

/// Bit's section in `.gitignore` (legacy updateGitignore): appended unless it has one, or the file created with it.
pub fn update_gitignore(dir: &Path) -> Result<()> {
    const SECTION: &str = "\n# Bit\n.bit\npublic\n# Bit files - generated during bit ws-config write command\ntsconfig.json\n.eslintrc.json\n.prettierrc.cjs\n# allow tsconfig from the env's config dir to be tracked\n!**/config/tsconfig.json\nnode_modules\n";
    let path = dir.join(".gitignore");
    match fs::read_to_string(&path) {
        Ok(content) if content.contains("# Bit") => Ok(()),
        Ok(content) => Ok(fs::write(&path, format!("{content}{SECTION}"))?),
        Err(_) => Ok(fs::write(&path, SECTION.trim())?),
    }
}

fn write_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `bitx init` in a repository that has its own `.mcp.json` (tracked, the team's servers in it) or agent rules:
    /// they're left byte for byte as they are; a workspace without them gets them created
    #[test]
    fn init_never_modifies_existing_mcp_config_or_agent_files() {
        let d = tmp("init-existing");
        let mcp = "{\n  \"mcpServers\": { \"team\": { \"command\": \"x\" } }\n}\n";
        fs::write(d.join(".mcp.json"), mcp).unwrap();
        fs::create_dir_all(d.join(".claude/rules")).unwrap();
        fs::write(d.join(".claude/rules/bit.md"), "ours\n").unwrap();
        fs::write(d.join("CLAUDE.md"), "team rules\n").unwrap();
        assert_eq!(
            create_cloud_mcp_config(CloudEditor::ClaudeCode, &d).unwrap(),
            None
        );
        assert_eq!(
            create_mcp_agent_rules(CloudEditor::ClaudeCode, &d).unwrap(),
            None
        );
        assert_eq!(write_agent_instructions(&d, None, true).unwrap(), None);
        assert_eq!(fs::read_to_string(d.join(".mcp.json")).unwrap(), mcp);
        assert_eq!(
            fs::read_to_string(d.join(".claude/rules/bit.md")).unwrap(),
            "ours\n"
        );
        assert_eq!(
            fs::read_to_string(d.join("CLAUDE.md")).unwrap(),
            "team rules\n"
        );
        assert!(!d.join("AGENTS.md").exists());
        // missing: created
        let e = tmp("init-missing");
        assert_eq!(
            create_cloud_mcp_config(CloudEditor::ClaudeCode, &e).unwrap(),
            Some(e.join(".mcp.json"))
        );
        assert_eq!(
            read_json(&e.join(".mcp.json"))["mcpServers"]["bit-cloud"],
            json!({ "type": "http", "url": URL })
        );
        assert_eq!(
            create_mcp_agent_rules(CloudEditor::ClaudeCode, &e)
                .unwrap()
                .as_deref(),
            Some(".claude/rules/bit.md")
        );
        let _ = fs::remove_dir_all(&d);
        let _ = fs::remove_dir_all(&e);
    }

    const URL: &str = BIT_CLOUD_MCP_URL;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bitx-agents-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn read_json(p: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn parse_rejects_unknown_and_ignores_case() {
        assert!(CloudEditor::parse("emacs")
            .unwrap_err()
            .to_string()
            .contains("not supported for Cloud MCP"));
        assert_eq!(CloudEditor::parse("Cursor").unwrap(), CloudEditor::Cursor);
    }

    #[test]
    fn json_editors_write_their_entries() {
        let d = tmp("json");
        setup_cloud_mcp(CloudEditor::ClaudeCode, &d).unwrap();
        assert_eq!(
            read_json(&d.join(".mcp.json"))["mcpServers"]["bit-cloud"],
            json!({ "type": "http", "url": URL })
        );
        setup_cloud_mcp(CloudEditor::Cursor, &d).unwrap();
        assert_eq!(
            read_json(&d.join(".cursor/mcp.json"))["mcpServers"]["bit-cloud"],
            json!({ "url": URL })
        );
        setup_cloud_mcp(CloudEditor::Windsurf, &d).unwrap();
        assert_eq!(
            read_json(&d.join(".windsurf/mcp.json"))["mcpServers"]["bit-cloud"],
            json!({ "serverUrl": URL })
        );
        setup_cloud_mcp(CloudEditor::Copilot, &d).unwrap();
        assert_eq!(
            read_json(&d.join(".vscode/mcp.json"))["servers"]["bit-cloud"],
            json!({ "type": "http", "url": URL })
        );
        // JSON.stringify(cfg, null, 2): no trailing newline
        assert_eq!(fs::read_to_string(d.join(".mcp.json")).unwrap(), format!("{{\n  \"mcpServers\": {{\n    \"bit-cloud\": {{\n      \"type\": \"http\",\n      \"url\": \"{URL}\"\n    }}\n  }}\n}}"));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn merging_keeps_other_servers() {
        let d = tmp("merge");
        fs::create_dir_all(d.join(".cursor")).unwrap();
        fs::write(
            d.join(".cursor/mcp.json"),
            r#"{"mcpServers":{"other-server":{"url":"http://example.com"}},"x":1}"#,
        )
        .unwrap();
        setup_cloud_mcp(CloudEditor::Cursor, &d).unwrap();
        let cfg = read_json(&d.join(".cursor/mcp.json"));
        assert_eq!(
            cfg["mcpServers"]["other-server"],
            json!({ "url": "http://example.com" })
        );
        assert_eq!(cfg["mcpServers"]["bit-cloud"], json!({ "url": URL }));
        assert_eq!(cfg["x"], 1);
        // an unparsable config is an error, never overwritten
        fs::write(d.join(".mcp.json"), "{ nope").unwrap();
        assert!(setup_cloud_mcp(CloudEditor::ClaudeCode, &d)
            .unwrap_err()
            .to_string()
            .contains("Failed to parse .mcp.json"));
        assert_eq!(fs::read_to_string(d.join(".mcp.json")).unwrap(), "{ nope");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn codex_update() {
        let block = format!("[mcp_servers.bit-cloud]\nurl = \"{URL}\"\n");
        assert_eq!(build_codex_config_update("").unwrap(), block);
        assert_eq!(
            build_codex_config_update("[other]\nfoo = \"bar\"\n").unwrap(),
            format!("[other]\nfoo = \"bar\"\n\n{block}")
        );
        assert_eq!(
            build_codex_config_update("[other]\nfoo = \"bar\"").unwrap(),
            format!("[other]\nfoo = \"bar\"\n\n{block}")
        );
        for existing in [
            "[mcp_servers.bit-cloud]\nurl = \"x\"\n",
            "[mcp_servers.\"bit-cloud\"]\n",
            "[mcp_servers.'bit-cloud']\n",
            "[ mcp_servers.bit-cloud ]\n",
            "[a]\n[mcp_servers.bit-cloud]",
        ] {
            assert_eq!(build_codex_config_update(existing), None, "{existing}");
        }
        let commented = "# this references [mcp_servers.bit-cloud] in passing\n";
        assert!(build_codex_config_update(commented)
            .unwrap()
            .contains(&format!("\n{block}")));
        assert!(build_codex_config_update("[mcp_servers.\"bit-cloud']\n").is_some());
        assert!(build_codex_config_update("[mcp_servers.bit-cloud-2]\n").is_some());
    }

    #[test]
    fn agent_instructions_follow_legacy() {
        let d = tmp("agent");
        assert!(validate_agent(Some("vim"))
            .unwrap_err()
            .to_string()
            .contains("unknown --agent value \"vim\". supported values: claude, cursor, copilot"));
        assert_eq!(
            write_agent_instructions(&d, Some("cursor"), false)
                .unwrap()
                .as_deref(),
            Some(".cursor/rules/bit.mdc")
        );
        assert!(fs::read_to_string(d.join(".cursor/rules/bit.mdc"))
            .unwrap()
            .starts_with(
                "---\ndescription: Bit workspace instructions\nalwaysApply: true\n---\n\n"
            ));
        // one there: nothing more
        assert_eq!(write_agent_instructions(&d, None, false).unwrap(), None);
        fs::remove_dir_all(&d).unwrap();
        let d = tmp("agent-git");
        fs::create_dir_all(d.join(".git")).unwrap();
        assert_eq!(
            write_agent_instructions(&d, Some("claude"), false).unwrap(),
            None
        );
        assert_eq!(
            write_agent_instructions(&d, Some("claude"), true)
                .unwrap()
                .as_deref(),
            Some("CLAUDE.md")
        );
        assert_eq!(
            fs::read_to_string(d.join("CLAUDE.md")).unwrap(),
            AGENTS_TEMPLATE_GIT
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn gitignore_section_once() {
        let d = tmp("gitignore");
        update_gitignore(&d).unwrap();
        let first = fs::read_to_string(d.join(".gitignore")).unwrap();
        assert!(first.starts_with("# Bit\n.bit\n") && first.ends_with("node_modules"));
        update_gitignore(&d).unwrap();
        assert_eq!(fs::read_to_string(d.join(".gitignore")).unwrap(), first);
        fs::write(d.join(".gitignore"), "dist\n").unwrap();
        update_gitignore(&d).unwrap();
        assert!(fs::read_to_string(d.join(".gitignore"))
            .unwrap()
            .starts_with("dist\n\n# Bit\n"));
        fs::remove_dir_all(&d).unwrap();
    }
}
