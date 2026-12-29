//! What `bitx init` and `bitx ws-config write` put in a repository's `.gitignore`: one managed block
//! (`# bitx (managed)` … `# end bitx`) with bitx's own state anchored to the workspace root, the same with or without
//! the interactive setup, rewritten in place on every run. Never a file bitx doesn't create, never a path git tracks.
//! The unanchored `# Bit` block bitx and classic Bit appended before is replaced by it.

use crate::common;
use crate::init_agents_legacy::{bare, git_init, init_on_tty};

use common::*;
use std::process::Command;

/// What init writes into a repository with no .gitignore.
pub(crate) const BLOCK: &str = "# bitx (managed)\n/.bit/\n/.bitx-capsules/\n/.bitx-preview/\n# end bitx\n";

/// The block bitx and classic Bit (HostInitializerMain.updateGitignore) appended before.
const LEGACY: &str = "# Bit\n.bit\npublic\n# Bit files - generated during bit ws-config write command\ntsconfig.json\n.eslintrc.json\n.prettierrc.cjs\n# allow tsconfig from the env's config dir to be tracked\n!**/config/tsconfig.json\nnode_modules\n";

/// `git <args>` in the workspace: whether it succeeded, its stdout.
fn git_out(h: &Helper, args: &[&str]) -> (bool, String) {
    let out = Command::new("git").args(args).current_dir(&h.ws).output().unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string())
}

/// A Git repository with its own root `public/`, `tsconfig.json`, `.eslintrc.json` and `.prettierrc.cjs`, committed.
fn repo_with_own_files() -> Helper {
    let h = bare();
    git_init(&h);
    h.write("public/index.html", "<html></html>\n");
    h.write("tsconfig.json", "{ \"compilerOptions\": {} }\n");
    h.write(".eslintrc.json", "{}\n");
    h.write(".prettierrc.cjs", "module.exports = {};\n");
    h.write("src/public/logo.svg", "<svg/>\n");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "init"]);
    h
}

/// The repository's own files stay tracked and unignored, at the root and below it.
fn assert_own_files_untouched(h: &Helper, how: &str) {
    let (_, status) = git_out(h, &["status", "--porcelain", "--", "public", "tsconfig.json", ".eslintrc.json", ".prettierrc.cjs", "src"]);
    assert_eq!(status, "", "{how}: {status}");
    let (ignored_any, ignored) = git_out(h, &["check-ignore", "public", "public/index.html", "tsconfig.json", ".eslintrc.json", ".prettierrc.cjs", "src/public/logo.svg", "src/tsconfig.json"]);
    assert!(!ignored_any && ignored.is_empty(), "{how}: ignored {ignored}");
    // an untracked file of the repository's own isn't ignored either
    h.write("public/new.html", "<p/>\n");
    let (_, untracked) = git_out(h, &["status", "--porcelain", "--", "public"]);
    assert_eq!(untracked, "?? public/new.html\n", "{how}");
    h.remove("public/new.html");
}

/// Plain init in a repository with its own public/ and root configs: they stay tracked and unignored; .gitignore
/// gets only the anchored block, and init says what it added.
#[test]
fn init_leaves_the_repository_s_own_files_alone() {
    let h = repo_with_own_files();
    let out = h.bit("init --bitmap --skip-interactive");
    assert_eq!(h.read(".gitignore"), BLOCK);
    for p in ["/.bit/", "/.bitx-capsules/", "/.bitx-preview/"] {
        assert!(out.contains(&format!(".gitignore + {p}")), "{out}");
    }
    assert_own_files_untouched(&h, "--skip-interactive");
    // bitx's own state is ignored
    let (ok, _) = git_out(&h, &["check-ignore", "-q", ".bitx-capsules/x@1/index.js"]);
    assert!(ok);
}

/// The interactive setup, Enter to every question: the same .gitignore as without it.
#[test]
fn interactive_init_writes_the_same_block() {
    let h = repo_with_own_files();
    let Some(out) = init_on_tty(&h, "--bitmap", "\n\n\n") else { return };
    assert!(out.contains("Interactive setup for existing Git repository"), "{out}");
    assert!(out.contains(".gitignore + /.bit/"), "{out}");
    assert_eq!(h.read(".gitignore"), BLOCK);
    assert_own_files_untouched(&h, "interactive");
}

/// Running init again changes nothing and says nothing about .gitignore.
#[test]
fn init_twice_adds_no_duplicate_lines() {
    let h = bare();
    git_init(&h);
    h.write(".gitignore", "dist\n");
    h.bit("init --bitmap --skip-interactive");
    let first = h.read(".gitignore");
    assert_eq!(first, format!("dist\n\n{BLOCK}"));
    let out = h.bit("init --skip-interactive");
    assert_eq!(h.read(".gitignore"), first);
    assert!(!out.contains(".gitignore"), "{out}");
}

/// A `# Bit` in a comment of the user's own isn't taken for bitx's block: the block is still added, their lines kept.
#[test]
fn a_bit_comment_doesn_t_stop_the_block() {
    let h = bare();
    git_init(&h);
    h.write(".gitignore", "# Bit of everything below is generated\nbuild/\n");
    h.bit("init --bitmap --skip-interactive");
    assert_eq!(h.read(".gitignore"), format!("# Bit of everything below is generated\nbuild/\n\n{BLOCK}"));
}

/// The old unanchored block (as bitx and classic Bit appended it) is replaced in place by the anchored one, on a new
/// workspace and on init again in an existing one; the user's lines around it stay. Said, a line a pattern.
#[test]
fn the_old_block_is_replaced() {
    let h = repo_with_own_files();
    h.write(".gitignore", &format!("dist\n\n{LEGACY}.env\n"));
    let out = h.bit("init --bitmap --skip-interactive");
    assert_eq!(h.read(".gitignore"), format!("dist\n\n{BLOCK}.env\n"));
    for p in ["public", "tsconfig.json", ".eslintrc.json", ".prettierrc.cjs", "node_modules"] {
        assert!(out.contains(&format!(".gitignore - {p}\n")), "{p}: {out}");
    }
    assert!(out.contains(".gitignore + /.bit/"), "{out}");
    assert_own_files_untouched(&h, "migrated");
    // an existing workspace: init again migrates it too
    h.write(".gitignore", &format!("{LEGACY}coverage/\n"));
    h.bit("init --skip-interactive");
    assert_eq!(h.read(".gitignore"), format!("{BLOCK}coverage/\n"));
}

/// A manifest-mode workspace writes none of the user's files (no .gitignore); an old block is still replaced.
#[test]
fn manifest_mode_only_replaces_the_old_block() {
    let h = bare();
    git_init(&h);
    h.write("package.json", r#"{"name":"kitchen","private":true}"#);
    h.write("pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    h.write("packages/oven/package.json", r#"{"name":"@kitchen/oven","version":"1.0.0","main":"index.js"}"#);
    h.write("packages/oven/index.js", "module.exports = 1;\n");
    let out = h.bit("init --skip-interactive");
    assert!(out.contains("component from manifests"), "{out}");
    assert!(!h.path(".gitignore").exists(), "{out}");
    h.write(".gitignore", &format!("{LEGACY}"));
    h.bit("init --skip-interactive");
    assert_eq!(h.read(".gitignore"), BLOCK);
}

/// Outside a Git repository init writes no .gitignore (as before).
#[test]
fn no_gitignore_outside_git() {
    let h = bare();
    let out = h.bit("init --bitmap --skip-interactive");
    assert!(!h.path(".gitignore").exists());
    assert!(!out.contains(".gitignore"), "{out}");
}

/// An env whose config writer writes a tsconfig.json into each component (and its real config under node_modules).
const CFG_ENV: &str = r#"const fs = require('fs');
class TsWriter {
  constructor() { this.id = 'typescript'; this.name = 'TypeScript'; this.patterns = ['**/tsconfig.json']; }
  calcConfigFiles() { return [{ name: 'tsconfig.bit.{hash}.json', content: '{ "compilerOptions": {} }\n', hash: 'abc123' }]; }
  generateExtendingFile({ writtenConfigFiles }) {
    return { name: 'tsconfig.json', content: '{ "extends": "{tsconfig.bit.abc123.json}" }\n', hash: 'ext1', extendingTarget: writtenConfigFiles[0] };
  }
  isBitGenerated(p) { return fs.readFileSync(p, 'utf8').includes('tsconfig.bit.'); }
}
class CfgEnv {
  constructor() { this.name = 'cfg-env'; }
  workspaceConfig() { return [new TsWriter()]; }
}
module.exports.default = new CfgEnv();
"#;

/// `ws-config write` adds the exact paths it wrote to the block - never one git tracks (said so), never the real
/// config under node_modules, never a user's own file it left alone; init keeps them.
#[test]
fn ws_config_write_adds_only_the_paths_it_wrote() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let h = Helper::new();
    h.remove("package.json");
    h.write("cfg-env/cfg-env.bit-env.js", CFG_ENV);
    h.write("cfg-env/index.js", "module.exports = require('./cfg-env.bit-env');\n");
    h.bit("add cfg-env");
    h.bit("envs set cfg-env teambit.harmony/empty-env");
    for c in ["comp1", "comp2", "comp3"] {
        h.write(&format!("{c}/index.js"), "module.exports = 1;\n");
        h.bit(&format!("add {c}"));
        h.bit(&format!("envs set {c} my-scope/cfg-env"));
    }
    h.bit("link");
    h.git(&["init", "-q"]);
    // comp2's, generated before and committed by the team; comp3's, the user's own
    h.write("comp2/tsconfig.json", "{ \"extends\": \"./old/tsconfig.bit.0.json\" }\n");
    h.write("comp3/tsconfig.json", "{ \"compilerOptions\": { \"strict\": true } }\n");
    h.git(&["add", "comp2/tsconfig.json", "comp3/tsconfig.json"]);
    let out = h.bit("ws-config write --no-dedupe");
    let gi = h.read(".gitignore");
    assert_eq!(gi, "# bitx (managed)\n/comp1/tsconfig.json\n# end bitx\n", "{out}");
    assert!(out.contains(".gitignore + /comp1/tsconfig.json"), "{out}");
    assert!(out.contains(".gitignore · /comp2/tsconfig.json not added: git tracks it"), "{out}");
    assert!(!out.contains("comp3/tsconfig.json not added"), "{out}");
    let (any, ignored) = git_out(&h, &["check-ignore", "comp2/tsconfig.json", "comp3/tsconfig.json", "cfg-env/tsconfig.json"]);
    assert!(!any, "{ignored}");
    // again: nothing more
    let out = h.bit("ws-config write --no-dedupe");
    assert_eq!(h.read(".gitignore"), gi);
    assert!(!out.contains(".gitignore +"), "{out}");
    // init adds its own lines, keeping them
    h.bit("init --skip-interactive");
    assert_eq!(h.read(".gitignore"), "# bitx (managed)\n/comp1/tsconfig.json\n/.bit/\n/.bitx-capsules/\n/.bitx-preview/\n# end bitx\n");
}
