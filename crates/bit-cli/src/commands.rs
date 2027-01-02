use std::ffi::OsString;
use bit_core::program::BIT;
use bit_core::platform::Canonical;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{bail, Context, Result};
use bit_core::models::{ComponentId, ModelComponent};
use bit_core::repo::Repository;
use clap::{Parser, Subcommand};

/// The command line as clap sees it, for the name bitx runs as (`bit_core::program`): usage lines (`Usage: bit
/// status …`), and the commands its help texts name (`bitx tag`, written for bitx) spelled with it.
pub fn command() -> clap::Command {
    let cmd = <Cli as clap::CommandFactory>::command().bin_name(bit_core::program::name());
    if bit_core::program::is_bit() {
        with_command_refs(cmd)
    } else {
        cmd
    }
}

/// Whether `word` is a command bitx runs (`tag`, `lane`, a git command it passes on, …): `bitx <word>` in a text
/// names a command, not the product.
pub fn is_command(word: &str) -> bool {
    static NAMES: std::sync::OnceLock<std::collections::HashSet<String>> = std::sync::OnceLock::new();
    NAMES
        .get_or_init(|| {
            let cli = <Cli as clap::CommandFactory>::command();
            let mut names: std::collections::HashSet<String> =
                cli.get_subcommands().flat_map(|c| std::iter::once(c.get_name().to_string()).chain(c.get_all_aliases().map(String::from))).collect();
            names.extend(GIT_COMMANDS.iter().chain(&["git", "help", "clone", "remote", "fetch"]).map(|s| s.to_string()));
            names
        })
        .contains(word)
}

/// `cmd`'s help texts (its own, its arguments', its subcommands') with their command references spelled with the
/// program name.
pub fn with_command_refs(mut cmd: clap::Command) -> clap::Command {
    use bit_core::program::command_refs;
    use std::borrow::Cow;
    let fix = |s: Option<&clap::builder::StyledStr>| -> Option<String> {
        let text = s?.to_string();
        match command_refs(&text, &is_command) {
            Cow::Owned(t) => Some(t),
            Cow::Borrowed(_) => None,
        }
    };
    if let Some(t) = fix(cmd.get_about()) {
        cmd = cmd.about(t);
    }
    if let Some(t) = fix(cmd.get_long_about()) {
        cmd = cmd.long_about(t);
    }
    if let Some(t) = fix(cmd.get_after_help()) {
        cmd = cmd.after_help(t);
    }
    if let Some(t) = fix(cmd.get_after_long_help()) {
        cmd = cmd.after_long_help(t);
    }
    if let Some(t) = fix(cmd.get_before_help()) {
        cmd = cmd.before_help(t);
    }
    if let Some(t) = fix(cmd.get_before_long_help()) {
        cmd = cmd.before_long_help(t);
    }
    let args: Vec<clap::Id> = cmd.get_arguments().map(|a| a.get_id().clone()).collect();
    for id in args {
        cmd = cmd.mut_arg(id, |mut a| {
            if let Some(t) = fix(a.get_help()) {
                a = a.help(t);
            }
            if let Some(t) = fix(a.get_long_help()) {
                a = a.long_help(t);
            }
            a
        });
    }
    let subs: Vec<String> = cmd.get_subcommands().map(|s| s.get_name().to_string()).collect();
    for s in subs {
        cmd = cmd.mut_subcommand(s, with_command_refs);
    }
    cmd
}

#[derive(Parser)]
#[command(name = "bitx", version, about = "Software is a graph. Build it that way.", allow_external_subcommands = true)]
pub struct Cli {
    #[command(subcommand)]
    command: Cmd,
    /// legacy's log level switch: accepted (bitx logs to ~/.bitx/logs/bitx.log)
    #[arg(long, global = true, hide = true, num_args = 0..=1, default_missing_value = "info")]
    log: Option<String>,
    /// legacy's recovery switch: accepted (bitx doesn't load aspects to skip)
    #[arg(long, global = true, hide = true)]
    safe_mode: bool,
    /// the bit.cloud token for this command, instead of the logged-in one (as BIT_CLOUD_TOKEN)
    #[arg(long, global = true, hide = true)]
    token: Option<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print a component's source files (or its config) at a version: `bitx cat <id>[@version]`
    Cat {
        /// the component, optionally with @version (scope/name@1.0.0)
        id: String,
        /// only this file (relative to the component's root), raw
        #[arg(short, long)]
        file: Option<String>,
        /// the component's config (env, dependencies) instead of its files
        #[arg(short, long)]
        config: bool,
        /// both the files and the config
        #[arg(short, long)]
        all: bool,
        #[arg(short, long)]
        json: bool,
    },
    /// Find components by keyword, in the workspace and on bit.cloud
    ///
    /// Case-insensitive; several queries are unioned.
    Search {
        #[arg(required = true)]
        queries: Vec<String>,
        /// only search the workspace, skip bit.cloud
        #[arg(short, long)]
        local_only: bool,
        /// only search bit.cloud, skip the workspace
        #[arg(short, long)]
        remote_only: bool,
        /// comma-separated owners (orgs) to filter bit.cloud's results by (default: the owner of the workspace's
        /// defaultScope)
        #[arg(short, long)]
        owners: Option<String>,
        /// don't filter bit.cloud's results by the owner of the workspace's defaultScope
        #[arg(long)]
        skip_auto_owner: bool,
        #[arg(short, long)]
        json: bool,
    },
    /// Type-check, lint and test in sequence (by default new and modified components)
    Validate {
        pattern: Option<String>,
        /// DEPRECATED (use --unmodified)
        #[arg(short, long)]
        all: bool,
        /// every component, not only the new and modified ones
        #[arg(short, long)]
        unmodified: bool,
        /// stop at the first failing check
        #[arg(long)]
        fail_fast: bool,
        /// DEPRECATED: every check runs by default
        #[arg(short, long)]
        continue_on_error: bool,
        /// checks to skip, comma-separated: check-types, lint, test
        #[arg(long)]
        skip_tasks: Option<String>,
    },
    /// Pack a workspace component's package into an npm tarball (.tgz)
    Pack {
        /// the component (optionally @<its workspace version>)
        component_id: String,
        /// the directory to write the tarball to (default: the current directory)
        #[arg(short = 'd', long)]
        out_dir: Option<PathBuf>,
        /// replace an existing tarball
        #[arg(short, long = "override")]
        override_existing: bool,
        /// (legacy's capsule options: accepted, bitx packs the linked package)
        #[arg(short, long, hide = true)]
        keep: bool,
        #[arg(short, long, hide = true)]
        prefix: bool,
        #[arg(short, long)]
        json: bool,
    },
    /// Refactor components' source code
    #[command(subcommand)]
    Refactor(RefactorCmd),
    /// Component scope names and assignments
    #[command(subcommand)]
    Scope(ScopeCmd),
    /// Print a scope object (debug)
    CatObject {
        hash: String,
        /// print the raw body instead of pretty JSON
        #[arg(long)]
        raw: bool,
        /// scope directory (defaults to the workspace's local scope)
        #[arg(long)]
        scope: Option<PathBuf>,
    },
    /// Print a component's model object (debug)
    #[command(alias = "cmp")]
    CatComponent {
        /// `id` for the model object; `id@version` (or `@latest`) for that Version object
        id: String,
        #[arg(long)]
        scope: Option<PathBuf>,
        /// (the output is always JSON)
        #[arg(short, long, hide = true)]
        json: bool,
    },
    /// Print a component's VersionHistory object (debug)
    #[command(alias = "cvh")]
    CatVersionHistory {
        id: String,
        #[arg(long)]
        scope: Option<PathBuf>,
        /// (the output is always JSON)
        #[arg(short, long, hide = true)]
        json: bool,
    },
    /// Print a lane object (debug)
    #[command(alias = "cl")]
    CatLane {
        lane: String,
        #[arg(long)]
        scope: Option<PathBuf>,
        /// (the output is always JSON)
        #[arg(long, hide = true)]
        json: bool,
    },
    /// Test a component pattern: print the ids it matches
    ///
    /// e.g. `'**'`, `'ui/*, !ui/button'`, `'$modified AND ui/**'`
    Pattern {
        pattern: String,
        /// match a remote scope's components (every pattern starts with its scope: `scope/**`)
        #[arg(short, long)]
        remote: bool,
        #[arg(short, long)]
        json: bool,
    },
    /// Verify every object in a scope round-trips byte-for-byte (debug)
    VerifyScope { path: PathBuf },
    /// Create a bit workspace in the current (or given) directory
    Init {
        dir: Option<PathBuf>,
        /// default scope for new components
        #[arg(long)]
        default_scope: Option<String>,
        /// the workspace's name in workspace.jsonc (default: the directory's name); a .bitmap workspace, as legacy's
        #[arg(short = 'n', long, value_name = "WORKSPACE-NAME")]
        name: Option<String>,
        /// env ids for `bitx create`'s templates, comma-separated: workspace.jsonc's teambit.generator/generator envs;
        /// a .bitmap workspace, as legacy's
        #[arg(long, value_name = "ENV-ID")]
        generator: Option<String>,
        /// the directory pattern components are imported and created into (defaultDirectory: `{scope}/{name}`)
        #[arg(short = 'd', long, value_name = "DEFAULT-DIRECTORY")]
        default_directory: Option<String>,
        /// write a legacy .bitmap (teams mixing bit and bitx) instead of discovering components from manifests
        #[arg(long)]
        bitmap: bool,
        /// manifest mode even with no packages yet - packages created later show on the next status; no interactive
        /// setup, and none of your files written (no package.json, postinstall or .gitignore change)
        #[arg(long, conflicts_with = "bitmap")]
        manifest: bool,
        /// keep the local scope in .bit, not inside .git
        #[arg(short = 'T', long)]
        standalone: bool,
        /// write an invalid .bitmap anew (a valid one is kept)
        #[arg(short, long)]
        reset: bool,
        /// write .bitmap and the local scope anew, keeping your files
        #[arg(long)]
        reset_hard: bool,
        /// reset .bitmap as if the components were newly added and remove all model data (objects)
        #[arg(long)]
        reset_new: bool,
        /// as --reset-new, only for the components that exist on lanes only (main's are kept)
        #[arg(long)]
        reset_lane_new: bool,
        /// remove the local scope (.bit or .git/bit): tags and snaps not exported are lost; the workspace is kept
        #[arg(long)]
        reset_scope: bool,
        /// another package manager installs; bitx links and compiles after it (a postinstall script)
        #[arg(long)]
        external_package_manager: bool,
        /// legacy's --no-package-json: a .bitmap workspace without the root package.json init otherwise writes
        /// (hidden: accepted for scripts written for legacy Bit; manifest mode never writes one)
        #[arg(long, hide = true)]
        no_package_json: bool,
        /// initialize even though the local scope has objects and .bitmap is gone (a fresh .bitmap; the objects kept)
        #[arg(short, long)]
        force: bool,
        /// no interactive setup (in a Git repository on a terminal it asks for an env, a package manager and an AI
        /// agent to connect to Bit Cloud MCP)
        #[arg(long)]
        skip_interactive: bool,
        /// a new workspace gets AI agent instructions and Bit Cloud MCP's .mcp.json: claude (CLAUDE.md), cursor
        /// (.cursor/rules/bit.mdc), copilot (.github/copilot-instructions.md), none: AGENTS.md (not in a Git
        /// repository, which gets them from the interactive setup or --mcp)
        #[arg(long, value_name = "TYPE", num_args = 0..=1, default_missing_value = "")]
        agent: Option<String>,
        /// connect an AI agent to Bit Cloud MCP without the interactive setup (bitx's own): claude-code, codex,
        /// cursor, windsurf, copilot - its config, and the agent instructions it loads
        #[arg(long, value_name = "EDITOR")]
        mcp: Option<String>,
        /// an empty bare scope here (a remote to export to and import from: `bitx remote add file://<dir>`), named
        /// as given or after the directory
        #[arg(short = 'b', long, value_name = "NAME", num_args = 0..=1, default_missing_value = "")]
        bare: Option<String>,
        /// with --bare: a group whose members share the scope (exports give it the group's ownership)
        #[arg(short = 's', long, value_name = "GROUP", requires = "bare")]
        shared: Option<String>,
    },
    /// Connect AI agents to Bit Cloud's hosted MCP server: setup, rules
    ///
    /// bitx runs no local MCP server; legacy's `mcp-server` name works too.
    #[command(alias = "mcp-server")]
    Mcp {
        #[command(subcommand)]
        cmd: Option<McpServerCmd>,
    },
    /// Import components from their remote scopes into the workspace
    Import {
        /// component ids (teambit.react/ui/button, teambit.react/ui/button@1.0.0) or patterns: `scope/*`
        /// one level, `scope/**` every component of the scope. None: the latest objects of every exported
        /// workspace component (files untouched)
        ids: Vec<String>,
        /// directory to write the component to (single component)
        #[arg(short, long)]
        path: Option<String>,
        /// only fetch the objects into the local scope
        #[arg(short, long)]
        objects: bool,
        /// patterns (`scope/**`) also import deprecated components
        #[arg(long)]
        include_deprecated: bool,
        /// the argument is an owner: import every component of all its scopes
        #[arg(long)]
        owner: bool,
        /// don't install the imported components' dependencies
        #[arg(short = 'x', long)]
        skip_dependency_installation: bool,
        /// write over local changes, a local component with the same id, or a non-empty directory
        #[arg(short = 'O', long = "override")]
        override_local: bool,
        /// also fetch the components' dependencies' objects (from a dependent's scope when their own lacks them)
        #[arg(long)]
        fetch_deps: bool,
        /// a default directory that's taken or not empty: import into the next free `<dir>_N` instead
        #[arg(long)]
        write_to_empty_dir: bool,
        /// only add the components to .bitmap (their files are already there); nothing is written
        #[arg(long)]
        track_only: bool,
        /// on a lane: make the imported components part of the lane (at the imported version)
        #[arg(long)]
        save_in_lane: bool,
        /// also import every component on the dependency paths from the workspace's components to these
        #[arg(long)]
        dependents: bool,
        /// like --dependents, only the paths that go through this component
        #[arg(long, value_name = "ID")]
        dependents_via: Option<String>,
        /// (accepted for legacy scripts: bitx prints no prompts)
        #[arg(long, hide = true)]
        silent: bool,
        /// fetch every version of the components' history, not only what's needed
        #[arg(long)]
        all_history: bool,
        /// on a lane: only the lane's components among the ids/patterns, not main's
        #[arg(long)]
        lane_only: bool,
        /// also import the components' component dependencies into the workspace (at the versions they use)
        #[arg(long)]
        dependencies: bool,
        /// afterwards, write the workspace components' dependencies into workspace.jsonc or package.json
        #[arg(long, value_name = "workspace.jsonc|package.json")]
        write_deps: Option<String>,
        /// merge local changes into the imported version; conflicts resolved by the strategy: theirs, ours or manual
        #[arg(short = 'm', long, value_name = "STRATEGY", num_args = 0..=1, default_missing_value = "", require_equals = true)]
        merge: Option<String>,        /// the import's output on stderr, and on stdout legacy's JSON: { importDetails, missingIds }
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// Track directories as components (in .bitmap workspaces; elsewhere it's git add)
    #[command(alias = "a")]
    Add {
        /// the directories (relative to the current directory)
        paths: Vec<String>,
        /// the component's name (one directory)
        #[arg(short, long)]
        id: Option<String>,
        /// its entry point (default: the only file, index.*, <dir>.*)
        #[arg(short, long)]
        main: Option<String>,
        /// a namespace in front of the name
        #[arg(short, long)]
        namespace: Option<String>,
        /// its scope (default: workspace.jsonc's defaultScope)
        #[arg(short, long)]
        scope: Option<String>,
        /// its env (over what variants set)
        #[arg(short, long)]
        env: Option<String>,
        #[arg(short, long)]
        json: bool,
        /// track the workspace root itself (`bitx add . --root -i <name>`): the workspace-root component owns every
        /// file no other component claims - workspace.jsonc, .bitmap, configs - and a workspace is cloned from it
        #[arg(long)]
        root: bool,
    },
    /// Move a component's directory (or a directory of components)
    ///
    /// .bitmap and node_modules follow.
    #[command(name = "move", alias = "mv")]
    Move {
        /// the current directory (relative to the current directory)
        from: String,
        /// the new directory
        to: String,
    },
    /// The workspace UI: components, docs, compositions and previews
    #[command(alias = "c")]
    Start {
        /// (legacy bit start's component pattern: every component is served)
        #[arg(hide = true)]
        pattern: Option<String>,
        /// the UI server's port
        #[arg(short, long)]
        port: Option<u16>,
        /// the address to listen on (default: BITX_START_HOST, else 127.0.0.1 - localhost); 0.0.0.0 or another address
        /// lets other machines browse the UI, by that address or localhost (`::` is IPv6 only on Windows - IPv4 and
        /// IPv6 elsewhere: 0.0.0.0 for IPv4 clients there). Changes (running checks, adding a README)
        /// are taken from the UI's page on this machine. A connection from 127.0.0.1 counts as the local user: on a
        /// machine shared by several users, the others reach the UI that way too.
        ///
        /// BITX_START_BEHIND_PROXY=1, for a UI served behind a proxy, sets both checks: the UI answers to any Host name
        /// (the proxy's), and takes changes from its own page through the proxy, from any machine. Use it only where the
        /// port is reachable through an authenticating proxy alone. A local tunnel (ssh -R, ngrok, an editor's port
        /// forwarding) makes the UI reachable as if it were local
        #[arg(long, value_name = "ADDR")]
        host: Option<std::net::IpAddr>,
        /// don't open a browser when ready
        #[arg(short, long)]
        no_browser: bool,
        /// don't compile changed components first
        #[arg(long)]
        skip_compilation: bool,
        /// bitx's new workspace UI (preview)
        #[arg(long)]
        next: bool,
        // legacy bit start's options, accepted for scripts that pass them (the prebuilt UI needs none)
        #[arg(short, long, hide = true)]
        dev: bool,
        #[arg(short, long, hide = true)]
        rebuild: bool,
        #[arg(long, hide = true)]
        skip_ui_build: bool,
        #[arg(short, long = "ui-root-name", hide = true)]
        ui_root_name: Option<String>,
        #[arg(long, hide = true)]
        native: bool,
        #[arg(short, long, hide = true)]
        verbose: bool,
        // (legacy's: load aspects from source / root node_modules, list the internal URLs; bitx's UI needs none -
        // Bit Cloud's workspaces run `bit start -p 3000 --use-source`)
        #[arg(long, hide = true)]
        use_source: bool,
        #[arg(long, hide = true)]
        use_root_modules: bool,
        #[arg(long, hide = true)]
        show_internal_urls: bool,
    },
    /// The bit.cloud user this machine is logged in as
    Whoami,
    /// Log in to bit.cloud in the browser
    ///
    /// The token is saved to bitx's global config, readable by you alone, or to the OS credential store with
    /// BITX_KEYCHAIN=1. Bit's runtime gets it from bitx: one login is enough.
    Login {
        /// the local port bit.cloud redirects back to (default 8888, or the next free one)
        #[arg(short, long)]
        port: Option<u16>,
        /// print the login URL instead of opening a browser
        #[arg(long, alias = "suppress-browser-launch")]
        no_browser: bool,
        /// don't add bit.cloud's registry to ~/.npmrc
        #[arg(long)]
        skip_config_update: bool,
        /// the name this machine shows as on bit.cloud
        #[arg(long)]
        machine_name: Option<String>,
        /// log in again even when logged in already (a new token; ~/.npmrc updated)
        #[arg(long)]
        refresh_token: bool,
    },
    /// Log out of bit.cloud
    ///
    /// The token is removed from bitx's global config and the OS credential store.
    Logout,
    /// Print bitx's version (--verbose: how it was installed and how to upgrade it)
    Version {
        #[arg(short, long)]
        json: bool,
        /// also the binary's path, how it was installed (npm, Homebrew, the installer) and how to upgrade it
        #[arg(long)]
        verbose: bool,
        /// the version with this build's id (`<version>+<commit>`): what tells two builds with one version apart (CI
        /// keys its cache of Bit's runtime on it)
        #[arg(long, conflicts_with_all = ["json", "verbose"])]
        build: bool,
    },
    /// Upgrade bitx the way it was installed (npm, Homebrew, the installer, cargo)
    ///
    /// Runs that method's own command, printed first; --check only says whether a newer release exists.
    Upgrade {
        /// only say whether a newer release exists (npm's latest for an npm install, else GitHub's latest release)
        #[arg(long)]
        check: bool,
        /// this version instead of the latest (npm, the installer, cargo; Homebrew has the tap's only)
        #[arg(long, value_name = "VERSION")]
        version: Option<String>,
        /// print the command that would run, and run nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// bitx's global config: list, get, set, del
    ///
    /// The classic bit CLI's config is imported once, then left alone.
    Config {
        #[command(subcommand)]
        action: Option<ConfigCmd>,
        #[arg(short, long)]
        json: bool,
    },
    /// Lanes: create, list, show, merge, remove, import… (`switch` moves the workspace to one)
    #[command(subcommand)]
    Lane(LaneCmd),
    /// Components' aspects: set, unset, update
    #[command(subcommand)]
    Aspect(AspectCmd),
    /// Components' dependencies: set, remove, unset, reset, eject, set-peer, unset-peer, usage
    #[command(subcommand)]
    Deps(DepsCmd),
    /// Components' envs: set, unset, replace, list (alone: the envs components use)
    #[command(visible_alias = "envs", args_conflicts_with_subcommands = true)]
    Env {
        #[command(subcommand)]
        cmd: Option<EnvCmd>,
        #[arg(short, long)]
        json: bool,
    },
    /// Make a component always installed as a peer by its dependents (= deps set-peer)
    SetPeer { id: String, range: Option<String> },
    /// Undo set-peer (= deps unset-peer)
    UnsetPeer { id: String },
    /// Install packages and link components into node_modules
    #[command(alias = "i")]
    Install {
        /// reinstall even when nothing changed
        #[arg(long)]
        force: bool,
        /// also write legacy's root components (node_modules/.bit_roots): a root per env and app with injected
        /// copies of the components it uses, each resolving their peers its own way (or set legacyRoots)
        #[arg(long)]
        legacy_roots: bool,
        /// fail instead of resolving anything new or changing bit.lock (for CI)
        #[arg(long)]
        frozen: bool,
        /// the summary in full: every peer conflict, advisory id, package and failure detail
        #[arg(short, long)]
        verbose: bool,
        /// a package whose recorded integrity matches no tarball the registry serves: verify it against the
        /// registry's published integrity instead, and record that in bit.lock
        #[arg(long)]
        accept_registry_integrity: bool,
        /// don't compile the components afterwards
        #[arg(long)]
        skip_compile: bool,
        /// packages to add to the workspace policy first (`name`, `name@range`), then install
        packages: Vec<String>,
        /// "runtime" (default) or "peer": the policy field the packages go to
        #[arg(short = 't', long = "type", value_name = "LIFECYCLE", default_value = "runtime", value_parser = ["runtime", "peer"])]
        lifecycle: String,
        /// the prefix of an added package's version (default ^)
        #[arg(long, default_value = "^")]
        save_prefix: String,
        /// add the packages components use but nothing declares to the workspace policy, then install
        #[arg(short = 'a', long)]
        add_missing_deps: bool,
        /// with --add-missing-deps: skip packages the registry doesn't have instead of failing
        #[arg(long)]
        skip_unavailable: bool,
        /// resolve and write bit.lock only: node_modules is left as it is
        #[arg(long)]
        lockfile_only: bool,
        /// packages allowed to run their install scripts (comma separated): saved to workspace.jsonc's allowScripts
        #[arg(long, value_delimiter = ',')]
        allow_scripts: Vec<String>,
        /// packages never allowed to run their install scripts (comma separated): saved to allowScripts as false
        #[arg(long, value_delimiter = ',')]
        disallow_scripts: Vec<String>,
        /// DEPRECATED in legacy (it's the default): accepted
        #[arg(long, hide = true)]
        update_existing: bool,
        /// don't import the workspace components' objects first (their remote heads, and the versions .bitmap names that
        /// the local scope lacks after a `git pull`)
        #[arg(long)]
        skip_import: bool,
        /// don't run the workspace's own lifecycle scripts (its packages' postinstall, prepare …) after installing
        #[arg(long)]
        ignore_scripts: bool,
    },
    /// Remove packages from the workspace policy (workspace.jsonc), then install
    #[command(alias = "un")]
    Uninstall {
        /// the packages (`name` or `name@range`)
        #[arg(required = true)]
        packages: Vec<String>,
    },
    /// Remove exported components from the workspace and use them as packages instead
    #[command(alias = "E")]
    Eject {
        #[arg(value_name = "COMPONENT-PATTERN")]
        pattern: String,
        /// eject even with local changes or unexported versions (they're lost)
        #[arg(short, long)]
        force: bool,
        /// don't add the packages or install them
        #[arg(short = 'x', long)]
        skip_dependency_installation: bool,
        #[arg(short, long)]
        json: bool,
        /// keep the components' files in the workspace
        #[arg(long)]
        keep_files: bool,
    },
    /// List (or save, --out-dir) the build artifacts recorded for components' versions
    Artifacts {
        #[arg(value_name = "COMPONENT-PATTERN")]
        pattern: String,
        /// only artifacts generated by this aspect id
        #[arg(long)]
        aspect: Option<String>,
        /// only artifacts generated by this task
        #[arg(long)]
        task: Option<String>,
        /// only files matching this glob
        #[arg(long)]
        files: Option<String>,
        /// save the files under this directory
        #[arg(long, value_name = "DIR")]
        out_dir: Option<String>,
    },
    /// Replace components' files with another version's, keeping their version
    ///
    /// (checkout changes the version)
    Revert {
        /// component name, id or pattern
        #[arg(value_name = "COMPONENT-PATTERN")]
        pattern: String,
        /// `main` (the head on main) or a version
        to: String,
        #[arg(short, long, hide = true)]
        verbose: bool,
        /// don't install packages afterwards
        #[arg(short = 'x', long)]
        skip_dependency_installation: bool,
    },
    /// Set modified components' changes aside without snapping: save, load, list
    Stash {
        #[command(subcommand)]
        cmd: StashCmd,
    },
    /// Re-link workspace components' packages into node_modules, without installing
    ///
    /// Bit's core aspects are linked too.
    Link {
        /// component names or ids (all when none)
        #[arg(value_name = "COMPONENT-NAMES")]
        names: Vec<String>,
        #[arg(short, long)]
        json: bool,
        /// link into another project's node_modules (like npm link), so it can use these components
        #[arg(long, value_name = "DIR")]
        target: Option<String>,
        /// only the summary, not every component
        #[arg(long)]
        comp_summary: bool,
        /// replace relative paths with module paths in code (not in bitx yet)
        #[arg(short, long, hide = true)]
        rewire: bool,
        /// with --target: link the components' peer dependencies too
        #[arg(long)]
        peers: bool,
        /// create a command that runs bitx (`--as bit`), next to the bitx that ran (npm's global bin directory for
        /// the npm package); an existing one that isn't bitx's is left alone unless --force
        #[arg(long = "as", value_name = "NAME", conflicts_with_all = ["names", "target", "rewire", "peers", "comp_summary"])]
        as_name: Option<String>,
        /// with --as: remove the command (and put back what --force moved aside)
        #[arg(long, requires = "as_name")]
        remove: bool,
        /// with --as: move an existing command of that name aside as <NAME>-legacy
        #[arg(long, requires = "as_name")]
        force: bool,
        /// with --as: the directory for the command, instead of the bitx install's
        #[arg(long, value_name = "DIR", requires = "as_name")]
        dir: Option<String>,
        #[arg(long, hide = true)]
        verbose: bool,
        #[arg(long, hide = true)]
        skip_fetching_objects: bool,
    },
    /// Update dependencies to newer versions (pick which, or --yes for all), then install
    ///
    /// The new ranges go where they're set: workspace.jsonc, variants, env.jsonc, component config.
    #[command(alias = "up")]
    Update {
        /// package names or globs, separated by spaces or commas (e.g. "@teambit/**,@my-org/ui.**"); all when none
        #[arg(value_name = "PACKAGE-PATTERNS")]
        patterns: Vec<String>,
        /// update everything outdated (matching the patterns) without asking - majors included, use carefully
        #[arg(short, long)]
        yes: bool,
        /// the latest patch version (semver ranges ignored)
        #[arg(long, conflicts_with_all = ["minor", "major", "semver"])]
        patch: bool,
        /// the latest minor version (semver ranges ignored)
        #[arg(long, conflicts_with_all = ["major", "semver"])]
        minor: bool,
        /// the latest major version (the default)
        #[arg(long, conflicts_with = "semver")]
        major: bool,
        /// the newest version the current range allows
        #[arg(long)]
        semver: bool,
    },
    /// Workspace config files (tsconfig, eslint, prettier…) from the envs' config writers
    ///
    /// Without a sub-command, their status.
    #[command(name = "ws-config", alias = "workspace-config")]
    WsConfig {
        #[command(subcommand)]
        cmd: Option<WsConfigCmd>,
    },
    /// Snap modified components (on the current lane, or main)
    Snap {
        /// components to snap (default: all modified)
        ids: Vec<String>,
        #[arg(short, long, default_value = "")]
        message: String,
        /// snap despite these component issues (names as `bitx status --json` shows them, comma separated; "*" for all)
        #[arg(short = 'i', long = "ignore-issues")]
        ignore_issues: Option<String>,
        /// snap the components even when unchanged
        #[arg(short, long)]
        unmodified: bool,
        /// snap on the version the workspace has, not the head (the head stays; legacy detachedHeads)
        #[arg(long)]
        detach_head: bool,
        /// don't snap the snapped components' dependents along
        #[arg(long)]
        skip_auto_snap: bool,
        /// run the env's whole build pipeline locally (then the snap/tag pipeline) and store its artifacts in the new versions
        #[arg(short = 'b', long)]
        build: bool,
        /// don't build the components of file:// scopes (built by default: nothing else builds them)
        #[arg(long)]
        skip_build: bool,
        /// with the build: tasks to skip, comma-separated: a task name, an aspect id or `<aspect-id>:<task-name>`
        #[arg(long)]
        skip_tasks: Option<String>,
        /// with the build: don't run the components' tests (the env's tester task)
        #[arg(long)]
        skip_tests: bool,
        /// with the build: test failures don't fail it
        #[arg(long)]
        loose: bool,
        /// with the build: keep the new versions when it fails (unbuilt)
        #[arg(long)]
        ignore_build_errors: bool,
    },
    /// Tag new and modified components with semver versions (on main)
    ///
    /// Like `bit tag`. A file:// scope's components are built locally (compile, pack); bit.cloud's build on Ripple
    /// after export.
    #[command(alias = "t")]
    Tag {
        /// components to tag (ids, names or patterns, optionally with a version: `ui/button@2.0.0`);
        /// default: new, modified and snapped components
        ids: Vec<String>,
        #[arg(short, long, default_value = "")]
        message: String,
        /// tag with this version
        #[arg(short = 'v', long = "ver")]
        ver: Option<String>,
        /// major, premajor, minor, preminor, patch, prepatch or prerelease (default patch)
        #[arg(short = 'l', long)]
        increment: Option<String>,
        /// pre-release identifier ("dev" gives 1.0.1-dev.0)
        #[arg(long)]
        prerelease_id: Option<String>,
        #[arg(short, long)]
        patch: bool,
        #[arg(long)]
        minor: bool,
        #[arg(long)]
        major: bool,
        /// --increment prerelease, with an optional identifier
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        pre_release: Option<String>,
        /// release type of auto-tagged dependents
        #[arg(long)]
        auto_tag_increment: Option<String>,
        /// bump this many times
        #[arg(long, default_value_t = 1)]
        increment_by: u32,
        /// bump each component by its API change: breaking → major, new API → minor, else patch - the default when
        /// no release type or version is given (--patch, --minor, --major, --ver, --versions-file choose one instead)
        #[arg(long, conflicts_with_all = ["patch", "minor", "major", "pre_release", "ver", "increment", "versions_file"])]
        from_api: bool,
        /// include unmodified components
        #[arg(short = 'u', long)]
        unmodified: bool,
        /// only components whose head is a snap
        #[arg(long)]
        snapped: bool,
        /// don't tag dependents
        #[arg(long)]
        skip_auto_tag: bool,
        /// tag despite these component issues (names as `bitx status --json` shows them, comma separated; "*" for all)
        #[arg(short = 'i', long = "ignore-issues")]
        ignore_issues: Option<String>,
        /// only record what would be tagged (.bitmap), no versions: `bitx tag --persist` tags them
        #[arg(long)]
        soft: bool,
        /// tag what `--soft` recorded (`--persist=skip-build`: without the local build)
        #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "skip-build")]
        persist: Option<String>,
        /// a file of `component-id: version` lines: those components, with those versions
        #[arg(long, value_name = "FILE")]
        versions_file: Option<String>,
        /// tag even when the workspace isn't at the component's head (a hotfix on an older version)
        #[arg(short = 'I', long)]
        ignore_newest_version: bool,
        /// with the build: don't run the components' tests (the env's tester task)
        #[arg(long)]
        skip_tests: bool,
        /// with the build: tasks to skip, comma-separated: a task name, an aspect id or `<aspect-id>:<task-name>`
        #[arg(long)]
        skip_tasks: Option<String>,
        #[arg(long, hide = true)]
        disable_tag_pipeline: bool,
        /// with the build: keep the new versions when it fails (unbuilt)
        #[arg(long)]
        ignore_build_errors: bool,
        /// fetch the components' dependencies first (from a dependent's scope when their own lacks them): fails when
        /// one is found nowhere
        #[arg(long)]
        rebuild_deps_graph: bool,
        #[arg(long, hide = true)]
        no_lock_deps: bool,
        #[arg(long, hide = true)]
        skip_published_versions: bool,
        #[arg(long, hide = true)]
        fail_fast: bool,
        /// with the build: test failures don't fail it
        #[arg(long)]
        loose: bool,
        /// run the env's whole build pipeline locally (then the snap/tag pipeline) and store its artifacts in the new versions
        #[arg(short = 'b', long)]
        build: bool,
        /// don't build the components of file:// scopes (built by default: nothing else builds them)
        #[arg(long)]
        skip_build: bool,
        #[arg(long, hide = true, num_args = 0..=1, default_missing_value = "vim")]
        editor: Option<String>,
        #[arg(long, hide = true)]
        unmerged: bool,
        #[arg(long, hide = true)]
        detach_head: bool,
    },
    /// Undo local snaps that weren't exported (back to where the remote has them)
    Reset {
        /// components to reset (ids, names or patterns: `scope/*` one level, `scope/**` any depth)
        ids: Vec<String>,
        /// every component with local snaps
        #[arg(short, long)]
        all: bool,
        /// only the latest local snap of each component
        #[arg(long)]
        head: bool,
        /// drop what `bitx tag --soft` recorded (no versions are touched)
        #[arg(long)]
        soft: bool,
        /// reset even when another component's local version depends on a version being dropped
        #[arg(short, long)]
        force: bool,
        /// no confirmation: without ids, every component with local snaps (legacy's non-interactive reset)
        #[arg(short, long)]
        silent: bool,
        /// only the components that were never exported: every one with local snaps goes back to new
        #[arg(long, conflicts_with_all = ["ids", "head", "soft", "all"])]
        never_exported: bool,
    },
    /// Move components to another version (head, head~N, latest, x.y.z) or drop local changes
    ///
    /// `reset` drops local changes; otherwise local changes are merged into the version checked out.
    #[command(alias = "U")]
    Checkout {
        /// head (after fetching the remote) · head~N · latest (semver) · reset · a specific version
        to: String,
        /// component patterns (ids, names, `scope/*` one level, `scope/**` any depth; default: all)
        patterns: Vec<String>,
        /// all components (the default when no pattern is given)
        #[arg(short = 'a', long)]
        all: bool,
        /// how to resolve merge conflicts: manual (conflict markers), ours or theirs
        #[arg(short = 'r', long, value_name = "STRATEGY")]
        auto_merge_resolve: Option<String>,
        /// same as --auto-merge-resolve manual
        #[arg(long)]
        manual: bool,
        /// don't merge: keep the workspace files as they are
        #[arg(long, conflicts_with = "force_theirs")]
        force_ours: bool,
        /// don't merge: overwrite with the incoming files
        #[arg(long)]
        force_theirs: bool,
        /// `head` on a lane: don't bring in lane components that aren't in the workspace
        #[arg(short = 'e', long)]
        workspace_only: bool,
        /// don't install dependencies after the checkout
        #[arg(short = 'x', long)]
        skip_dependency_installation: bool,
        /// list every file written, merged or removed
        #[arg(short = 'v', long)]
        verbose: bool,
        #[arg(short = 'i', long, hide = true)]
        interactive_merge: bool,
        #[arg(long, hide = true)]
        include_new_from_scope: bool,
        /// show what would change (versions, unsnapped files carried, conflicts, files removed) and change nothing
        #[arg(long)]
        dry_run: bool,
        /// the result (with --dry-run: the plan) as JSON; a refusal is a JSON error with a reason, and exits 1
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// Switch the workspace to another lane (or main), local changes merged
    ///
    /// Every component moves to its head there. Unsnapped changes that would conflict stop the switch before anything
    /// changes (unless --auto-merge-resolve, --force-ours or --force-theirs), and the ones it touches are stashed
    /// first. `switch -` goes back to the previous lane, with those changes restored as they were.
    Switch {
        /// main, a lane id (scope/name), a local lane's name, or `-` for the previous lane
        lane: String,
        /// show what would change (versions, unsnapped files carried, conflicts, files removed) and change nothing
        #[arg(long)]
        dry_run: bool,
        /// use the lane / main state already in the local scope (no fetch)
        #[arg(long)]
        skip_fetch: bool,
        /// how to resolve merge conflicts: manual (conflict markers), ours or theirs
        #[arg(short = 'r', long, value_name = "STRATEGY")]
        auto_merge_resolve: Option<String>,
        /// same as --auto-merge-resolve manual
        #[arg(long)]
        manual: bool,
        /// don't merge: keep the workspace files as they are
        #[arg(long, conflicts_with = "force_theirs")]
        force_ours: bool,
        /// don't merge: overwrite with the incoming files
        #[arg(long)]
        force_theirs: bool,
        /// only the components already in the workspace
        #[arg(long)]
        workspace_only: bool,
        /// don't install dependencies afterwards
        #[arg(short = 'x', long)]
        skip_dependency_installation: bool,
        /// list every component and file
        #[arg(short = 'v', long)]
        verbose: bool,
        /// the target's latest head on the remote (legacy's flag, which always fetched first): same as --fetch
        #[arg(long = "head", hide = true)]
        head: bool,
        #[arg(short = 'a', long = "get-all", hide = true)]
        _get_all: bool,
        /// fetch the target's latest heads before switching (by default a lane or main the workspace has is
        /// switched to as it is, and the remote is checked in the background - unless a component would go back to
        /// an older version or a merge conflicts, which fetches first too)
        #[arg(long)]
        fetch: bool,
        /// only the lane's components matching this pattern (into an empty workspace)
        #[arg(short = 'p', long)]
        pattern: Option<String>,
        /// a local name for a remote lane (doesn't change its name on the remote)
        #[arg(short = 'n', long)]
        alias: Option<String>,
        #[arg(short = 'j', long)]
        json: bool,
        /// create and check out a git branch named after the lane
        #[arg(long)]
        branch: bool,
    },
    /// The current lane's and main's remote heads, fetched (what an offline-first switch does in the background)
    #[command(name = "refresh-heads", hide = true)]
    RefreshHeads,
    /// TypeScript type errors in components (by default new and modified ones)
    ///
    /// Each file is checked in its tsconfig's project.
    CheckTypes {
        pattern: Option<String>,
        /// accepted before the components, as agents write it (`check-types -c "<ids>"`): the pattern follows
        #[arg(short = 'c', long = "components", hide = true)]
        _components: bool,
        /// all components, not only new and modified
        #[arg(short, long, alias = "all", short_alias = 'a')]
        unmodified: bool,
        /// exit with code 1 when errors are found
        #[arg(long)]
        strict: bool,
        #[arg(short, long)]
        json: bool,
    },
    /// Components' public API from source: every export and its signature (default: changed ones)
    ///
    /// Native; by default the new and modified components.
    #[command(alias = "schema")]
    Api {
        pattern: Option<String>,
        /// all components, not only new and modified
        #[arg(short, long, alias = "all", short_alias = 'a')]
        unmodified: bool,
        /// complete signatures (classes and interfaces in full)
        #[arg(long)]
        full: bool,
        /// what changed in the API since each component's current version (or a git revision: --base)
        #[arg(short, long)]
        diff: bool,
        /// with --diff: syntax verdicts only, without the workspace's TypeScript judging the type changes
        #[arg(long)]
        syntax: bool,
        /// with --diff: compare with a git revision (a branch, tag or sha) instead of each component's version - the
        /// default, at where the branch left main, when no component has a version yet
        #[arg(long, value_name = "REV")]
        base: Option<String>,
        #[arg(short, long)]
        json: bool,
    },
    /// Who uses what you're changing: your scope, your organization, other organizations
    ///
    /// Per change, from bit.cloud and the workspace.
    Impact {
        pattern: Option<String>,
        /// the workspace's dependents only, without asking bit.cloud
        #[arg(long)]
        offline: bool,
        /// every scope and change, with the components behind each count
        #[arg(short, long)]
        details: bool,
        #[arg(short, long, conflicts_with = "markdown")]
        json: bool,
        /// the report as GitHub-flavored Markdown (a pull request comment, a job summary): the verdict, a table of
        /// the API changes, each consumer's uses linked to their lines, the signatures as diffs
        #[arg(long)]
        markdown: bool,
        /// measure from a git revision (a PR's base branch, a release tag): the components whose files differ from it,
        /// what changed in their public API, and who uses them - no snap, no export
        #[arg(long, value_name = "REV")]
        base: Option<String>,
        /// another repository that uses these packages (a path or a git URL; repeatable): what the API changes do
        /// to its code, file by file - read only, nothing installed or built there (a URL is cloned shallow)
        #[arg(long, value_name = "PATH|URL")]
        repo: Vec<String>,
        /// a published npm package that uses these packages (`name`, `name@version`; repeatable): the same, on
        /// its tarball from the registry
        #[arg(long, value_name = "NAME")]
        package: Vec<String>,
        /// exit 1 on: breaking, review (plus unchecked consumers), or never (the default)
        ///
        /// breaking: a breaking API change or a consumer that breaks. review: those, a change or consumer to
        /// review, or a consumer TypeScript checked none of (not-checked) or couldn't read (unknown). An API that
        /// couldn't be worked out fails either. The report is the same; a final line says what failed (on stderr
        /// after --json or --markdown).
        #[arg(long, default_value = "never", value_parser = crate::ci_cmds::parse_fail_on, value_name = "breaking|review|never")]
        fail_on: crate::ci_cmds::FailOn,
    },
    /// Lint components with their env's linter (ESLint and its config)
    ///
    /// By default all components.
    Lint {
        pattern: Option<String>,
        /// only new and modified components
        #[arg(short, long)]
        changed: bool,
        /// fix what can be fixed
        #[arg(short, long)]
        fix: bool,
        /// the kinds of fixes: problem, suggestion, layout (comma separated)
        #[arg(long)]
        fix_type: Option<String>,
        #[arg(short, long)]
        json: bool,
    },
    /// Format components with their env's formatter (Prettier and its config)
    ///
    /// By default all components.
    Format {
        pattern: Option<String>,
        /// only new and modified components
        #[arg(short, long)]
        changed: bool,
        /// only report unformatted files
        #[arg(long)]
        check: bool,
        #[arg(short, long)]
        json: bool,
    },
    /// Recompile components as their files change (only the components a change touches)
    Watch,
    /// Show the global directories of Bit and bitx (cache, logs, config, package store)
    Globals {
        #[arg(short, long)]
        json: bool,
    },
    /// bitx's package store and runtimes in ~/.bitx
    #[command(subcommand)]
    Store(StoreCmd),
    /// Remove cached data (status, compile, install state); the next commands rebuild it
    #[command(name = "clear-cache", visible_alias = "cc")]
    ClearCache {
        /// clear a remote scope's memory cache (not supported yet)
        #[arg(short, long)]
        remote: Option<String>,
    },
    /// Run components' tests (by default new and modified components)
    ///
    /// Each component's package test script, else its env's tester.
    #[command(alias = "at")]
    Test {
        /// component patterns (ids, names, `scope/*` one level, `scope/**` any depth) or spec file paths
        args: Vec<String>,
        /// test every component, not only new and modified ones
        #[arg(short = 'u', long)]
        unmodified: bool,
        /// DEPRECATED (use --unmodified)
        #[arg(short, long, hide = true)]
        all: bool,
        /// write the results as JUnit XML into this file
        #[arg(long, value_name = "FILEPATH")]
        junit: Option<PathBuf>,
        /// the results as JSON, legacy's shape: per env `{ data: { components, errors } }` (--summary: the totals)
        #[arg(short = 'j', long)]
        json: bool,
        /// no tester output, only the final pass/fail headline (with --json: the summary object)
        #[arg(long)]
        summary: bool,
        /// test only the components assigned this env
        #[arg(short = 'e', long, value_name = "ID")]
        env: Option<String>,
        /// DEPRECATED (use the pattern: "scopeName/**"): the scope to test
        #[arg(short = 's', long, value_name = "SCOPE-NAME", hide = true)]
        scope: Option<String>,
        /// list the components that have no tests (legacy's; bitx leaves them out)
        #[arg(long, hide = true)]
        verbose: bool,
        /// legacy's watch mode (not in bitx: the tests run once)
        #[arg(short = 'w', long, hide = true)]
        watch: bool,
        /// legacy's debug mode (not in bitx: the tests run as usual)
        #[arg(short = 'd', long, hide = true)]
        debug: bool,
        /// legacy's code coverage (not in bitx yet: the tests run without it)
        #[arg(long, hide = true)]
        coverage: bool,
        /// re-record failing snapshots (not in bitx yet: the tests run as usual)
        #[arg(long, hide = true)]
        update_snapshot: bool,
        /// accepted before the components, as agents write it (`test -c "<ids>"`): the patterns follow
        #[arg(short = 'c', long = "components", hide = true)]
        _components: bool,
    },
    /// Stop tracking components in the workspace (their files deleted; the remote is unchanged)
    #[command(alias = "rm")]
    Remove {
        /// component names, ids, directories or patterns
        #[arg(required = true)]
        patterns: Vec<String>,
        /// remove modified components, and new ones other components import
        #[arg(short, long)]
        force: bool,
        /// keep tracking them in .bitmap, as new components
        #[arg(short, long)]
        track: bool,
        /// keep their files
        #[arg(long)]
        keep_files: bool,
        /// don't ask for confirmation
        #[arg(short, long)]
        silent: bool,
    },
    /// Soft-delete components (removed from the remote on the next snap and export)
    ///
    /// `recover` undoes it.
    Delete {
        #[arg(required = true)]
        patterns: Vec<String>,
        /// on a lane: delete them from main too, once the lane is merged
        #[arg(long)]
        update_main: bool,
        /// only versions in this semver range
        #[arg(long)]
        range: Option<String>,
        /// only these snaps (comma-separated)
        #[arg(long, value_delimiter = ',')]
        snaps: Vec<String>,
        /// don't ask for confirmation
        #[arg(short, long)]
        silent: bool,
        /// delete them from the remote scope for good (irreversible; a human confirms it)
        #[arg(long)]
        hard: bool,
        /// with --hard: delete them even when other components depend on them
        #[arg(short, long)]
        force: bool,
        /// on a lane: delete them from this lane only
        #[arg(long)]
        lane: bool,
    },
    /// Rename a component (an exported one: a new component, the original deleted or deprecated)
    Rename {
        current: String,
        new_name: String,
        /// the new component's scope
        #[arg(short, long)]
        scope: Option<String>,
        /// update the imports of it in every workspace component
        #[arg(short, long)]
        refactor: bool,
        /// keep file names, identifiers and (unless --path) the directory
        #[arg(long)]
        preserve: bool,
        /// deprecate the original instead of deleting it
        #[arg(long)]
        deprecate: bool,
        /// the directory (workspace-relative) the component moves to - also with --preserve
        #[arg(short, long)]
        path: Option<String>,
        /// show the files it would rename and where the component would go, without changing anything
        #[arg(long)]
        dry_run: bool,
        #[arg(long, hide = true)]
        ast: bool,
        #[arg(long, hide = true)]
        delete: bool,
    },
    /// Rebuild snapped components' Versions and compare them with the stored ones (debug)
    #[cfg(feature = "dev-tools")]
    #[command(name = "debug-rebuild", hide = true)]
    DebugRebuild {
        pattern: Option<String>,
        #[arg(long)]
        details: bool,
        #[arg(long)]
        json: bool,
    },
    /// Compare bit.cloud's importer with the scope servers, exhaustively (debug)
    #[cfg(feature = "dev-tools")]
    #[command(hide = true)]
    ImporterCheck {
        /// components (default: the workspace's exported ones)
        ids: Vec<String>,
        /// lanes to compare too (scope/name)
        #[arg(long = "lane")]
        lanes: Vec<String>,
        /// scopes at a time
        #[arg(short, long, default_value_t = 8)]
        jobs: usize,
    },
    /// List component templates (the generator envs' in workspace.jsonc, else Bit's core ones)
    Templates {
        /// show hidden templates too
        #[arg(short = 's', long)]
        show_all: bool,
        /// only the templates of this aspect (env)
        #[arg(short, long)]
        aspect: Option<String>,
        #[arg(short, long)]
        json: bool,
    },
    /// Create a new workspace from a starter (bitx templates outside a workspace lists them)
    New {
        template: String,
        name: String,
        /// the aspect (env) that registers the starter
        #[arg(short, long, visible_short_alias = 't', alias = "template", alias = "env")]
        aspect: Option<String>,
        /// the workspace's defaultScope (in workspace.jsonc)
        #[arg(short, long)]
        default_scope: Option<String>,
        /// no Git repository
        #[arg(short, long, alias = "standalone")]
        skip_git: bool,
        /// none of the starter's components
        #[arg(short, long)]
        empty: bool,
        /// in the current directory instead of a new one
        #[arg(short, long)]
        current_dir: bool,
        /// the AI agent instructions file: claude, cursor, copilot (default AGENTS.md)
        #[arg(long, value_name = "TYPE", num_args = 0..=1, default_missing_value = "")]
        agent: Option<String>,
        /// load the starter from the --aspect of the workspace at this path
        #[arg(long, value_name = "WORKSPACE-PATH")]
        load_from: Option<PathBuf>,
    },
    /// Create components from a template (bitx templates lists them)
    Create {
        template: String,
        #[arg(required = true)]
        names: Vec<String>,
        /// the components' namespace (nested dirs inside the scope)
        #[arg(short, long)]
        namespace: Option<String>,
        /// the components' scope (default: the workspace's defaultScope)
        #[arg(short, long)]
        scope: Option<String>,
        /// the aspect (env) of the template, when names repeat
        #[arg(short, long, visible_short_alias = 't', alias = "template")]
        aspect: Option<String>,
        /// where in the workspace (default: defaultDirectory, `<scope>/<namespace>/<name>`)
        #[arg(short, long)]
        path: Option<String>,
        /// the components' env, over the template's and the variants'
        #[arg(short, long)]
        env: Option<String>,
        /// replace existing files at the target location
        #[arg(short, long)]
        force: bool,
    },
    /// A new component from an existing one (in the workspace or on its scope)
    Fork {
        /// the component to fork: a workspace component, or scope/name[@version] on bit.cloud
        source: String,
        /// the new component's name (default: the original's)
        target_name: Option<String>,
        /// the new component's scope (default: the workspace's)
        #[arg(short, long)]
        scope: Option<String>,
        /// where it goes
        #[arg(short, long)]
        path: Option<String>,
        /// update the imports of the original in the workspace
        #[arg(short, long)]
        refactor: bool,
        /// don't install packages afterwards
        #[arg(short = 'x', long)]
        skip_dependency_installation: bool,
        /// the new component's env
        #[arg(short, long)]
        env: Option<String>,
        /// keep file names and identifiers
        #[arg(long)]
        preserve: bool,
        /// don't record the original (forkedFrom)
        #[arg(long)]
        no_link: bool,
        /// none of the original's configuration
        #[arg(long)]
        skip_config: bool,
        #[arg(long, hide = true)]
        ast: bool,
    },
    /// Merge diverged component history (local and remote moved) into a merge snap
    ///
    /// Files are 3-way merged.
    Merge {
        pattern: Option<String>,
        /// how conflicts resolve: ours, theirs or manual (conflict markers)
        #[arg(short = 'r', long, value_name = "STRATEGY")]
        auto_merge_resolve: Option<String>,
        /// leave conflict markers
        #[arg(long)]
        manual: bool,
        /// revert an unresolved merge
        #[arg(long)]
        abort: bool,
        /// snap a resolved merge (both heads as parents)
        #[arg(long)]
        resolve: bool,
        /// don't snap the merges
        #[arg(long)]
        no_snap: bool,
        /// the merge snap's message
        #[arg(short, long)]
        message: Option<String>,
        #[arg(short = 'x', long, hide = true)]
        skip_dependency_installation: bool,
        #[arg(long, hide = true)]
        verbose: bool,
        #[arg(long, hide = true)]
        ours: bool,
        #[arg(long, hide = true)]
        theirs: bool,
        #[arg(long, hide = true)]
        build: bool,
    },
    /// Undo `delete`
    Recover {
        pattern: String,
        /// don't install packages when importing
        #[arg(short = 'x', long)]
        skip_dependency_installation: bool,
        #[arg(long, hide = true)]
        skip_write_config_files: bool,
        /// where a component not in the workspace is written back (default: the workspace's defaultDirectory)
        #[arg(long)]
        path: Option<String>,
    },
    /// Deprecate components (recorded on the next snap or tag)
    #[command(alias = "d")]
    Deprecate {
        /// component name, id, directory or pattern
        pattern: String,
        /// the component that replaces it (one component only)
        #[arg(long)]
        new_id: Option<String>,
        /// deprecate only versions in this semver range
        #[arg(long)]
        range: Option<String>,
    },
    /// Write components' config into a component.json in their directories (instead of .bitmap)
    #[command(name = "eject-conf")]
    EjectConf {
        /// component name, id, directory or pattern
        pattern: String,
        /// mark propagate true, so the workspace variants still apply on top of component.json
        #[arg(short, long)]
        propagate: bool,
        /// override the file if it exists
        #[arg(short, long = "override")]
        override_: bool,
    },
    /// Mark components internal, hidden by default in the UI (recorded on the next snap or tag)
    Internalize {
        /// component name, id, directory or pattern
        pattern: Option<String>,
        /// remove the internal mark from the matching components
        #[arg(short, long)]
        revert: bool,
        /// list the components currently marked as internal
        #[arg(short, long)]
        list: bool,
        #[arg(short, long)]
        json: bool,
    },
    /// Remove components' deprecation (recorded on the next snap or tag)
    Undeprecate {
        /// component name, id, directory or pattern
        pattern: String,
    },
    /// What changed in components: files, dependencies, env, configuration
    Diff {
        /// component names, ids or patterns (default: every changed component)
        pattern: Option<String>,
        /// compare from this version (default: the version the workspace is at)
        version: Option<String>,
        /// compare to this version (default: the workspace)
        to_version: Option<String>,
        /// what a version (or the current one) changed: against its parent
        #[arg(short, long)]
        parent: bool,
        /// only file diffs of these component-relative paths (comma-separated)
        #[arg(long, value_delimiter = ',')]
        file: Vec<String>,
        /// only file diffs
        #[arg(long)]
        files_only: bool,
        /// only dependency, env and configuration changes
        #[arg(long)]
        configs_only: bool,
        /// changed files (A/M/D) and changed config categories
        #[arg(long)]
        name_only: bool,
        /// like --name-only, with line counts
        #[arg(long)]
        stat: bool,
        /// legacy's JSON
        #[arg(short, long)]
        json: bool,
        /// don't page long output
        #[arg(long)]
        no_pager: bool,
        /// accepted for compatibility (bitx's output is always detailed)
        #[arg(short, long, hide = true)]
        verbose: bool,
        /// accepted for compatibility
        #[arg(short, long, hide = true)]
        table: bool,
    },
    /// A component's metadata, files, aspects and dependencies
    Show {
        /// component name or id (`scope/name[@version]`)
        id: String,
        /// legacy's JSON (show fragments)
        #[arg(short, long)]
        json: bool,
        /// the component's head on its remote scope
        #[arg(short, long)]
        remote: bool,
        /// legacy's table
        #[arg(long)]
        classic: bool,
        /// with --json: legacy's ConsumerComponent JSON (manuallyRemovedDependencies, manuallyAddedDependencies)
        #[arg(short, long)]
        legacy: bool,
        /// legacy's `--compare` (legacy-only there: its new show, and its JSON, ignore it): accepted, ignored
        #[arg(short = 'c', long, hide = true)]
        compare: bool,
    },
    /// Run a scope action on a remote (legacy `bit run-action`)
    ///
    /// e.g. FetchMissingDeps `{"ids": ["scope/name@version"]}`
    #[command(name = "run-action")]
    RunAction {
        name: String,
        remote: String,
        /// the action's options, as JSON
        options: Option<String>,
    },
    /// Continuous-integration commands: verify, pr, merge
    #[command(subcommand)]
    Ci(CiCmd),
    /// Manage Ripple CI jobs on bit.cloud: list, log, errors, retry, stop, simulate
    Ripple {
        #[command(subcommand)]
        cmd: Option<RippleCmd>,
    },
    /// Show workspace component status
    #[command(
        alias = "s",
        after_help = "Environment:\n  BITX_NO_CACHE=1       don't use the caches (file hashes, detected imports, extracted APIs, TypeScript's verdicts)\n  BITX_NO_BACKGROUND=1  macOS, Linux: don't judge the API verdicts the cache lacks with TypeScript in the background (never in CI)\n  BITX_STATUS_LIVE=0    Windows: in a terminal, print once with the API verdicts instead of adding them when they're ready"
    )]
    Status {
        /// output JSON
        #[arg(short, long)]
        json: bool,
        /// list the changed files and reasons of each modified component
        #[arg(short, long)]
        verbose: bool,
        /// list every component (no truncated sections)
        #[arg(long, visible_alias = "all")]
        expand: bool,
        /// show non-blocking issues
        #[arg(short, long)]
        warnings: bool,
        /// legacy Bit output format
        #[arg(long)]
        classic: bool,
        /// also what main has that the current lane doesn't (fetches main's heads)
        #[arg(short = 'l', long, visible_alias = "lanes")]
        updates: bool,
        /// exit with code 1 if any component has issues, warnings included (CI)
        #[arg(long)]
        strict: bool,
        /// exit with code 1 only for issues that block snap/tag (CI)
        #[arg(long)]
        fail_on_error: bool,
        /// new and modified components from their files alone: much faster, no dependency, config or API check
        #[arg(long)]
        quick: bool,
        /// legacy's speed switch: accepted (bitx's status is already fast, and always checks everything)
        #[arg(short = 'c', long, hide = true)]
        ignore_circular_dependencies: bool,
    },
    /// New and modified components from their files alone, ids only (legacy's mini-status; `status --quick` is
    /// bitx's view)
    #[command(name = "mini-status", alias = "ms", hide = true)]
    MiniStatus {
        /// only the components matching this pattern
        pattern: Option<String>,
        /// also the issues of the new and modified components (runs the full status)
        #[arg(long)]
        show_issues: bool,
        /// legacy's speed switch for --show-issues: accepted
        #[arg(short = 'c', long)]
        ignore_circular_dependencies: bool,
        #[arg(short, long)]
        json: bool,
    },
    /// The direct dependencies of the components matching a pattern
    #[command(name = "get-deps")]
    GetDeps {
        /// component ids, names or patterns (comma-separated)
        pattern: String,
        #[arg(short, long)]
        json: bool,
        /// one list of every dependency, not grouped by component
        #[arg(short, long)]
        flat: bool,
        /// only component dependencies, not packages
        #[arg(short = 'c', long)]
        components_only: bool,
    },
    /// A file's history: the versions of its component that changed it, with each change
    #[command(name = "log-file")]
    LogFile {
        /// the file, relative to the current directory
        filepath: String,
        /// one line per version
        #[arg(short = 'o', long)]
        one_line: bool,
        #[arg(short, long)]
        json: bool,
    },
    /// Insights on the component graph: circular dependencies, duplicate dependencies
    Insights {
        /// the insights to run (default: all; --list names them)
        names: Vec<String>,
        /// list the insights
        #[arg(short, long)]
        list: bool,
        #[arg(short, long)]
        json: bool,
        /// cycles between components outside the workspace too
        #[arg(long)]
        include_deps: bool,
    },
    /// List workspace components
    #[command(alias = "ls")]
    List {
        /// name patterns, e.g. 'ui/*' or 'ui' (matches the namespace)
        patterns: Vec<String>,
        /// only components using an env (substring match)
        #[arg(long)]
        env: Option<String>,
        /// only components of a scope (substring match)
        #[arg(short, long)]
        scope: Option<String>,
        /// only modified components (changed or dependency updates)
        #[arg(long)]
        changed: bool,
        /// only components behind the latest version (their remote's too)
        #[arg(short = 'o', long)]
        outdated: bool,
        /// only new components
        #[arg(long)]
        new: bool,
        /// flat list sorted by: date | dependents | uses | name
        #[arg(long)]
        sort: Option<String>,
        #[arg(short, long)]
        json: bool,
        /// every component stored in the local scope (imported dependencies too)
        #[arg(short, long)]
        local_scope: bool,
        /// only a namespace's components (`ui`, or with wildcards `*/ui`)
        #[arg(short, long)]
        namespace: Option<String>,
        /// only the component ids, one per line, unformatted
        #[arg(short, long)]
        ids: bool,
    },
    /// Update dependencies of components and snap (or tag) them, from a new bare scope
    ///
    /// Native; Ripple CI's "update dependents" step (legacy's private `update-dependencies`). DATA is a JSON array of
    /// {"componentId", "dependencies": ["scope/name@<version|range>"], "versionToTag"?, "versionToSnap"?}.
    #[command(name = "update-dependencies", hide = true)]
    UpdateDependencies {
        /// the components and their dependencies (JSON)
        data: String,
        /// tag once the build is completed (by default it snaps)
        #[arg(long)]
        tag: bool,
        /// simulation purpose: the versions to snap and the dependencies as given; never pushed
        #[arg(long)]
        simulation: bool,
        /// export the updated objects to the original scopes once tagged/snapped
        #[arg(long)]
        push: bool,
        /// message to be saved as part of the version log (default "update-dependencies")
        #[arg(long)]
        message: Option<String>,
        /// username to be saved as part of the version log (default "ci")
        #[arg(long)]
        username: Option<String>,
        /// email to be saved as part of the version log (default "ci@bit.dev")
        #[arg(long)]
        email: Option<String>,
        /// the lane the components are on: fetched from the lane scope, snapped on the lane
        #[arg(long, value_name = "LANE_ID")]
        lane: Option<String>,
        /// avoid throwing an error when running on a non-new scope
        #[arg(long)]
        skip_new_scope_validation: bool,
        /// (tests, benchmarks) build only what bitx runs natively (not through Bit's runtime), the build recorded as failed
        #[arg(long, hide = true)]
        partial: bool,
        /// write the exit code to this file as `{"exitCode": N}`
        #[arg(long, value_name = "PATH")]
        save_exit_code_file: Option<PathBuf>,
    },
    /// Tag components from a new bare scope, reusing their snaps' build (legacy's private `_tag`)
    ///
    /// Native; Ripple CI's release after a merge. DATA is a JSON array of {"componentId" (with the snap's version),
    /// "dependencies"?, "versionToTag"?, "prereleaseId"?, "message"?}.
    #[command(name = "_tag", hide = true)]
    TagFromScope {
        /// the components to tag (JSON)
        data: String,
        /// export the updated objects to the original scopes once done
        #[arg(long)]
        push: bool,
        /// run the full build pipeline instead of using the saved artifacts from the last snap
        #[arg(long, visible_alias = "rebuild")]
        rebuild_artifacts: bool,
        /// ignore the package.json created by the last snap
        #[arg(long)]
        ignore_last_pkg_json: bool,
        /// a component checked out to an older version: the new version becomes the head
        #[arg(long)]
        override_head: bool,
        /// tag an older version without moving the head
        #[arg(long)]
        detach_head: bool,
        /// tag even when the version given is older than the head
        #[arg(short = 'I', long)]
        ignore_newest_version: bool,
        /// the message of components whose data has none (default: the snap's message)
        #[arg(short, long)]
        message: Option<String>,
        /// one version for components whose data has no versionToTag
        #[arg(short = 'v', long = "ver")]
        ver: Option<String>,
        /// major, premajor, minor, preminor, patch, prepatch or prerelease (default patch)
        #[arg(short = 'l', long)]
        increment: Option<String>,
        /// pre-release identifier ("dev" gives 1.0.1-dev.0)
        #[arg(long)]
        prerelease_id: Option<String>,
        #[arg(short, long)]
        patch: bool,
        #[arg(long)]
        minor: bool,
        #[arg(long)]
        major: bool,
        /// --increment prerelease, with an optional identifier
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        pre_release: Option<String>,
        /// bump this many times
        #[arg(long, default_value_t = 1)]
        increment_by: u32,
        /// (tests, benchmarks) build only what bitx runs natively (not through Bit's runtime), the build recorded as failed
        #[arg(long, hide = true)]
        partial: bool,
        /// write the exit code to this file as `{"exitCode": N}`
        #[arg(long, value_name = "PATH")]
        save_exit_code_file: Option<PathBuf>,
    },
    /// Merge a remote lane into another lane or main via a bare-scope (not workspace)
    ///
    /// Native (legacy's private `_merge-lane`, what Bit Cloud's change requests run). To merge from a workspace, use
    /// "lane merge". The lane must be up-to-date with the other lane; diverged components that need a merge snap
    /// aren't merged from a bare scope yet.
    #[command(name = "_merge-lane", hide = true)]
    MergeLaneFromScope {
        /// lane-id to merge from or "main"
        from_lane: String,
        /// lane-id to merge to. default is "main"
        to_lane: Option<String>,
        /// partially merge the lane with the specified component-pattern
        #[arg(long)]
        pattern: Option<String>,
        /// if provided, it replaces the original message with this title and append squashed snaps messages
        #[arg(long)]
        title: Option<String>,
        /// same as --title flag but the title is base64 encoded
        #[arg(long)]
        title_base64: Option<String>,
        /// export the updated objects to the original scopes once done
        #[arg(long)]
        push: bool,
        /// in case of snap during the merge, run the build-pipeline (similar to bit snap --build)
        #[arg(long)]
        build: bool,
        /// skip deleting the lane readme component after merging
        #[arg(long)]
        keep_readme: bool,
        /// relevant for merging lanes into main, which by default squash.
        #[arg(long)]
        no_squash: bool,
        /// relevant for "--pattern". merge also dependencies of the given components
        #[arg(long)]
        include_deps: bool,
        /// helpful when last merge failed during export. do not skip components that seemed to be merged
        #[arg(long)]
        re_merge: bool,
        /// (tests, benchmarks) with --build: build only what bitx runs natively (not through Bit's runtime), the build recorded as failed
        #[arg(long, hide = true)]
        partial: bool,
        /// output as json format
        #[arg(short, long)]
        json: bool,
    },
    /// Complete the build of snapped or tagged components, from a bare scope
    ///
    /// Native; what Ripple CI runs.
    Sign {
        /// components to sign (`scope/name@version`; default: every component of the scope)
        ids: Vec<String>,
        /// DEPRECATED: this is now the default (sign components from multiple scopes)
        #[arg(long, hide = true)]
        multiple: bool,
        /// exit with code 0 even though the build failed
        #[arg(long)]
        always_succeed: bool,
        /// export the updated objects to the original scopes once done
        #[arg(long)]
        push: bool,
        /// fetch the components from the lane scope
        #[arg(long, value_name = "LANE_ID")]
        lane: Option<String>,
        /// allow signing components whose buildStatus is successful (for testing)
        #[arg(long)]
        rebuild: bool,
        /// sign components from the original scope (all components from the same scope)
        #[arg(long)]
        original_scope: bool,
        /// save the signed components locally on the bare-scope (for debugging)
        #[arg(long)]
        save_locally: bool,
        /// build in the workspace the last `--keep-workspace` sign kept, as it is (hand edits in its components,
        /// node_modules or config included): nothing checked out, installed or rewritten, no task cache. When there's
        /// none: a warning, and the sign builds in a new workspace
        #[arg(long)]
        reuse_capsules: bool,
        /// build the specified task(s) only (comma separated): a task's name or its aspect id
        #[arg(long)]
        tasks: Option<String>,
        /// write the exit code to this file as `{"exitCode": N}` (Ripple reads it)
        #[arg(long, value_name = "PATH")]
        save_exit_code_file: Option<PathBuf>,
        /// keep the build's workspace (`<scope>/tmp/sign-<id>`): to look into the build, or to edit it and rebuild
        /// with --reuse-capsules
        #[arg(long)]
        keep_workspace: bool,
        /// run only the tasks bitx supports natively (not through Bit's runtime), the rest skipped and the build
        /// recorded as failed (local benchmarking and tests; never pushed to bit.cloud)
        #[arg(long, hide = true)]
        partial: bool,
        /// print legacy's lines (task progress, error block, tsc-style errors): what Ripple's build summary parses
        #[arg(long)]
        legacy_output: bool,
        /// write the sign's report (every step and task per env and component, errors, timings) as JSON
        #[arg(long, value_name = "PATH")]
        save_report_file: Option<PathBuf>,
        /// write a report per component build into this directory: `summary.json`, and per component
        /// `components/<id>.json` (status, tasks, artifacts) and `components/<id>.log` (format: bitx-sign-report/1,
        /// docs/sign-report.md)
        #[arg(long, value_name = "DIR")]
        report_dir: Option<PathBuf>,
    },
    /// (dev) the schema artifact bitx's build records for each component (`<out>/<id>/artifacts/schema.json`, the
    /// layout of `bitx artifacts --out-dir`): a parity check against legacy's
    #[command(hide = true)]
    SchemaArtifacts {
        /// components (default: all)
        pattern: Option<String>,
        #[arg(long, value_name = "DIR")]
        out_dir: PathBuf,
        /// each component's version as legacy's schema there records it (`bitx artifacts --out-dir` layout): the
        /// version its build saw (a tag made from a built snap keeps the snap's build)
        #[arg(long, value_name = "DIR")]
        versions_from: Option<PathBuf>,
        /// with legacy's extractor (bundled, no Bit runtime) instead of bitx's own
        #[arg(long)]
        port: bool,
    },
    /// Compile workspace components with their envs' compilers (native)
    Compile {
        /// components to compile (default: all)
        ids: Vec<String>,
        /// recompile even when unchanged
        #[arg(long)]
        force: bool,
        /// list every error and unsupported component
        #[arg(short, long)]
        verbose: bool,
    },
    /// Build each component on its own, the way CI builds it, into the build directory
    ///
    /// Manifest mode: a package with its own build script builds with it (and its test script), as npm runs them.
    Build {
        /// components to build (default: the new and modified ones, their dependents and dependencies)
        ids: Vec<String>,
        /// build directory (default: outside the workspace, beside its capsules in the cache; the run says where)
        #[arg(long)]
        dir: Option<PathBuf>,
        /// include unmodified components (by default, only new and modified components are built)
        #[arg(short = 'u', long)]
        unmodified: bool,
        /// only these tasks, comma-separated: a task name, an aspect id or `<aspect-id>:<task-name>`
        #[arg(long)]
        tasks: Option<String>,
        /// tasks to skip, comma-separated: a task name, an aspect id or `<aspect-id>:<task-name>`
        #[arg(long)]
        skip_tasks: Option<String>,
        /// skip running component tests (the env's tester task)
        #[arg(long)]
        skip_tests: bool,
        /// allow the build to succeed even if tasks like tests fail
        #[arg(long)]
        loose: bool,
        /// run every task on every component: no results reused from earlier builds (same as BITX_TASK_CACHE=0)
        #[arg(long)]
        no_cache: bool,
        /// run the tasks in the capsules the last build left, as they are (hand edits to a dependency in their
        /// node_modules, an env's code or a config included): no package store clone, no relink, no component files
        /// rewritten, no task cache. Without ids: what the last build built. Fails when there's no earlier build
        #[arg(long)]
        reuse_capsules: bool,
    },
    /// Run an app: found and compiled natively, loading only that app
    ///
    /// The rest of the workspace isn't loaded.
    Run {
        /// app name (or its component id); optional when there's one app
        app: Option<String>,
        #[arg(short, long)]
        port: Option<u16>,
        /// don't compile first
        #[arg(long)]
        skip_compile: bool,
        /// recompile component changes while the app runs
        #[arg(short, long)]
        watch: bool,
        /// accepted like legacy's (which ignores it: the env decides dev mode)
        #[arg(short, long, hide = true)]
        dev: bool,
        /// don't open the browser when the app is ready
        #[arg(short, long)]
        no_browser: bool,
        /// arguments for the app, e.g. --args="--a=1 --b"
        #[arg(short, long, allow_hyphen_values = true)]
        args: Option<String>,
        #[arg(short, long, hide = true)]
        verbose: bool,
        /// (legacy's: don't watch; bitx watches only with --watch)
        #[arg(long, hide = true)]
        skip_watch: bool,
    },
    /// The components that depend on a component, directly or not
    ///
    /// From the workspace and from the scope.
    Dependents {
        /// component name or component id
        component_name: String,
        /// return the dependents in JSON format
        #[arg(short, long)]
        json: bool,
    },
    /// The units and their dependencies, in the terminal (or as Mermaid, DOT, JSON, an image)
    ///
    /// Without an id: every unit, apps and services first, then libraries - each with what it uses (→) and what
    /// uses it. With an id or name: its "uses" and "used by" trees. A pattern ("ui/**") shows the units it matches
    /// and what they use. A remote scope (org.scope) gives its components and the other scopes they use, an org its
    /// scopes - read only. --mermaid / --dot print text for GitHub Markdown or Graphviz; --svg / --png write an image
    /// to the temp dir.
    ///
    /// e.g. `bitx graph payments`, `bitx graph "ui/**" --mermaid`, `bitx graph db --dependents --depth 1`, `bitx graph
    /// --changed`, `bitx graph acme.payments`, `bitx graph acme`
    Graph {
        /// a component id, name or pattern ("ui/**"), a remote scope (org.scope) or an org; default: the workspace
        id: Option<String>,
        /// read the id as a remote scope or an org even when a workspace component has that name
        #[arg(short, long, num_args = 0..=1, default_missing_value = "")]
        remote: Option<String>,
        /// Graphviz layout of the image: bitx lays graphs out as "dot" (the default) only
        #[arg(long)]
        layout: Option<String>,
        /// a Mermaid flowchart (paste it into a ```mermaid block in GitHub Markdown)
        #[arg(long, conflicts_with_all = ["dot", "json", "svg", "png"])]
        mermaid: bool,
        /// Graphviz DOT text (e.g. `| dot -Tsvg`)
        #[arg(long, conflicts_with_all = ["json", "svg", "png"])]
        dot: bool,
        /// an SVG image in the temp dir
        #[arg(long, conflicts_with_all = ["json", "png"])]
        svg: bool,
        /// a PNG image in the temp dir
        #[arg(long, conflicts_with = "json")]
        png: bool,
        /// only what is at most N dependencies away (from the id; without one, from the units nothing uses)
        #[arg(long, value_name = "N")]
        depth: Option<usize>,
        /// only what uses the id (its dependents)
        #[arg(long, conflicts_with = "dependencies")]
        dependents: bool,
        /// only what the id uses (its dependencies)
        #[arg(long)]
        dependencies: bool,
        /// only the units this branch changed (since it left the default branch), what they use and what uses them
        #[arg(long)]
        changed: bool,
        /// only the dependency cycles
        #[arg(long)]
        cycles: bool,
        /// DEPRECATED: only the workspace's components, now the default
        #[arg(long, hide = true)]
        include_local_only: bool,
        /// every dependency, not only the workspace's components
        #[arg(long)]
        include_dependencies: bool,
        /// the nodes and edges as JSON
        #[arg(short, long)]
        json: bool,
    },
    /// Diagnose and troubleshoot workspace issues (all diagnoses, or one by name)
    Doctor {
        diagnosis_name: Option<String>,
        /// return diagnoses in json format
        #[arg(short, long)]
        json: bool,
        /// list all available diagnoses
        #[arg(long)]
        list: bool,
        /// save diagnoses to a file
        #[arg(short, long, value_name = "filePath", num_args = 0..=1, default_missing_value = "")]
        save: Option<String>,
        /// archive the workspace including diagnosis info (by default exclude node-modules and include .bit)
        #[arg(short, long, value_name = "filePath", num_args = 0..=1, default_missing_value = "")]
        archive: Option<String>,
        /// relevant for --archive. include node_modules in the archive file
        #[arg(short = 'n', long)]
        include_node_modules: bool,
        /// relevant for --archive. include public folder in the archive file
        #[arg(short = 'p', long)]
        include_public: bool,
        /// relevant for --archive. exclude .bit or .git/bit from the archive file
        #[arg(short = 'e', long)]
        exclude_local_scope: bool,
        /// run doctor checks on a remote scope
        #[arg(short, long, value_name = "remoteName")]
        remote: Option<String>,
        /// write a tar.gz for a bug report: the last commands' log, versions, the workspace's config files, npm
        /// registry settings, running processes, locks and disk space - secrets masked, no source files
        #[arg(long, value_name = "path", num_args = 0..=1, default_missing_value = "")]
        report: Option<String>,
    },
    /// Add an aspect to workspace.jsonc so the workspace loads it
    Use {
        /// the component ID of the aspect
        component_id: String,
    },
    /// Run a script the env defines (env.scripts())
    ///
    /// For the envs teambit.workspace/scripts allows.
    Script {
        /// the name of the script to run
        script_name: Option<String>,
        /// list all available scripts from all environments
        #[arg(short, long)]
        list: bool,
    },
    /// EXPERIMENTAL. Explain how a workspace component loads
    ///
    /// Stages, extension sources, env, issues.
    DebugLoad {
        /// the component id to load
        component_id: String,
        /// return the load trace in json format
        #[arg(short, long)]
        json: bool,
    },
    /// Why a package is installed: its versions, which components bring it in and through what
    Why {
        package: String,
        /// list every component (not just the first few per version)
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Check installed packages against osv.dev for malicious versions and vulnerabilities
    Audit {
        /// list every finding
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// Apps defined by workspace components
    #[command(subcommand, alias = "apps")]
    App(AppCmd),
    /// Export snapped components to their remote scopes (bit.cloud, or remotes in scope.json)
    #[command(alias = "e")]
    Export {
        /// only these components (names, ids or patterns; on a lane only with --all / --all-versions, to re-send these
        /// lane components - else a lane is exported as a whole)
        #[arg(value_name = "COMPONENT-PATTERNS")]
        patterns: Vec<String>,
        /// show what would be exported without sending anything
        #[arg(long)]
        dry_run: bool,
        /// every component and every version, even what the remote has (to repair a remote missing or corrupting them)
        #[arg(short = 'a', long)]
        all: bool,
        /// same as --all (legacy has both)
        #[arg(long)]
        all_versions: bool,
        /// after exporting, remove the components from the workspace and install them as packages
        #[arg(short = 'e', long)]
        eject: bool,
        /// open the Ripple CI job in the browser once bit.cloud started it
        #[arg(long)]
        open_browser: bool,
        /// per component, the versions sent
        #[arg(long)]
        verbose: bool,
        #[arg(short = 'j', long)]
        json: bool,
        /// finish an export the scopes hold as pending under this id (a direct export that failed to persist)
        #[arg(long, value_name = "EXPORT-ID")]
        resume: Option<String>,
        /// every component's head only, staged or not (a previous export failed but shows as exported locally)
        #[arg(long)]
        head_only: bool,
        /// to each scope's server directly, not bit.cloud's exporter (not recommended)
        #[arg(long)]
        origin_directly: bool,
        /// accepted like legacy's: bitx sends the artifacts it has and never fails on missing ones
        #[arg(long)]
        ignore_missing_artifacts: bool,
        /// allow exporting a lane forked from another scope's lane into its own scope
        #[arg(long)]
        fork_lane_new_scope: bool,
        /// create a missing bit.cloud scope when you're an admin of its owner, without asking (for CI and scripts;
        /// a terminal asks)
        #[arg(long)]
        create_scopes: bool,
        /// only validate the versions the export would send, as bit.cloud validates a version it stores: no remote is
        /// contacted and nothing is written (`RESULT: ok, N versions checked`, else each failure and a non-zero exit)
        #[arg(long, hide = true)]
        check: bool,
    },
    /// Show a component's version history
    Log {
        id: String,
        /// max entries
        #[arg(short = 'n', long)]
        limit: Option<usize>,
        /// the entries as JSON (legacy's log --json)
        #[arg(short, long)]
        json: bool,
        /// one line per version with its parents
        #[arg(long)]
        parents: bool,
        /// one line per version: hash, tag, author, date, message
        #[arg(short = 'o', long)]
        one_line: bool,
        /// with --one-line / --parents: the full hash (default: its first 9 characters)
        #[arg(short = 'f', long)]
        full_hash: bool,
        /// with --one-line / --parents: the full message (default: its first line)
        #[arg(short = 'm', long)]
        full_message: bool,
        /// (legacy's: bitx's log lists hidden snaps too)
        #[arg(long, hide = true)]
        show_hidden: bool,
        /// the log as the component's remote scope has it
        #[arg(short = 'r', long)]
        remote: bool,
    },
    /// Show which version last changed each line of a component file
    ///
    /// git's blame: bitx git blame
    Blame {
        /// the file, relative to the current directory
        filepath: String,
        /// show the first line of the version's message
        #[arg(short = 'm', long)]
        include_message: bool,
    },
    /// Compare detected imports with each component's stored auto-detected dependencies (debug)
    DebugDeps {
        /// show per-component differences
        #[arg(short, long)]
        verbose: bool,
    },
    /// How status sees one component: stored vs filesystem fields, import classes (debug)
    DebugComponent { id: String },
    /// (internal) complete a lean import in the background
    #[command(hide = true, name = "__complete-fetch")]
    InternalCompleteFetch { list: PathBuf },
    /// (internal) judge and cache the API verdicts `status` showed syntax's for, in the background
    #[command(hide = true, name = "__api-types-refresh")]
    InternalApiTypesRefresh,
    /// (internal) ask the workspace's envs what they record on a snap and cache it, in the background after an install
    #[command(hide = true, name = "__warm-env-data")]
    InternalWarmEnvData,
    /// An IDE's request (the VS Code extension's): one call of legacy's bit-server API, without a server. Prints the
    /// JSON the server responds with; what the call prints along the way goes to stderr
    #[command(hide = true)]
    Ide {
        /// `ide/<method>` (legacy APIForIDE) or `cli/<command>`
        endpoint: String,
        /// the request body, `{"args": [...], "options": {...}}` (default: read from stdin)
        #[arg(long)]
        body: Option<String>,
    },
    /// (preview) Harmony 2 capabilities: list their methods, or call one with JSON input (docs/harmony-2.md)
    #[command(hide = true)]
    Cap {
        /// a method (`lanes.list`); absent: list every method
        method: Option<String>,
        /// the input, as JSON (default: `{}`)
        input: Option<String>,
    },
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(Subcommand)]
enum McpServerCmd {
    /// Connect an AI agent to Bit Cloud MCP: the bit-cloud server in its config (merged, other servers kept) and
    /// the agent instructions it loads
    Setup {
        /// claude-code (.mcp.json), codex (~/.codex/config.toml), cursor (.cursor/mcp.json), windsurf
        /// (.windsurf/mcp.json), copilot or vscode (.vscode/mcp.json)
        #[arg(default_value = "vscode")]
        editor: String,
    },
    /// Write the agent instructions an editor connected to Bit Cloud MCP loads (claude-code: .claude/rules/bit.md,
    /// cursor: .cursor/rules/bit.rules.mdc, copilot/vscode: .github/instructions/bit.instructions.md, codex and
    /// windsurf: AGENTS.md)
    Rules {
        #[arg(default_value = "vscode")]
        editor: String,
        /// print the instructions instead of writing them
        #[arg(short, long)]
        print: bool,
    },
    /// legacy's local stdio MCP server: bitx doesn't run one (use setup)
    Start {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        args: Vec<String>,
    },
}

#[derive(Subcommand)]
enum StoreCmd {
    /// reclaim space in ~/.bitx: store packages no install used for 30 days (unless a current runtime needs them),
    /// earlier runtime generations, and what interrupted downloads and installs left behind
    Prune {
        /// remove store packages unused for this many days (default 30, or BITX_STORE_MAX_AGE_DAYS)
        #[arg(long)]
        max_age_days: Option<u64>,
        /// report what would be removed, remove nothing
        #[arg(long)]
        dry_run: bool,
        #[arg(short, long)]
        json: bool,
        /// the daily background pruning: earlier runtimes only once unused for a week, nothing printed
        #[arg(long, hide = true)]
        auto: bool,
    },
    /// download Bit's runtime ahead of time, outside any workspace (Docker images, CI cache warm-up, machines going
    /// offline): Bit's runtime, the default preview, the core templates and the prebuilt UI - what commands otherwise
    /// install on first use. Nothing to do when it's current; an outdated one is updated in place
    #[command(name = "install-runtime")]
    InstallRuntime {
        /// the Bit version to install the runtime of: only the one this bitx runs on is accepted
        #[arg(long, value_name = "BIT_VERSION")]
        version: Option<String>,
        #[arg(short, long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ScopeCmd {
    /// set the workspace's default scope, or with a pattern the default scope of those new components
    Set { scope_name: String, pattern: Option<String> },
    /// rename the scope of every component on <current-scope-name> (and the workspace's default scope when it is
    /// it); exported ones become new components and the originals are deleted (or deprecated)
    Rename {
        current_scope_name: String,
        new_scope_name: String,
        /// keep file names and variables/classes as they are
        #[arg(long)]
        preserve: bool,
        /// update the import statements in all dependent components to the new package names
        #[arg(short, long)]
        refactor: bool,
        /// for exported components, deprecate the originals instead of deleting them
        #[arg(long)]
        deprecate: bool,
        /// do not install dependencies after the rename
        #[arg(short = 'x', long)]
        skip_dependency_installation: bool,
    },
    /// rename the owner part of the scope name of every component (and the workspace's default scope) on
    /// <current-owner-name>
    RenameOwner {
        current_owner_name: String,
        new_owner_name: String,
        /// update the import statements in all dependent components to the new package names
        #[arg(short, long)]
        refactor: bool,
        /// use ast to transform files instead of regex (accepted; bitx transforms by package-name boundaries)
        #[arg(long)]
        ast: bool,
    },
    /// create a scope on bit.cloud (<owner>.<name>), when you're an admin of the owner; a scope that exists already
    /// is fine (exit 0), so CI can make sure of it on every run
    Create {
        /// the scope: <owner>.<name>
        scope: String,
        /// the scope's description on bit.cloud
        #[arg(long)]
        description: Option<String>,
        /// the scope's display name on bit.cloud (default: generated from its components, else its name)
        #[arg(long)]
        display_name: Option<String>,
        /// visible to everyone (default: private)
        #[arg(long, conflicts_with = "private")]
        public: bool,
        /// visible to the owner's members only (the default)
        #[arg(long)]
        private: bool,
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// change a bit.cloud scope's settings (<owner>.<name>): its display name, description and visibility, as its
    /// settings page on bit.cloud does; scope admins only. Settings it already has change nothing (exit 0)
    Update {
        /// the scope: <owner>.<name>
        scope: String,
        /// the scope's display name on bit.cloud
        #[arg(long)]
        display_name: Option<String>,
        /// the scope's description on bit.cloud ("" clears it)
        #[arg(long)]
        description: Option<String>,
        /// who sees the scope: public (everyone) or private (the owner's members)
        #[arg(long, value_name = "VISIBILITY", value_parser = ["public", "private"])]
        visibility: Option<String>,
        #[arg(short = 'j', long)]
        json: bool,
    },
    /// fork every component of <original-scope> (or those [pattern] names) into [new-scope] (default: the
    /// workspace's default scope), the forks' code pointed at each other's new packages
    Fork {
        original_scope: String,
        new_scope: Option<String>,
        pattern: Option<String>,
        /// use ast to transform files instead of regex (accepted; bitx transforms by package-name boundaries)
        #[arg(long)]
        ast: bool,
        /// do not install packages of the imported components
        #[arg(short = 'x', long)]
        skip_dependency_installation: bool,
    },
    /// serve a bare scope over HTTP: Bit's scope protocol (export to it, import from it: `bitx remote add <url>`)
    /// and an npm registry of its components at <url>/npm. No authentication: for a local machine, CI or a
    /// trusted network
    Serve {
        /// the bare scope directory (default: the current directory)
        dir: Option<PathBuf>,
        /// the port (0: any free one)
        #[arg(short, long, default_value_t = 3000)]
        port: u16,
        /// the address to listen on; anything but a loopback address exposes the scope to the network
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// let the npm registry accept `npm publish` (stored in the scope directory, under npm-packages/)
        #[arg(long)]
        allow_publish: bool,
        /// a registry the npm API redirects the packages it doesn't hold to (e.g. https://registry.npmjs.org)
        #[arg(long)]
        uplink: Option<String>,
        /// answer only requests with `Authorization: Bearer <token>` (401 otherwise), as a private registry does
        #[arg(long, value_name = "TOKEN")]
        require_token: Option<String>,
    },
}

#[derive(Subcommand)]
enum RefactorCmd {
    /// replace a dependency's package name with a new one in the workspace components' code (each a component id
    /// or a package name)
    DependencyName { old_id: String, new_id: String },
}

#[derive(Subcommand)]
enum AppCmd {
    /// List the workspace's apps
    #[command(alias = "ls")]
    List {
        #[arg(short, long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum StashCmd {
    /// stash the modified components, then reset them to their versions
    #[command(alias = "s")]
    Save {
        /// only the components matching this pattern
        #[arg(short, long)]
        pattern: Option<String>,
        /// a message for the stash
        #[arg(short, long)]
        message: Option<String>,
        /// stash the new components too (they leave the workspace until the stash is loaded)
        #[arg(long)]
        include_new: bool,
    },
    /// bring a stash back (the latest when none is named) and drop it
    #[command(alias = "pop")]
    Load {
        stash_id: Option<String>,
        /// conflicts with changes made since: manual (markers), ours or theirs
        #[arg(short = 'r', long, value_name = "STRATEGY")]
        auto_merge_resolve: Option<String>,
        /// same as --auto-merge-resolve manual
        #[arg(long)]
        manual: bool,
        /// don't merge: keep the workspace files as they are
        #[arg(long, conflicts_with = "force_theirs")]
        force_ours: bool,
        /// don't merge: overwrite them with the stashed files
        #[arg(long)]
        force_theirs: bool,
    },
    /// list the stashes
    List,
}

#[derive(Subcommand)]
enum WsConfigCmd {
    /// Write the config files (also after every install when enableWorkspaceConfigWrite is on)
    Write {
        /// afterwards, delete bit-generated config files this write didn't produce
        #[arg(short, long)]
        clean: bool,
        /// only these writers, comma separated (bitx ws-config list)
        #[arg(short, long, value_name = "WRITERS")]
        writers: Option<String>,
        /// override config files you wrote yourself
        #[arg(short, long)]
        force: bool,
        /// a file in each component's dir instead of the fewest shared dirs
        #[arg(long)]
        no_dedupe: bool,
        /// show what would change, write nothing
        #[arg(long)]
        dry_run: bool,
        /// list the files written
        #[arg(short, long)]
        verbose: bool,
        #[arg(short, long)]
        json: bool,
        /// accepted for compatibility (bitx doesn't prompt when writing)
        #[arg(short, long, hide = true)]
        silent: bool,
    },
    /// Delete the bit-generated config files (never ones you wrote)
    Clean {
        /// only these writers, comma separated
        #[arg(short, long, value_name = "WRITERS")]
        writers: Option<String>,
        /// show what would be deleted
        #[arg(long)]
        dry_run: bool,
        /// don't ask before deleting
        #[arg(short, long)]
        silent: bool,
        #[arg(short, long)]
        json: bool,
    },
    /// The config writers of each env
    List {
        #[arg(short, long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum EnvCmd {
    /// Set the env of components
    Set { pattern: String, env: String },
    /// Unset the env set in components' config (variants decide it again)
    Unset { pattern: String },
    /// Move every component from one env to another
    Replace { current: String, new: String },
    /// The envs workspace components use
    List {
        #[arg(short, long)]
        json: bool,
    },
    /// Show config information from a component's env (each env service's section)
    Get {
        /// the 'component name' or 'component id' of the component whose env you'd like to inspect
        component_name: String,
        /// show information about the specific services only (comma-separated)
        #[arg(long)]
        services: Option<String>,
    },
    /// Move the components using an env to a newer version of it (env@version; default: its latest on the remote)
    #[command(after_help = "Examples:\n  bit env update                            every env the components use, to its latest version\n  bit env update scope.org/env '**/ui/**'   the \"ui\" namespace's components on scope.org/env, to its latest\n  bit env update scope.org/env@2.0.0        every component on scope.org/env, to 2.0.0")]
    Update {
        /// the env (default: every env the components use); add @version for a specific one
        env_id: Option<String>,
        /// the components to update (default: all)
        pattern: Option<String>,
    },
    /// Any other env command: not in bitx yet
    #[command(external_subcommand)]
    Other(Vec<OsString>),
}

#[derive(Subcommand)]
enum AspectCmd {
    /// Set an aspect on components, with its config (a JSON object; default {})
    Set {
        pattern: String,
        aspect_id: String,
        config: Option<String>,
        /// merge with an existing config instead of replacing it
        #[arg(short, long)]
        merge: bool,
    },
    /// Unset an aspect from components
    Unset { pattern: String, aspect_id: String },
    /// Move the components using an aspect to a version of it (id@version; default: its latest on the remote)
    Update { aspect_id: String, pattern: Option<String> },
    /// Any other aspect command (list, get, list-core): not in bitx yet
    #[command(external_subcommand)]
    Other(Vec<OsString>),
}

#[derive(Subcommand)]
enum DepsCmd {
    /// A component's component dependencies, direct and indirect, with depth and through which dependent
    Get {
        component: String,
        /// as a tree
        #[arg(short, long)]
        tree: bool,
        /// from the component's last snap instead of the workspace
        #[arg(long)]
        scope: bool,
    },
    /// The snaps/tags where a dependency's version changed
    Blame {
        component: String,
        /// a package name, or a component's id or package name
        dependency: String,
    },
    /// Set dependencies of components (version: as given, else the registry's latest)
    Set {
        pattern: String,
        #[arg(required = true)]
        packages: Vec<String>,
        /// as dev dependencies
        #[arg(short, long)]
        dev: bool,
        /// as peer dependencies
        #[arg(short, long)]
        peer: bool,
        /// as optional dependencies
        #[arg(short, long)]
        optional: bool,
    },
    /// Remove dependencies from components (even ones their code imports)
    Remove {
        pattern: String,
        #[arg(required = true)]
        packages: Vec<String>,
        #[arg(short, long)]
        dev: bool,
        #[arg(short, long)]
        peer: bool,
    },
    /// Unset dependencies that were set in the components' config (deps set, variants)
    Unset {
        pattern: String,
        #[arg(required = true)]
        packages: Vec<String>,
        #[arg(short, long)]
        dev: bool,
        #[arg(short, long)]
        peer: bool,
    },
    /// Manifest mode: bring components' package.json dependencies to what their imports and envs say - missing ones
    /// added, misplaced ones moved (the env's peers, test-only imports as dev), versions aligned; unused runtime
    /// dependencies listed (removed with --prune)
    Fix {
        /// components to fix (ids, names or patterns); all when omitted
        pattern: Option<String>,
        /// show the changes without writing them
        #[arg(long)]
        dry_run: bool,
        /// also remove the runtime dependencies nothing imports (devDependencies are never removed: scripts and config
        /// files use tooling the code doesn't import)
        #[arg(long)]
        prune: bool,
    },
    /// Reset components' dependency policy to the defaults
    Reset { pattern: String },
    /// Write the dependency policy set elsewhere (variants, earlier versions) into .bitmap
    Eject { pattern: String },
    /// Make a component always installed as a peer by its dependents
    SetPeer {
        id: String,
        /// its default peer range
        range: Option<String>,
    },
    /// Undo set-peer
    UnsetPeer { id: String },
    /// The components that use a dependency (name or glob), and the versions
    Usage {
        dependency: String,
        #[arg(short, long)]
        json: bool,
    },
    /// Write every workspace component's dependencies into workspace.jsonc's policy (or the root package.json)
    Write {
        /// where to write them: workspace.jsonc (default) or package.json
        #[arg(long, value_name = "workspace.jsonc|package.json")]
        target: Option<String>,
    },
    /// Find circular dependencies in the component graph
    Circular {
        /// return the output in JSON format
        #[arg(short, long)]
        json: bool,
        /// include component dependencies that are not in this workspace
        #[arg(long)]
        include_deps: bool,
    },
    /// Any other deps command (debug, diagnose, …): an error, bitx doesn't have it yet
    #[command(external_subcommand)]
    Other(Vec<OsString>),
}

#[derive(Subcommand)]
enum LaneCmd {
    /// Create a new lane (forked from the current one) and switch to it
    Create {
        name: String,
        /// scope the lane will be exported to (default: the workspace defaultScope)
        #[arg(short, long, visible_alias = "remote-scope")]
        scope: Option<String>,
        /// forking from a lane, put the new lane in another scope than that lane's (bitx allows it either way; the
        /// export of such a lane asks for --fork-lane-new-scope)
        #[arg(long)]
        fork_lane_new_scope: bool,
        /// a local name for the lane (when the workspace already tracks a lane of this name from another scope)
        #[arg(long)]
        alias: Option<String>,
    },
    /// Import a remote lane into the workspace and switch to it
    Import {
        lane: String,
        /// fetch every object before returning (default: workspace first, the rest in the background)
        #[arg(long)]
        full: bool,
        /// don't install the lane components' dependencies
        #[arg(short = 'x', long)]
        skip_dependency_installation: bool,
        /// only the lane's components matching this pattern (comma separated, `!` excludes)
        #[arg(short, long)]
        pattern: Option<String>,
        /// create and check out a git branch named after the lane
        #[arg(long)]
        branch: bool,
    },
    /// The local lanes (or a remote scope's), the current one marked
    #[command(alias = "ls")]
    List {
        /// each lane's components
        #[arg(short, long)]
        details: bool,
        /// legacy's JSON
        #[arg(short, long)]
        json: bool,
        /// a remote scope's lanes
        #[arg(short, long, value_name = "SCOPE")]
        remote: Option<String>,
        /// only lanes fully merged into main
        #[arg(long)]
        merged: bool,
        /// only lanes not merged into main
        #[arg(long)]
        not_merged: bool,
    },
    /// A lane's details (default: the current lane)
    Show {
        lane: Option<String>,
        /// legacy's JSON
        #[arg(short, long)]
        json: bool,
        /// the lane on its remote scope
        #[arg(short, long)]
        remote: bool,
    },
    /// The current lane's name
    Current {
        #[arg(short, long)]
        json: bool,
    },
    /// Remove local lanes (the remote lanes stay), or with --remote delete (archive) lanes on their remote
    Remove {
        #[arg(required = true)]
        lanes: Vec<String>,
        /// remove even if main doesn't have the lane's changes
        #[arg(short, long)]
        force: bool,
        /// don't ask for confirmation
        #[arg(short, long)]
        silent: bool,
        /// delete the lanes on their remote (`scope/name`), not the local ones
        #[arg(short, long)]
        remote: bool,
    },
    /// Merge another lane (or main) into the current lane (or main)
    Merge {
        /// the lane to merge: `main`, `scope/name` or a local lane's name
        lane: String,
        /// only these components (a pattern)
        pattern: Option<String>,
        /// how conflicts resolve: ours, theirs or manual (conflict markers)
        #[arg(short = 'r', long, value_name = "STRATEGY")]
        auto_merge_resolve: Option<String>,
        /// leave conflict markers
        #[arg(long)]
        manual: bool,
        /// only components already in the workspace
        #[arg(long)]
        workspace: bool,
        /// deprecated (legacy accepts it and ignores it: components that aren't on the lane are always included)
        #[arg(long, hide = true)]
        include_non_lane_comps: bool,
        /// don't snap the merges
        #[arg(long)]
        no_snap: bool,
        /// snap only the components that had conflicts; the rest stay merged unsnapped (legacy --no-auto-snap)
        #[arg(long)]
        no_auto_snap: bool,
        /// the merge snaps' message
        #[arg(short, long)]
        message: Option<String>,
        /// use the local copy of the lane, don't fetch it
        #[arg(long)]
        skip_fetch: bool,
        /// merge components whose config changed since their last snap
        #[arg(long)]
        ignore_config_changes: bool,
        /// squash the other lane's snaps (default: only into main)
        #[arg(long, conflicts_with = "no_squash")]
        squash: bool,
        /// keep the other lane's snaps history when merging into main
        #[arg(long)]
        no_squash: bool,
        #[arg(short = 'x', long, hide = true)]
        skip_dependency_installation: bool,
        #[arg(long, hide = true)]
        verbose: bool,
        /// on main: the merge versions are tags (patch), not snaps
        #[arg(long)]
        tag: bool,
        /// run the build pipeline on the merge snaps, as `snap --build` (a failed build resets them)
        #[arg(long)]
        build: bool,
        /// a partial merge (with a pattern) brings the picked components' dependencies the lane changed too
        #[arg(long)]
        include_deps: bool,
        /// merge components whose histories share no snap: keep "ours" (default) or "theirs" files; the snap records
        /// the other history as unrelated
        #[arg(long, value_name = "ours|theirs", num_args = 0..=1, default_missing_value = "ours")]
        resolve_unrelated: Option<String>,
        /// merging main into a lane: only the lane's components, not the workspace's main ones
        #[arg(long)]
        exclude_non_lane_comps: bool,
        #[arg(long, hide = true)]
        detach_head: bool,
        #[arg(long, hide = true)]
        keep_readme: bool,
        #[arg(long, hide = true)]
        fetch_current: bool,
        /// deprecated in legacy, which refuses them: use --auto-merge-resolve
        #[arg(long, hide = true)]
        ours: bool,
        #[arg(long, hide = true)]
        theirs: bool,
        /// with --build (not in bitx yet): a build whose tests or lint fail still succeeds
        #[arg(long, hide = true)]
        loose: bool,
    },
    /// Each component's changes between two lanes (default: main → the current lane, from the fork point)
    Diff {
        /// [from] [to]: one lane compares it to the current lane; none compares main to the current lane
        values: Vec<String>,
        /// only components matching this pattern
        #[arg(long)]
        pattern: Option<String>,
        /// files changed and +/- counts only
        #[arg(long)]
        stat: bool,
        /// print without a pager
        #[arg(long)]
        no_pager: bool,
    },
    /// A local alias for a lane (never exported), e.g. for two lanes with the same name in different scopes
    Alias {
        lane: String,
        alias: String,
    },
    /// The lane's history (default: the current lane), oldest first
    History {
        lane: Option<String>,
        /// one history entry, with its components
        #[arg(long)]
        id: Option<String>,
        /// legacy's JSON
        #[arg(short, long)]
        json: bool,
    },
    /// Check out the current lane's components at a history entry (versions move; see lane history)
    Checkout {
        history_id: String,
        /// how local changes merge: ours, theirs or manual
        #[arg(short = 'r', long, value_name = "STRATEGY")]
        auto_merge_resolve: Option<String>,
        #[arg(short = 'x', long)]
        skip_dependency_installation: bool,
    },
    /// Revert the current lane's code to a history entry (versions stay; the components show as modified)
    Revert {
        history_id: String,
        /// bring back components removed since
        #[arg(long)]
        restore_deleted_components: bool,
        /// how local changes merge: ours, theirs or manual
        #[arg(short = 'r', long, value_name = "STRATEGY")]
        auto_merge_resolve: Option<String>,
        #[arg(short = 'x', long)]
        skip_dependency_installation: bool,
    },
    /// The scope a new (not yet exported) lane will be exported to
    ChangeScope {
        scope: String,
        /// the lane to change (default: the current lane)
        #[arg(short, long, value_name = "LANE")]
        lane_name: Option<String>,
    },
    /// Changes between two history entries of a lane (default: the latest against the one before it)
    HistoryDiff {
        /// [history-id] [to-history-id]
        ids: Vec<String>,
        /// the lane (default: the current lane)
        #[arg(short, long)]
        lane: Option<String>,
        #[arg(long)]
        pattern: Option<String>,
        #[arg(long)]
        stat: bool,
        #[arg(long)]
        no_pager: bool,
    },
    /// Fetch a lane's component objects and remote heads (default: the current lane); the local lane stays
    Fetch {
        lane: Option<String>,
        /// every exported lane
        #[arg(short, long)]
        all: bool,
    },
    /// The dependents Ripple CI cascaded onto a lane (default: the current lane)
    Updates {
        lane: Option<String>,
        /// remove them from the lane, on the remote and locally
        #[arg(long)]
        undo: bool,
        #[arg(short, long)]
        json: bool,
    },
    /// Rename a local lane (the remote lane is renamed by the next export)
    Rename {
        new_name: String,
        /// the lane to rename (default: the current lane)
        #[arg(short, long, value_name = "LANE")]
        lane_name: Option<String>,
    },
    /// Undo the last lane merge: the workspace, .bitmap and lane back to before it
    MergeAbort {
        #[arg(short, long, hide = true)]
        silent: bool,
        /// (legacy's: bitx's merge-abort doesn't install packages)
        #[arg(short = 'x', long, hide = true)]
        skip_dependency_installation: bool,
    },
    /// Move the current merge state into a new lane (forked from this one); the current lane goes back to what it
    /// was before the last lane merge (experimental, as in legacy)
    MergeMove {
        new_lane_name: String,
        /// scope of the new lane (default: the current lane's)
        #[arg(short, long)]
        scope: Option<String>,
    },
    /// Any other lane command: `lane switch` is `switch`; anything else is an error, bitx doesn't have it yet
    #[command(external_subcommand)]
    Other(Vec<OsString>),
}

impl Cli {
    pub fn run(self) -> Result<()> {
        bit_core::global_config::init_token_env(self.token.as_deref());
        // --log: the command's log lines on the console too, starting with legacy's first line
        if self.log.is_some() {
            bit_core::progress::log_to_console();
            let name = std::env::args().skip(1).find(|a| !a.starts_with('-')).unwrap_or_default();
            bit_core::progress::log(&format!("[*] started a new command: \"{name}\""));
        }
        // background work (a refresh after a switch, the rest of a lean import) writes the local scope: the next
        // command waits for it to finish (the background work itself already holds the lock)
        if !matches!(self.command, Cmd::RefreshHeads | Cmd::InternalCompleteFetch { .. }) {
            crate::remote_cmds::wait_for_background_refresh();
        }
        // the soft tags a merged release pull request released are settled in memory: never a reason to rewrite
        // bit.lock (a fresh clone's first status would otherwise modify it) - a command that writes it for its own
        // reasons writes them settled
        if self.command.settles_lock_in_memory() {
            bit_core::read_only::settle_in_memory();
        }
        // (`export --check` never contacts a remote nor writes: no lane import, no .bitmap sync)
        if self.command.loads_workspace() && !matches!(self.command, Cmd::Export { check: true, .. }) {
            if !matches!(self.command, Cmd::MiniStatus { .. } | Cmd::Doctor { .. }) {
                import_current_lane_if_missing()?;
            }
            bitmap_auto_sync();
        }
        // --json: the import itself, its output on stderr, then legacy's JSON of what it did
        let mut this = self;
        if let Cmd::Import { json: json @ true, ids, objects, .. } = &mut this.command {
            *json = false;
            let (ids, objects) = (ids.clone(), *objects);
            return crate::cloud_cmds::import_json(&ids, objects, move || this.run());
        }
        match this.command {
            Cmd::MiniStatus { pattern, show_issues, json, .. } => crate::cloud_cmds::mini_status(pattern.as_deref(), show_issues, json),
            Cmd::GetDeps { pattern, json, flat, components_only } => crate::cloud_cmds::get_deps(&pattern, json, flat, components_only),
            Cmd::LogFile { filepath, one_line, json } => crate::cloud_cmds::log_file(&filepath, one_line, json),
            Cmd::Insights { names, list, json, include_deps } => crate::cloud_cmds::insights(&names, list, json, include_deps),
            Cmd::Validate { pattern, all, unmodified, fail_fast, continue_on_error, skip_tasks } => crate::validate_view::validate(crate::validate_view::Options {
                pattern: pattern.as_deref(),
                all,
                unmodified,
                fail_fast,
                continue_on_error,
                skip_tasks: skip_tasks.as_deref(),
            }),
            Cmd::Pack { component_id, out_dir, override_existing, json, .. } => {
                let ws = bit_core::workspace::Workspace::find(&std::env::current_dir()?)?;
                let p = bit_core::pack::pack(&ws, &component_id, out_dir.as_deref(), override_existing)?;
                if json {
                    let tar_name = p.tar_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let out = serde_json::json!({ "id": p.id, "metadata": { "pkgJson": p.package_json, "tarPath": p.tar_path, "tarName": tar_name }, "errors": [], "warnings": [] });
                    println!("{}", serde_json::to_string_pretty(&out)?);
                } else {
                    println!("tar path for component {}: {}", p.id, p.tar_path.display());
                }
                Ok(())
            }
            Cmd::Scope(ScopeCmd::Serve { dir, port, host, allow_publish, uplink, require_token }) => {
                let dir = bit_core::scope_server::scope_dir(dir.as_deref())?;
                let opts = bit_core::scope_server::ServeOptions { dir, host, port, allow_publish, uplink, require_token };
                bit_core::scope_server::serve(&opts, |s| {
                    use std::io::Write;
                    let st = crate::pretty::Style::detect();
                    // (the first line is the URL: scripts and test harnesses read it). Written without println!: a
                    // reader that closed the pipe after the URL mustn't take the server down
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "serving scope {} at {}", s.name, s.url);
                    let _ = out.flush();
                    let _ = writeln!(out, "   {} {}/npm{}", st.dim("npm registry"), s.url, if opts.allow_publish { " (accepts npm publish)" } else { " (read-only)" });
                    let _ = writeln!(out, "   {} {BIT} remote add {}", st.dim("connect a workspace:"), s.url);
                    if !is_loopback_host(&opts.host) && opts.require_token.is_none() {
                        let _ = writeln!(out, " {} no authentication: anyone who reaches {} can read and export to this scope", st.yellow("⚠"), opts.host);
                    }
                    let _ = out.flush();
                })
            }
            Cmd::Scope(ScopeCmd::Set { scope_name, pattern }) => {
                // through the remote-scopes capability (docs/harmony-2.md), under the workspace's write lock
                let app = crate::cap_cmd::app()?;
                let progress = harmony::Progress::silent();
                let _lock = app.lock_writes("scope.set", &progress)?;
                let st = crate::pretty::Style::detect();
                let input = bitx_capabilities::cloud::ScopeSetInput { scope: scope_name.clone(), pattern };
                let set = app.get::<bitx_capabilities::cloud::RemoteScopes>()?.set(input, &progress)?;
                match (set.components, set.previous_default_scope) {
                    (Some(ids), _) => {
                        println!(" {} set {} as the default-scope for the following component(s)", st.green("✓"), st.bold(&scope_name));
                        for id in &ids {
                            println!("   {id}");
                        }
                    }
                    (None, old) => {
                        let old = old.unwrap_or_default();
                        println!(" {} set the workspace's default-scope to {}. (previous scope was \"{old}\")", st.green("✓"), st.bold(&scope_name));
                    }
                }
                Ok(())
            }
            Cmd::Scope(ScopeCmd::Rename { current_scope_name, new_scope_name, preserve, refactor, deprecate, skip_dependency_installation }) => {
                let opts = bit_core::rename::RenameOptions { scope: None, refactor, preserve, deprecate, path: None, dry_run: false };
                crate::component_cmds::scope_rename(&current_scope_name, &new_scope_name, &opts, skip_dependency_installation)
            }
            Cmd::Scope(ScopeCmd::RenameOwner { current_owner_name, new_owner_name, refactor, ast: _ }) => crate::component_cmds::scope_rename_owner(&current_owner_name, &new_owner_name, refactor),
            Cmd::Scope(ScopeCmd::Create { scope, description, display_name, public, private: _, json }) => scope_create(&scope, description, display_name, public, json),
            Cmd::Scope(ScopeCmd::Update { scope, display_name, description, visibility, json }) => scope_update(&scope, display_name, description, visibility.map(|v| v == "public"), json),
            Cmd::Scope(ScopeCmd::Fork { original_scope, new_scope, pattern, ast: _, skip_dependency_installation }) => {
                crate::component_cmds::scope_fork(&original_scope, new_scope.as_deref(), pattern.as_deref(), skip_dependency_installation)
            }
            Cmd::Refactor(RefactorCmd::DependencyName { old_id, new_id }) => {
                let ws = bit_core::workspace::Workspace::find(&std::env::current_dir()?)?;
                let (old_pkg, new_pkg, changed) = bit_core::rename::refactor_dependency_name(&ws, &old_id, &new_id)?;
                println!("the following components have been changed ({old_pkg} => {new_pkg}):");
                for id in &changed {
                    println!("{id}");
                }
                Ok(())
            }
            Cmd::Cat { id, file, config, all, json } => crate::info_view::cat(&id, file.as_deref(), config, all, json),
            Cmd::Search { queries, local_only, remote_only, owners, skip_auto_owner, json } => crate::info_view::search(&queries, local_only, remote_only, owners.as_deref(), skip_auto_owner, json),
            Cmd::CatObject { hash, raw, scope } => cat_object(&open_scope(scope)?, &hash, raw),
            Cmd::Pattern { pattern, remote, json } => {
                let ids = if remote {
                    bit_core::deprecation::remote_pattern_ids(&bit_core::remote::Remote::new(), &pattern)?
                } else {
                    bit_core::deprecation::pattern_ids(&bit_core::workspace::Workspace::find(&std::env::current_dir()?)?, &pattern)?
                };
                if json {
                    println!("{}", serde_json::to_string_pretty(&ids)?);
                } else {
                    println!(" ✓ found {} components matching the pattern", ids.len());
                    for id in &ids {
                        println!("   {id}");
                    }
                }
                Ok(())
            }
            Cmd::CatLane { lane, scope, .. } => crate::clone_cmds::cat_lane(&open_scope(scope)?, &lane),
            Cmd::CatComponent { id, scope, .. } => cat_component(&open_scope(scope)?, &id),
            Cmd::CatVersionHistory { id, scope, .. } => cat_version_history(&open_scope(scope)?, &id),
            Cmd::VerifyScope { path } => verify_scope(path),
            Cmd::Diff { pattern, version, to_version, parent, file, files_only, configs_only, name_only, stat, json, no_pager, .. } => {
                let opts = bit_core::diff::DiffOptions { patterns: pattern.into_iter().collect(), version, to_version, parent, files: file.clone() };
                crate::diff_view::diff(opts, crate::diff_view::Flags { name_only, stat, files_only: files_only || !file.is_empty(), configs_only, json, no_pager })
            }
            Cmd::Delete { patterns, update_main, range, snaps, silent, hard, force, lane } => {
                if hard {
                    if range.is_some() {
                        bail!("--range is not supported with --hard flag");
                    }
                    return crate::remote_cmds::delete_hard(&patterns, force, silent);
                }
                crate::component_cmds::delete(&patterns, update_main, lane, range, snaps, silent)
            }
            Cmd::Rename { current, new_name, scope, refactor, preserve, deprecate, path, dry_run, .. } => crate::component_cmds::rename(&current, &new_name, bit_core::rename::RenameOptions { scope, refactor, preserve, deprecate, path, dry_run }),
            #[cfg(feature = "dev-tools")]
            Cmd::DebugRebuild { pattern, details, json } => crate::component_cmds::debug_rebuild(pattern.as_deref(), details, json),
            Cmd::New { template, name, aspect, default_scope, skip_git, empty, current_dir, agent, load_from } => {
                crate::generator_cmds::new(&template, &name, bit_core::generator::NewOptions { aspect, default_scope, skip_git, empty, current_dir, agent: agent.filter(|a| !a.is_empty()), load_from })
            }
            #[cfg(feature = "dev-tools")]
            Cmd::ImporterCheck { ids, lanes, jobs } => crate::importer_cmds::importer_check(&ids, &lanes, jobs),
            Cmd::Templates { show_all, aspect, json } => crate::generator_cmds::templates(aspect.as_deref(), show_all, json),
            Cmd::Create { template, names, namespace, scope, aspect, path, env, force } => {
                crate::generator_cmds::create(&template, &names, bit_core::generator::CreateOptions { namespace, scope, aspect, path, env, force })
            }
            Cmd::Fork { source, target_name, scope, path, refactor, skip_dependency_installation, env, preserve, no_link, skip_config, .. } => crate::component_cmds::fork(&source, target_name.as_deref(), bit_core::fork::ForkOptions { scope, path, refactor, preserve, no_link, env, skip_config }, skip_dependency_installation),
            Cmd::Merge { pattern, auto_merge_resolve, manual, abort, resolve, no_snap, message, ours, theirs, build, .. } => {
                if ours || theirs {
                    bail!("the \"--ours\" and \"--theirs\" flags are deprecated. use \"--auto-merge-resolve\" instead");
                }
                if build {
                    bail!("{BIT} merge --build isn't in bitx yet: merge, then {BIT} build");
                }
                crate::component_cmds::merge(pattern.as_deref(), auto_merge_resolve.as_deref(), manual, abort, resolve, no_snap, message.as_deref())
            }
            Cmd::Recover { pattern, skip_dependency_installation, path, .. } => crate::component_cmds::recover(&pattern, skip_dependency_installation, path),
            Cmd::Remove { patterns, force, track, keep_files, silent } => crate::component_cmds::remove(&patterns, force, track, keep_files, silent),
            Cmd::Deprecate { pattern, new_id, range } => crate::component_cmds::deprecate(&pattern, new_id.as_deref(), range.as_deref()),
            Cmd::EjectConf { pattern, propagate, override_ } => crate::component_cmds::eject_conf(&pattern, propagate, override_),
            Cmd::Internalize { pattern, revert, list, json } => crate::component_cmds::internalize(pattern.as_deref(), revert, list, json),
            Cmd::Undeprecate { pattern } => crate::component_cmds::undeprecate(&pattern),
            Cmd::Show { id, json, remote, classic, legacy, compare } => {
                if compare && legacy {
                    bail!("bitx show --legacy --compare isn't in bitx yet: bitx diff compares a component with its version");
                }
                crate::remote_cmds::fetch_pending_objects();
                crate::show_view::show(&id, json, remote, classic, legacy)
            }
            Cmd::Ripple { cmd } => match cmd {
                None => crate::ripple_view::no_subcommand(),
                Some(RippleCmd::List { all, owner, scope, lane, user, status, limit, json }) => crate::ripple_view::list(crate::ripple_view::ListFlags { all, owner, scope, lane, user, status, limit, json }),
                Some(RippleCmd::Log { job_id, lane, component, json }) => crate::ripple_view::log(job_id.as_deref(), lane.as_deref(), component.as_deref(), json),
                Some(RippleCmd::Errors { job_id, lane, full_log, json }) => crate::ripple_view::errors(job_id.as_deref(), lane.as_deref(), full_log, json),
                Some(RippleCmd::Retry { job_id, lane, json }) => crate::ripple_view::retry(job_id.as_deref(), lane.as_deref(), json),
                Some(RippleCmd::Stop { job_id, lane, json }) => crate::ripple_view::stop(job_id.as_deref(), lane.as_deref(), json),
                Some(RippleCmd::Simulate { lane, scopes, owners, exclude_scopes, json }) => crate::ripple_view::simulate(bitx_cap_ripple::ripple::SimulateFlags { lane, scopes, owners, exclude_scopes }, json),
            },
            Cmd::Ci(CiCmd::Verify { no_cache, reuse_capsules }) => {
                if no_cache {
                    bit_core::task_cache::disable();
                }
                if reuse_capsules {
                    bit_core::build_pipeline::reuse_capsules();
                }
                let _lock = ci_write_lock("ci.verify")?;
                crate::ci_cmds::verify()
            }
            Cmd::Ci(CiCmd::Pr { message, lane, build, skip_tests, loose, ignore_build_errors, reuse_capsules, strict, dry_run, keep_lane, skip_cleanup, skip_tasks, json, change_request, wait, wait_timeout, wait_interval, simulate, fail_on, impact_repo, create_scopes }) => {
                ci_create_scopes(create_scopes);
                if reuse_capsules {
                    bit_core::build_pipeline::reuse_capsules();
                }
                let build = crate::ci_cmds::CiBuild { build, skip_tests, loose, ignore_build_errors };
                let _lock = ci_write_lock("ci.pr")?;
                crate::ci_cmds::pr(crate::ci_cmds::PrOptions { message, lane, build, strict, dry_run, keep_lane, skip_cleanup, skip_tasks, json, change_request, wait, wait_timeout, wait_interval, simulate, fail_on, impact_repos: impact_repo, mirror: None, recreate_hash: None, release_mode: None, pull_title: None })
            }
            Cmd::Ci(CiCmd::Run { lane, dry_run, no_export, json, no_verify, skip_install, change_request, wait, wait_timeout, wait_interval, simulate, build, skip_tests, loose, ignore_build_errors, fail_on, impact_repo, create_scopes, release_mode }) => {
                ci_create_scopes(create_scopes);
                let build = crate::ci_cmds::CiBuild { build, skip_tests, loose, ignore_build_errors };
                let _lock = ci_write_lock("ci.run")?;
                crate::ci_cmds::run(crate::ci_cmds::RunOptions { lane, dry_run: dry_run || no_export, no_export, json, no_verify, skip_install, change_request, wait, wait_timeout, wait_interval, simulate, build, fail_on, impact_repos: impact_repo, release_mode })
            }
            Cmd::Ci(CiCmd::Init { github, gitlab, azure, bitbucket, force, dry_run, check, migrate, keep_existing, release_mode, ignore_existing_issues }) => {
                use crate::ci_cmds::CiProvider as P;
                let provider = [(github, P::GitHub), (gitlab, P::GitLab), (azure, P::Azure), (bitbucket, P::Bitbucket)].into_iter().find(|(on, _)| *on).map(|(_, p)| p);
                crate::ci_cmds::init(crate::ci_cmds::InitOptions { provider, force, dry_run, check, migrate, keep_existing, release_mode, ignore_existing_issues })
            }
            Cmd::Ci(CiCmd::Merge { message, build, skip_tests, loose, ignore_build_errors, no_cache, reuse_capsules, strict, increment, prerelease_id, patch, minor, major, pre_release, auto_tag_increment, increment_by, versions_file, verbose, auto_merge_resolve, force_theirs, lane_name, skip_push, no_bitmap_commit, json, create_scopes, wait, wait_timeout, wait_interval, .. }) => {
                ci_create_scopes(create_scopes);
                if no_cache {
                    bit_core::task_cache::disable();
                }
                if reuse_capsules {
                    bit_core::build_pipeline::reuse_capsules();
                }
                if [patch, minor, major, pre_release.is_some()].iter().filter(|x| **x).count() > 1 {
                    bail!("you can use only one of the following - patch, minor, major, pre-release");
                }
                let release = increment.or_else(|| {
                    if major {
                        Some("major".into())
                    } else if minor {
                        Some("minor".into())
                    } else if patch {
                        Some("patch".into())
                    } else if pre_release.is_some() {
                        Some("prerelease".into())
                    } else {
                        None
                    }
                });
                let pre_id = prerelease_id.or(pre_release.filter(|p| !p.is_empty()));
                let versions = match &versions_file {
                    Some(f) => {
                        let text = std::fs::read_to_string(f).with_context(|| format!("reading {f}"))?;
                        let mut m = std::collections::HashMap::new();
                        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
                            let (id, v) = line.split_once(':').ok_or_else(|| anyhow::anyhow!("{f}: \"{line}\" isn't `component-id: version`"))?;
                            m.insert(id.trim().to_string(), v.trim().to_string());
                        }
                        Some(m)
                    }
                    None => None,
                };
                let _lock = ci_write_lock("ci.merge")?;
                crate::ci_cmds::merge(crate::ci_cmds::MergeOptions {
                    message,
                    build: crate::ci_cmds::CiBuild { build, skip_tests, loose, ignore_build_errors },
                    strict,
                    release,
                    pre_id,
                    auto_release: auto_tag_increment,
                    increment_by,
                    versions,
                    verbose,
                    auto_merge_resolve,
                    force_theirs,
                    lane_name,
                    skip_push,
                    no_bitmap_commit,
                    json,
                    change_request: false,
                    wait,
                    wait_timeout,
                    wait_interval,
                })
            }
            Cmd::Ci(CiCmd::Sync { lane, branch, all, main, dry_run, init }) => {
                let summary = bit_core::ci_sync::sync(&std::env::current_dir()?, &bit_core::ci_sync::SyncOptions { lane, branch, all, main, dry_run, init })?;
                println!("{summary}");
                Ok(())
            }
            Cmd::Status { json, verbose, expand, warnings, classic, updates, strict, fail_on_error, quick, .. } => {
                // BITX_READ_ONLY=1 (an IDE's status): nothing written - bit.lock isn't settled, .bitmap isn't synced
                let _read_only = std::env::var("BITX_READ_ONLY").is_ok_and(|v| v == "1").then(bit_core::read_only::enable);
                crate::remote_cmds::fetch_pending_objects();
                crate::workspace_cmds::status(json, verbose, expand, warnings, classic, updates, strict, fail_on_error, quick)
            }
            Cmd::List { patterns, env, scope, changed, outdated, new, sort, json, local_scope, namespace, ids } => {
                crate::list_view::list(crate::list_view::ListOptions { patterns, env, scope, changed, outdated, new, sort, json, local_scope, namespace, ids })
            }
            Cmd::Compile { ids, force, verbose } => crate::remote_cmds::compile(&ids, force, verbose),
            Cmd::SchemaArtifacts { pattern, out_dir, versions_from, port } => crate::pkg_view::schema_artifacts(pattern.as_deref(), &out_dir, versions_from.as_deref(), port),
            Cmd::UpdateDependencies { data, tag, simulation, push, message, username, email, lane, skip_new_scope_validation, partial, save_exit_code_file } => {
                let opts = bit_core::from_scope::UpdateDepsOptions { tag, simulation, push, message, username, email, lane, skip_new_scope_validation, partial };
                crate::remote_cmds::update_dependencies(&data, &opts, save_exit_code_file.as_deref())
            }
            Cmd::MergeLaneFromScope { from_lane, to_lane, pattern, title, title_base64, push, build, keep_readme, no_squash, include_deps, re_merge: _, partial, json } => {
                crate::remote_cmds::merge_lane_from_scope(&from_lane, to_lane.as_deref(), pattern, title, title_base64, push, build, partial, keep_readme, no_squash, include_deps, json)
            }
            Cmd::TagFromScope { data, push, rebuild_artifacts, ignore_last_pkg_json, override_head, detach_head, ignore_newest_version, message, ver, increment, prerelease_id, patch, minor, major, pre_release, increment_by, partial, save_exit_code_file } => {
                let release = if pre_release.is_some() {
                    Some("prerelease".to_string())
                } else if major {
                    Some("major".to_string())
                } else if minor {
                    Some("minor".to_string())
                } else if patch {
                    Some("patch".to_string())
                } else {
                    increment
                };
                let pre_id = prerelease_id.or(pre_release.filter(|p| !p.is_empty()));
                let opts = bit_core::from_scope::TagFromScopeOptions { push, rebuild_artifacts, ignore_last_pkg_json, override_head, detach_head, ignore_newest_version, message, release, pre_id, increment_by, exact: ver, partial };
                crate::remote_cmds::tag_from_scope(&data, &opts, save_exit_code_file.as_deref())
            }
            Cmd::Sign { ids, multiple: _, always_succeed, push, lane, rebuild, original_scope, save_locally, reuse_capsules, tasks, save_exit_code_file, keep_workspace, partial, legacy_output, save_report_file, report_dir } => {
                let opts = bit_core::sign::SignOptions {
                    lane,
                    push,
                    rebuild,
                    save_locally,
                    original_scope,
                    tasks: tasks.map(|t| t.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default(),
                    keep_workspace,
                    reuse_capsules,
                    partial,
                    no_modified_log: false,
                };
                crate::remote_cmds::sign(&ids, &opts, always_succeed, save_exit_code_file.as_deref(), legacy_output, save_report_file.as_deref(), report_dir.as_deref())
            }
            Cmd::Build { ids, dir, unmodified, tasks, skip_tasks, skip_tests, loose, no_cache, reuse_capsules } => {
                if no_cache {
                    bit_core::task_cache::disable();
                }
                if reuse_capsules {
                    bit_core::build_pipeline::reuse_capsules();
                }
                warn_dangling_global_bit_links().and_then(|_| crate::remote_cmds::build(&ids, dir, unmodified, tasks.as_deref(), skip_tasks.as_deref(), skip_tests, loose))
            }
            Cmd::Run { app, port, skip_compile, watch, no_browser, args, .. } if watch => {
                run_env(no_browser, args.as_deref());
                crate::remote_cmds::run_app_watching(app.as_deref(), port, skip_compile)
            }
            Cmd::Run { app, port, skip_compile, no_browser, args, .. } => {
                run_env(no_browser, args.as_deref());
                crate::remote_cmds::run_app(app.as_deref(), port, skip_compile)
            }
            Cmd::Dependents { component_name, json } => crate::graph_view::dependents(&component_name, json),
            Cmd::Graph { id, remote, layout, mermaid, dot, svg, png, depth, dependents, dependencies, changed, cycles, include_dependencies, json, .. } => {
                if remote.is_none() {
                    crate::remote_cmds::fetch_pending_objects();
                }
                crate::graph_view::graph(id.as_deref(), remote.as_deref(), &crate::graph_view::GraphOpts { layout, png, svg, mermaid, dot, json, cycles, include_dependencies, depth, dependents, dependencies, changed })
            }
            Cmd::Doctor { diagnosis_name, json, list, save, archive, include_node_modules, include_public, exclude_local_scope, remote, report } => {
                if let Some(path) = report {
                    return crate::doctor_view::report(&path, json);
                }
                let flags = crate::doctor_view::DoctorFlags { json, list, save, archive, include_node_modules, include_public, exclude_local_scope, remote };
                crate::doctor_view::doctor(diagnosis_name.as_deref(), flags)
            }
            Cmd::Use { component_id } => crate::component_cmds::use_aspect(&component_id),
            Cmd::Script { script_name, list } => crate::script_view::script(script_name.as_deref(), list),
            Cmd::DebugLoad { component_id, json } => crate::debug_load_view::debug_load(&component_id, json),
            Cmd::Why { package, all, json } => crate::remote_cmds::why(&package, all, json),
            Cmd::Audit { all, json } => crate::remote_cmds::audit(all, json),
            Cmd::App(AppCmd::List { json }) => crate::app_view::list(json),
            Cmd::Export { patterns, dry_run, all, all_versions, eject, open_browser, verbose, json, resume, head_only, origin_directly, fork_lane_new_scope, create_scopes, check, .. } => crate::export_view::export(
                &bit_core::export::ExportOptions {
                    dry_run,
                    patterns: patterns.iter().flat_map(|p| p.split(',')).map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect(),
                    all_versions: all || all_versions,
                    head_only,
                    fork_lane_new_scope,
                    origin_directly,
                    resume,
                    git: None,
                    create_scopes,
                    ask_create_scope: crate::export_view::create_scope_question(),
                    resend: Vec::new(),
                    origin: None,
                    only: None,
                    // (a terminal's export reports bit.cloud's queue at once)
                    busy_wait: None,
                    check,
                },
                &crate::export_view::Flags { verbose, json, open_browser, eject },
            ),
            Cmd::Log { id, limit, json, parents, one_line, full_hash, full_message, remote: true, .. } => crate::workspace_cmds::log_remote(&id, limit, json, parents, one_line, full_hash, full_message),
            Cmd::Log { id, limit, json, parents, one_line, full_hash, full_message, .. } => {
                crate::remote_cmds::fetch_pending_objects();
                crate::workspace_cmds::log(&id, limit, json, parents, one_line, full_hash, full_message)
            }
            Cmd::Blame { filepath, include_message } => crate::ide::blame_cmd(&filepath, include_message),
            Cmd::DebugDeps { verbose } => crate::workspace_cmds::debug_deps(verbose),
            Cmd::DebugComponent { id } => crate::workspace_cmds::debug_component(&id),
            Cmd::Init { dir, bare: Some(name), shared, .. } => {
                let dir = match dir {
                    Some(d) => d,
                    None => std::env::current_dir()?,
                };
                bit_core::workspace::init::init_bare(&dir, Some(name.as_str()), shared.as_deref())?;
                println!(" ✓ initialized an empty bare bit scope {}", dir.display());
                println!("   next › in a workspace: {BIT} remote add file://{}", dir.canonical().unwrap_or(dir.clone()).display());
                Ok(())
            }
            Cmd::Init {
                dir,
                default_scope,
                name,
                generator,
                default_directory,
                bitmap,
                manifest,
                standalone,
                reset,
                reset_hard,
                reset_new,
                reset_lane_new,
                reset_scope,
                external_package_manager,
                no_package_json,
                force,
                skip_interactive,
                agent,
                mcp,
                ..
            } => crate::remote_cmds::init(
                dir,
                bit_core::workspace::init::InitOptions {
                    default_scope,
                    name,
                    generator: generator.map(|g| g.split(',').map(|e| e.trim().to_string()).filter(|e| !e.is_empty()).collect()),
                    default_directory,
                    bitmap,
                    manifest,
                    standalone,
                    reset,
                    reset_hard,
                    reset_new,
                    reset_lane_new,
                    reset_scope,
                    external_package_manager,
                    force,
                    no_package_json,
                },
                crate::agents_view::InitAgentFlags { agent, mcp, skip_interactive },
            ),
            Cmd::Mcp { cmd: None } => {
                println!("{}", crate::agents_view::no_local_server());
                Ok(())
            }
            Cmd::Mcp { cmd: Some(McpServerCmd::Start { .. }) } => bail!("{}", crate::agents_view::no_local_server()),
            Cmd::Mcp { cmd: Some(McpServerCmd::Setup { editor }) } => crate::agents_view::setup(&editor),
            Cmd::Mcp { cmd: Some(McpServerCmd::Rules { editor, print }) } => crate::agents_view::rules(&editor, print),
            // no ids (legacy's importAllComponents): every exported workspace component's latest objects, nothing written
            Cmd::Import { ids, path: None, owner: false, fetch_deps, merge, override_local, all_history, .. } if ids.is_empty() => {
                // the workspace's write lock, once for the whole command (docs/harmony-2.md, D1)
                let _lock = crate::cap_cmd::lock_writes("units.import")?;
                let ws = bit_core::workspace::Workspace::find(&std::env::current_dir()?)?;
                // manifest mode: bit.lock's soft tags released since (a release pull request's, a new package's first
                // release) settled first, as CI's import settles them - at those versions, exported, before the import
                if ws.is_manifest_mode() {
                    let settled = bit_core::snap::settle_soft_tags(&ws, Some(&bit_core::remote::Remote::new()))?;
                    if !settled.is_empty() {
                        bit_core::progress::log(&format!("import: {} soft tag(s) already released: {}", settled.len(), settled.iter().map(|(id, v)| format!("{id}@{v}")).collect::<Vec<_>>().join(", ")));
                    }
                }
                // (exported ones only: a snap never exported has no remote to come from - legacy's hasScope)
                let all: Vec<String> = ws.bitmap()?.entries.iter().filter(|e| !e.is_new() && !e.scope().is_empty()).map(|e| e.id().to_string()).collect();
                // writing every component as its remote has it is checkout's job (legacy importAccordingToBitMap)
                if (merge.is_some() || override_local) && !all.is_empty() {
                    bail!(
                        "{BIT} import with no ids and {} flag is not supported.\nto write the components from .bitmap file according to their remote, please use \"{BIT} checkout reset --all\"",
                        if merge.is_some() { "--merge" } else { "--override" }
                    );
                }
                // on an exported lane: the remote lane merged into the local one first (legacy merges the lane object)
                let moved = bit_core::checkout::sync_current_lane(&ws, &bit_core::remote::Remote::new())?;
                if all.is_empty() {
                    println!(" · nothing to import: the workspace has no exported components");
                } else {
                    // the lane's components at their remote lane heads: only the lane's history, not main's head
                    // (legacy getBitIdsForLanes) - and the version the workspace is on, when it's another one;
                    // main's at their remote head
                    let lane_heads = crate::remote_cmds::current_lane_remote_heads(&ws)?;
                    let bitmap = ws.bitmap()?;
                    let bitmap_version = |id: &str| bitmap.entries.iter().find(|e| e.id().to_string() == id).map(|e| e.version().to_string()).filter(|v| !v.is_empty());
                    let wanted: Vec<String> = all
                        .iter()
                        .flat_map(|id| match lane_heads.get(id) {
                            None => vec![id.clone()],
                            Some(h) => {
                                let at = bitmap_version(id).filter(|v| v != h);
                                std::iter::once(format!("{id}@{h}")).chain(at.map(|v| format!("{id}@{v}"))).collect()
                            }
                        })
                        .collect();
                    crate::remote_cmds::import_with(wanted, None, true, false, false, true, false)?;
                    // main's components at the version the workspace is on too, when it isn't here after the head's
                    // (a .bitmap behind the remote head - a git pull of CI's tags - else has the head's Version
                    // only, not its own; legacy imports the .bitmap ids with their versions). Best effort, each on
                    // its own: a .bitmap claiming a version the remote doesn't have (out of sync) isn't an error
                    let repo = bit_core::repo::Repository::open(&ws.scope_path)?;
                    let have = |id: &str, v: &str| {
                        let cid = bit_core::models::ComponentId::parse(id).0;
                        bit_core::models::ModelComponent::load(&repo, &cid).ok().flatten().and_then(|m| m.resolve(v)).is_some_and(|h| repo.has(&h))
                    };
                    for id in all.iter().filter(|id| !lane_heads.contains_key(*id)) {
                        if let Some(v) = bitmap_version(id).filter(|v| !have(id, v)) {
                            let _ = crate::remote_cmds::import_quiet(vec![format!("{id}@{v}")]);
                        }
                    }
                    if all_history {
                        crate::remote_cmds::fetch_all_history(&all)?;
                    }
                }
                if !moved.is_empty() {
                    println!(" ✓ {} component{} updated from the remote lane ({BIT} checkout head to write them)", moved.len(), if moved.len() == 1 { "" } else { "s" });
                }
                if fetch_deps {
                    crate::remote_cmds::fetch_deps(&all)?;
                }
                Ok(())
            }
            Cmd::Import { ids, .. } if ids.is_empty() => bail!("the components to import (--path and --owner need them)"),
            Cmd::Import { ids, path, objects, include_deprecated, owner, skip_dependency_installation, override_local, fetch_deps, write_to_empty_dir, track_only, save_in_lane, dependents, dependents_via, all_history, dependencies, merge, write_deps, lane_only, .. } => {
                // the workspace's write lock, once for the whole command (docs/harmony-2.md, D1)
                let _lock = crate::cap_cmd::lock_writes("units.import")?;
                let merge = match merge.as_deref() {
                    None => None,
                    Some("") => Some(bit_core::checkout::Strategy::None),
                    Some(s @ ("theirs" | "ours" | "manual")) => Some(bit_core::checkout::Strategy::parse(s)?),
                    Some(s) => bail!("merge must be one of the following: theirs, ours, manual (got \"{s}\")"),
                };
                // --dependents / --dependents-via: the components on the paths from the workspace's to these, too
                let ids = if dependents || dependents_via.is_some() { crate::remote_cmds::with_dependents(&ids, dependents_via.as_deref())? } else { ids };
                let ids = if lane_only { crate::remote_cmds::lane_only_ids(&ids, include_deprecated)? } else { ids };
                crate::remote_cmds::import_ext(ids.clone(), path, objects, include_deprecated, owner, skip_dependency_installation, override_local, write_to_empty_dir, track_only, save_in_lane, merge)?;
                if let Some(target) = write_deps.as_deref() {
                    crate::component_cmds::deps_write(Some(target))?;
                }
                if all_history {
                    crate::remote_cmds::fetch_all_history(&ids)?;
                }
                if dependencies {
                    let deps = crate::remote_cmds::component_dependencies_of(&ids)?;
                    if !deps.is_empty() {
                        crate::remote_cmds::import_ext(deps, None, objects, include_deprecated, false, skip_dependency_installation, override_local, false, false, false, None)?;
                    }
                }
                if fetch_deps {
                    crate::remote_cmds::fetch_deps(&ids)?;
                }
                Ok(())
            }
            Cmd::RunAction { name, remote, options } => crate::remote_cmds::run_action(&name, &remote, options.as_deref()),
            Cmd::Lane(LaneCmd::Create { name, scope, alias, .. }) => crate::remote_cmds::lane_create(&name, scope.as_deref(), alias.as_deref()),
            // --pattern: the lane's matching components only - a switch into this (empty) workspace with that pattern
            Cmd::Lane(LaneCmd::Import { lane, skip_dependency_installation, pattern: Some(pattern), branch, .. }) => {
                if branch {
                    crate::switch_view::git_branch_for_lane(&lane, false)?;
                }
                let opts = bit_core::switch::SwitchOptions { lane, skip_fetch: false, fetch: false, strategy: Default::default(), workspace_only: false, pattern: Some(pattern), alias: None, scopes: None, dry_run: false };
                crate::switch_view::switch(&opts, false, skip_dependency_installation, false, false)
            }
            Cmd::Lane(LaneCmd::Import { lane, full, skip_dependency_installation, branch, .. }) => {
                // (legacy createGitBranchForLane, before the lane is imported)
                if branch {
                    crate::switch_view::git_branch_for_lane(&lane, false)?;
                }
                crate::remote_cmds::lane_import(&lane, full, skip_dependency_installation)
            }
            Cmd::Lane(LaneCmd::List { details, json, remote, merged, not_merged }) => crate::lane_view::list(details, json, remote.as_deref(), merged, not_merged),
            Cmd::Lane(LaneCmd::Show { lane, json, remote }) => crate::lane_view::show(lane.as_deref(), json, remote),
            Cmd::Lane(LaneCmd::Current { json }) => crate::lane_view::current(json),
            Cmd::Lane(LaneCmd::Remove { lanes, force, silent, remote }) => crate::lane_view::remove(&lanes, force, silent, remote),
            Cmd::Env { cmd: None, json } => crate::component_cmds::envs(json),
            Cmd::Env { cmd: Some(e), .. } => match e {
                EnvCmd::Set { pattern, env } => crate::component_cmds::env_set(&pattern, &env),
                EnvCmd::Unset { pattern } => crate::component_cmds::env_unset(&pattern),
                EnvCmd::Replace { current, new } => crate::component_cmds::env_replace(&current, &new),
                EnvCmd::List { json } => crate::component_cmds::envs(json),
                EnvCmd::Get { component_name, services } => crate::script_view::env_get(&component_name, services.as_deref()),
                EnvCmd::Update { env_id, pattern } => crate::component_cmds::env_update(env_id.as_deref(), pattern.as_deref()),
                EnvCmd::Other(args) => bail!("bitx doesn't have \"env {}\" yet", args.first().map(|a| a.to_string_lossy().into_owned()).unwrap_or_default()),
            },
            Cmd::SetPeer { id, range } => crate::component_cmds::deps_peer(&id, range.as_deref(), false),
            Cmd::UnsetPeer { id } => crate::component_cmds::deps_peer(&id, None, true),
            Cmd::Deps(d) => match d {
                DepsCmd::Get { component, tree, scope } => crate::component_cmds::deps_get(&component, tree, scope),
                DepsCmd::Blame { component, dependency } => crate::component_cmds::deps_blame(&component, &dependency),
                DepsCmd::Set { pattern, packages, dev, peer, optional } => crate::component_cmds::deps_set(&pattern, &packages, dev, peer, optional),
                DepsCmd::Remove { pattern, packages, dev, peer } => crate::component_cmds::deps_remove(&pattern, &packages, dev, peer, false),
                DepsCmd::Unset { pattern, packages, dev, peer } => crate::component_cmds::deps_remove(&pattern, &packages, dev, peer, true),
                DepsCmd::Fix { pattern, dry_run, prune } => crate::component_cmds::deps_fix(pattern.as_deref(), dry_run, prune),
                DepsCmd::Reset { pattern } => crate::component_cmds::deps_reset(&pattern, false),
                DepsCmd::Eject { pattern } => crate::component_cmds::deps_reset(&pattern, true),
                DepsCmd::SetPeer { id, range } => crate::component_cmds::deps_peer(&id, range.as_deref(), false),
                DepsCmd::UnsetPeer { id } => crate::component_cmds::deps_peer(&id, None, true),
                DepsCmd::Usage { dependency, json } => crate::component_cmds::deps_usage(&dependency, json),
                DepsCmd::Write { target } => {
                    let _lock = crate::cap_cmd::lock_writes("deps.write")?;
                    crate::component_cmds::deps_write(target.as_deref())
                }
                DepsCmd::Circular { json, include_deps } => crate::cloud_cmds::deps_circular(json, include_deps),
                DepsCmd::Other(args) => bail!("bitx doesn't have \"deps {}\" yet", args.first().map(|a| a.to_string_lossy().into_owned()).unwrap_or_default()),
            },
            Cmd::Aspect(cmd) => match cmd {
                AspectCmd::Set { pattern, aspect_id, config, merge } => crate::component_cmds::aspect_set(&pattern, &aspect_id, config.as_deref(), merge),
                AspectCmd::Unset { pattern, aspect_id } => crate::component_cmds::aspect_unset(&pattern, &aspect_id),
                AspectCmd::Update { aspect_id, pattern } => crate::component_cmds::aspect_update(&aspect_id, pattern.as_deref()),
                AspectCmd::Other(args) => bail!("bitx doesn't have \"aspect {}\" yet", args.first().map(|a| a.to_string_lossy().into_owned()).unwrap_or_default()),
            },
            Cmd::Lane(LaneCmd::Merge { ours, theirs, .. }) if ours || theirs => {
                bail!("the \"--ours\" and \"--theirs\" flags are deprecated. use \"--auto-merge-resolve\" instead. see \"bit lane merge --help\" for more information")
            }
            Cmd::Lane(LaneCmd::Merge { keep_readme, fetch_current, .. })
                if keep_readme || fetch_current =>
            {
                let flags: Vec<&str> = [(keep_readme, "--keep-readme"), (fetch_current, "--fetch-current")]
                    .into_iter()
                    .filter(|(on, _)| *on)
                    .map(|(_, f)| f)
                    .collect();
                bail!("{BIT} lane merge {} isn't in bitx yet", flags.join(" "))
            }
            Cmd::Lane(LaneCmd::Merge { lane, pattern, auto_merge_resolve, manual, workspace, no_snap, no_auto_snap, message, skip_fetch, squash, no_squash, ignore_config_changes, skip_dependency_installation, detach_head, resolve_unrelated, tag, include_deps, exclude_non_lane_comps, build, .. }) => {
                let resolve_unrelated = match resolve_unrelated.as_deref() {
                    None => None,
                    Some("ours") | Some("") => Some(bit_core::merge::Strategy::Ours),
                    Some("theirs") => Some(bit_core::merge::Strategy::Theirs),
                    Some(other) => bail!("--resolve-unrelated takes ours or theirs, got \"{other}\""),
                };
                crate::lane_view::merge(&lane, pattern.as_deref(), auto_merge_resolve.as_deref(), manual, workspace, no_snap, no_auto_snap, message.as_deref(), skip_fetch, squash.then_some(true).or(no_squash.then_some(false)), ignore_config_changes, skip_dependency_installation, detach_head, resolve_unrelated, tag, include_deps, exclude_non_lane_comps, build)
            }
            Cmd::Lane(LaneCmd::Diff { values, pattern, stat, no_pager }) => crate::lane_view::diff(&values, pattern.as_deref(), stat, no_pager),
            Cmd::Lane(LaneCmd::Alias { lane, alias }) => crate::lane_view::alias(&lane, &alias),
            Cmd::Lane(LaneCmd::History { lane, id, json }) => crate::lane_view::history(lane.as_deref(), id.as_deref(), json),
            Cmd::Lane(LaneCmd::Checkout { history_id, auto_merge_resolve, skip_dependency_installation }) => {
                crate::lane_view::checkout_history(&history_id, false, false, auto_merge_resolve.as_deref(), skip_dependency_installation)
            }
            Cmd::Lane(LaneCmd::Revert { history_id, restore_deleted_components, auto_merge_resolve, skip_dependency_installation }) => {
                crate::lane_view::checkout_history(&history_id, true, restore_deleted_components, auto_merge_resolve.as_deref(), skip_dependency_installation)
            }
            Cmd::Lane(LaneCmd::ChangeScope { scope, lane_name }) => crate::lane_view::change_scope(&scope, lane_name.as_deref()),
            Cmd::Lane(LaneCmd::HistoryDiff { ids, lane, pattern, stat, no_pager }) => crate::lane_view::history_diff(&ids, lane.as_deref(), pattern.as_deref(), stat, no_pager),
            Cmd::Lane(LaneCmd::Fetch { lane, all }) => crate::lane_view::fetch(lane.as_deref(), all),
            Cmd::Lane(LaneCmd::Updates { lane, undo: true, json }) => crate::lane_view::undo_updates(lane.as_deref(), json),
            Cmd::Lane(LaneCmd::Updates { lane, json, .. }) => crate::lane_view::updates(lane.as_deref(), json),
            Cmd::Lane(LaneCmd::Rename { new_name, lane_name }) => crate::lane_view::rename(&new_name, lane_name.as_deref()),
            Cmd::Lane(LaneCmd::MergeAbort { .. }) => crate::lane_view::merge_abort(),
            Cmd::Lane(LaneCmd::MergeMove { new_lane_name, scope }) => {
                let ws = bit_core::workspace::Workspace::find(&std::env::current_dir()?)?;
                let c = bit_core::lane_merge::merge_move(&ws, &new_lane_name, scope.as_deref())?;
                println!(" ✓ moved the merge state to lane {} ({} components); the previous lane is back to before its merge", c.id, c.components);
                Ok(())
            }
            // `lane switch` is `switch`
            Cmd::Lane(LaneCmd::Other(args)) if args.first().is_some_and(|a| a == "switch") => {
                use clap::Parser;
                Cli::parse_from(std::iter::once(OsString::from("bit")).chain(args)).run()
            }
            Cmd::Lane(LaneCmd::Other(args)) => bail!("bitx doesn't have \"lane {}\" yet", args.first().map(|a| a.to_string_lossy().into_owned()).unwrap_or_default()),
            Cmd::InternalCompleteFetch { list } => crate::remote_cmds::complete_fetch(&list),
            Cmd::InternalApiTypesRefresh => crate::api_refresh::run(),
            Cmd::InternalWarmEnvData => crate::remote_cmds::warm_env_data(),
            Cmd::Install { force, legacy_roots, frozen, verbose, accept_registry_integrity, skip_compile, packages, lifecycle, save_prefix, add_missing_deps, skip_unavailable, lockfile_only, allow_scripts, disallow_scripts, skip_import, ignore_scripts, .. } => {
                bit_core::install::lifecycle::IGNORE_SCRIPTS.store(ignore_scripts, std::sync::atomic::Ordering::Relaxed);
                // through the deps capabilities (docs/harmony-2.md), under the workspace's write lock
                let app = crate::cap_cmd::app()?;
                let _lock = crate::remote_cmds::install_write_lock(&app, "deps.install")?;
                // (the heartbeat's top-level phase; the install's own steps follow it)
                bit_core::progress::mark("install");
                // legacy's install imports first (importCurrentObjects): the workspace components' remote heads, and
                // the versions a `git pull` brought into .bitmap (CI's merge commit) - the heads' requests running
                // while the packages install, what they brought written after
                let refresh = (!skip_import).then(crate::remote_cmds::import_current_objects_start);
                let installed = (|| -> Result<()> {
                    if !allow_scripts.is_empty() || !disallow_scripts.is_empty() {
                        app.get::<bitx_capabilities::deps::Deps>()?.set_allow_scripts(&allow_scripts, &disallow_scripts)?;
                    }
                    if !packages.is_empty() {
                        crate::remote_cmds::add_packages(&packages, lifecycle == "peer", &save_prefix)?;
                    }
                    if lockfile_only {
                        let r = app.get::<bitx_capabilities::deps::Install>()?.lockfile_only()?;
                        println!(" ✓ resolved {} packages · bit.lock {}", r.packages, if r.lock_written { "written" } else { "up to date" });
                        return Ok(());
                    }
                    let skipped = if add_missing_deps { crate::remote_cmds::add_missing_packages(&save_prefix, skip_unavailable)? } else { Vec::new() };
                    crate::remote_cmds::install_prefetching(force, legacy_roots, frozen, verbose, accept_registry_integrity, skip_compile, &skipped)
                })();
                if let Some(r) = refresh {
                    r.finish();
                }
                installed
            }
            Cmd::Uninstall { packages } => {
                // through the install capability (docs/harmony-2.md), under the workspace's write lock
                let app = crate::cap_cmd::app()?;
                let install = app.get::<bitx_capabilities::deps::Install>()?;
                let _lock = crate::remote_cmds::install_write_lock(&app, "deps.uninstall")?;
                let removed = install.remove_from_policy(&packages)?;
                for name in &removed {
                    println!(" - {name}  workspace.jsonc");
                }
                if removed.is_empty() {
                    println!(" · none of these is in the workspace policy");
                }
                crate::remote_cmds::install(false, false, false, false, false, true)
            }
            Cmd::Eject { pattern, force, skip_dependency_installation, json, keep_files } => {
                // the workspace's write lock, once for the whole command (docs/harmony-2.md, D1)
                let _lock = crate::cap_cmd::lock_writes("units.eject")?;
                crate::pkg_view::eject(&pattern, force, keep_files, skip_dependency_installation, json)
            }
            Cmd::Artifacts { pattern, aspect, task, files, out_dir } => crate::pkg_view::artifacts(&pattern, aspect.as_deref(), task.as_deref(), files.as_deref(), out_dir.as_deref()),
            Cmd::Revert { pattern, to, skip_dependency_installation, .. } => crate::stash_view::revert(&pattern, &to, skip_dependency_installation),
            Cmd::Stash { cmd } => match cmd {
                StashCmd::Save { pattern, message, include_new } => crate::stash_view::save(pattern.as_deref(), message.as_deref(), include_new),
                StashCmd::Load { stash_id, auto_merge_resolve, manual, force_ours, force_theirs } => {
                    let strategy = match (auto_merge_resolve, manual, force_ours, force_theirs) {
                        (_, _, true, _) => bit_core::checkout::Strategy::ForceOurs,
                        (_, _, _, true) => bit_core::checkout::Strategy::ForceTheirs,
                        (Some(s), _, _, _) => bit_core::checkout::Strategy::parse(&s)?,
                        (None, true, _, _) => bit_core::checkout::Strategy::Manual,
                        _ => bit_core::checkout::Strategy::None,
                    };
                    crate::stash_view::load(stash_id.as_deref(), strategy)
                }
                StashCmd::List => crate::stash_view::list(),
            },
            Cmd::Link { names, json, target, comp_summary, rewire, peers, as_name, remove, force, dir, .. } => {
                if let Some(name) = as_name {
                    return crate::link_as::link_as(&name, remove, force, dir.as_deref(), json);
                }
                // the workspace's write lock (docs/harmony-2.md, D1) for the rewire and the link (none outside a workspace)
                let app = crate::cap_cmd::app()?;
                let _lock = app.lock_writes("deps.link", &harmony::Progress::silent())?;
                if rewire {
                    crate::link_view::rewire(&names, json)?;
                }
                crate::link_view::link(&names, json, target.as_deref(), comp_summary, peers)
            }
            Cmd::Update { patterns, yes, patch, minor, major: _, semver } => {
                use bit_core::update::Bump;
                let bump = if patch { Bump::Patch } else if minor { Bump::Minor } else if semver { Bump::Semver } else { Bump::Latest };
                crate::update_view::update(&patterns, yes, bump)
            }
            Cmd::WsConfig { cmd } => match cmd {
                None => crate::remote_cmds::ws_config_status(),
                Some(WsConfigCmd::Write { clean, writers, force, no_dedupe, dry_run, verbose, json, .. }) => {
                    let writers = writers.map(|w| w.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect());
                    crate::remote_cmds::ws_config_write(bit_core::ws_config::WsConfigOptions { force, dry_run, always: true, writers, no_dedupe, clean }, verbose, json)
                }
                Some(WsConfigCmd::Clean { writers, dry_run, silent, json }) => {
                    let writers = writers.map(|w| w.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect());
                    crate::remote_cmds::ws_config_clean(writers, dry_run, silent, json)
                }
                Some(WsConfigCmd::List { json }) => crate::remote_cmds::ws_config_list(json),
            },
            Cmd::Snap { ids, message, ignore_issues, unmodified, detach_head, skip_auto_snap, build, skip_build, skip_tests, skip_tasks, loose, ignore_build_errors, .. } => {
                crate::remote_cmds::snap(&ids, &message, ignore_issues.as_deref(), unmodified, detach_head, skip_auto_snap, crate::remote_cmds::LocalBuild { build, skip_build, skip_tests, skip_tasks, loose, ignore_build_errors })
            }
            Cmd::Tag { editor: Some(_), .. } => bail!("{BIT} tag --editor isn't in bitx yet: use -m, or --soft then --persist"),
            Cmd::Tag { unmerged: true, .. } => bail!("{BIT} tag --unmerged isn't in bitx yet: complete the merge with {BIT} merge --resolve, then tag"),
            Cmd::Tag { ids, message, ver, increment, prerelease_id, patch, minor, major, pre_release, auto_tag_increment, increment_by, from_api, unmodified, snapped, skip_auto_tag, ignore_issues, soft, persist, versions_file, ignore_newest_version, detach_head, rebuild_deps_graph, build, skip_build, skip_tests, skip_tasks, loose, ignore_build_errors, .. } => {
                // the workspace's write lock, once for the whole command (docs/harmony-2.md, D1)
                let _lock = crate::cap_cmd::lock_writes("units.tag")?;
                if rebuild_deps_graph {
                    crate::remote_cmds::rebuild_deps(&ids)?;
                }
                // --versions-file: `id: version` per line - the version of every component tagged (it doesn't
                // pick them; like legacy, one tagged that isn't listed stops the tag)
                let versions = match &versions_file {
                    Some(f) => {
                        let text = std::fs::read_to_string(f).with_context(|| format!("reading {f}"))?;
                        let mut m = std::collections::HashMap::new();
                        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
                            let (id, v) = line.split_once(':').ok_or_else(|| anyhow::anyhow!("{f}: \"{line}\" isn't `component-id: version`"))?;
                            m.insert(id.trim().to_string(), v.trim().to_string());
                        }
                        Some(m)
                    }
                    None => None,
                };
                if persist.as_deref().is_some_and(|p| !p.is_empty() && p != "skip-build") {
                    bail!("unknown value for --persist, use either --persist or --persist=skip-build");
                }
                // a release type that wasn't asked for: the API change can say what it should be
                let release_given = ver.is_some() || increment.is_some() || patch || minor || major || pre_release.is_some() || versions.is_some();
                if [patch, minor, major, pre_release.is_some()].iter().filter(|x| **x).count() > 1 {
                    bail!("you can use only one of the following - patch, minor, major, pre-release");
                }
                let release = increment.unwrap_or_else(|| {
                    if major {
                        "major"
                    } else if minor {
                        "minor"
                    } else if pre_release.is_some() {
                        "prerelease"
                    } else {
                        "patch"
                    }
                    .into()
                });
                let pre_id = prerelease_id.or(pre_release.filter(|p| !p.is_empty()));
                let opts = bit_core::snap::TagOpts { release, exact: ver, pre_id, auto_release: auto_tag_increment, increment_by, unmodified, snapped, skip_auto_tag, ignore_issues, soft, persist: persist.is_some(), ignore_newest: ignore_newest_version, detach_head, versions, releases: None, exact_releases: None };
                // (`--persist=skip-build`: tagged without the build)
                let skip_build = skip_build || persist.as_deref() == Some("skip-build");
                // no release type asked for: each component's API change picks its own (unless `api_bump` is off)
                let from_api = from_api || (!release_given && crate::remote_cmds::api_bump_by_default());
                crate::remote_cmds::tag(&ids, &message, &opts, crate::remote_cmds::ApiBump { from_api, release_given }, crate::remote_cmds::LocalBuild { build, skip_build, skip_tests, skip_tasks, loose, ignore_build_errors })
            }
            Cmd::Reset { never_exported: true, force, .. } => crate::remote_cmds::reset_never_exported(force),
            Cmd::Reset { ids, soft: true, .. } => {
                // through the units capability (docs/harmony-2.md), under the workspace's write lock
                let app = crate::cap_cmd::app()?;
                let progress = harmony::Progress::silent();
                let _lock = app.lock_writes("units.reset", &progress)?;
                let r = app.get::<bitx_capabilities::units::Units>()?.reset(bitx_capabilities::units::ResetInput { ids, soft: true, ..Default::default() }, &progress)?;
                let st = crate::pretty::Style::detect();
                if r.reset.is_empty() {
                    println!(" {} no soft-tags to reset", st.dim("·"));
                } else {
                    println!(" {} {}", st.green("✓"), st.bold(&format!("dropped the soft-tag of {} component{}", r.reset.len(), if r.reset.len() == 1 { "" } else { "s" })));
                    for u in &r.reset {
                        println!("   {} {}", st.dim("·"), u.id);
                    }
                    crate::remote_cmds::print_reset_files(&st, &r.manifests);
                }
                Ok(())
            }
            Cmd::Reset { ids, all, head, force, silent, .. } => crate::remote_cmds::reset(&ids, all || (silent && ids.is_empty()), head, force),
            Cmd::Checkout { interactive_merge: true, .. } => bail!("{BIT} checkout --interactive-merge isn't in bitx yet: use --auto-merge-resolve <manual|ours|theirs>"),
            Cmd::Checkout { include_new_from_scope: true, to, .. } if to != "head" => bail!("--include-new-from-scope is only relevant when running \"bit checkout head\""),
            Cmd::Checkout { include_new_from_scope: true, dry_run: true, .. } => bail!("--dry-run doesn't apply with --include-new-from-scope"),
            Cmd::Checkout { to, patterns, all, auto_merge_resolve, manual, force_ours, force_theirs, workspace_only, skip_dependency_installation, verbose, include_new_from_scope, dry_run, json, .. } => {
                let strategy = match (auto_merge_resolve, manual, force_ours, force_theirs) {
                    (_, _, true, _) => bit_core::checkout::Strategy::ForceOurs,
                    (_, _, _, true) => bit_core::checkout::Strategy::ForceTheirs,
                    (Some(s), _, _, _) => bit_core::checkout::Strategy::parse(&s)?,
                    (None, true, _, _) => bit_core::checkout::Strategy::Manual,
                    _ => bit_core::checkout::Strategy::None,
                };
                let opts = bit_core::checkout::Options { to: bit_core::checkout::To::parse(&to)?, patterns, all, strategy, workspace_only };
                // the workspace's write lock, once for the whole command (docs/harmony-2.md, D1)
                let _lock = crate::cap_cmd::lock_writes("units.checkout")?;
                crate::remote_cmds::checkout_guarded(&opts, verbose, skip_dependency_installation, dry_run, json)?;
                if include_new_from_scope {
                    crate::remote_cmds::import_new_from_default_scope(skip_dependency_installation)?;
                }
                Ok(())
            }
            Cmd::RefreshHeads => crate::remote_cmds::refresh_heads(),
            Cmd::Add { paths, id, main, namespace, scope, env, json, root } => crate::workspace_cmds::add(paths, id, main, namespace, scope, env, json, root),
            Cmd::Move { from, to } => crate::workspace_cmds::move_component(&from, &to),
            Cmd::Start { port, host, no_browser, skip_compilation, next, .. } => {
                crate::remote_cmds::fetch_pending_objects();
                crate::workspace_cmds::start_native(host, port, no_browser, skip_compilation, next)
            }
            Cmd::Whoami => crate::account_cmds::whoami(),
            Cmd::Login { port, no_browser, skip_config_update, machine_name, refresh_token } => {
                crate::account_cmds::login(&bit_core::account::LoginOptions { port, no_browser, skip_config_update, machine_name, refresh_token })
            }
            Cmd::Logout => crate::account_cmds::logout(),
            Cmd::Version { json, verbose, build } => crate::account_cmds::version(json, verbose, build),
            Cmd::Upgrade { check, version, dry_run } => crate::upgrade_cmd::run(crate::upgrade_cmd::Opts { check, version, dry_run }),
            Cmd::Config { action, json } => match action {
                None => crate::account_cmds::config_list(None, json),
                Some(ConfigCmd::List { origin, json: list_json }) => crate::account_cmds::config_list(origin.as_deref(), json || list_json),
                Some(ConfigCmd::Get { key }) => crate::account_cmds::config_get(&key),
                Some(ConfigCmd::Set { key, value, local, local_track }) => crate::account_cmds::config_set(&key, &value, local, local_track),
                Some(ConfigCmd::Del { key, origin }) => crate::account_cmds::config_del(&key, origin.as_deref()),
            },
            Cmd::Switch { lane, branch: true, .. } if lane == bit_core::switch::PREVIOUS => bail!("--branch doesn't apply to \"{BIT} switch -\""),
            Cmd::Switch { lane, skip_fetch, auto_merge_resolve, manual, force_ours, force_theirs, workspace_only, skip_dependency_installation, verbose, fetch, head, pattern, alias, json, branch, dry_run, .. } => {
                let fetch = fetch || head;
                let branch = branch && !dry_run;
                let strategy = match (auto_merge_resolve, manual, force_ours, force_theirs) {
                    (_, _, true, _) => bit_core::checkout::Strategy::ForceOurs,
                    (_, _, _, true) => bit_core::checkout::Strategy::ForceTheirs,
                    (Some(s), _, _, _) => bit_core::checkout::Strategy::parse(&s)?,
                    (None, true, _, _) => bit_core::checkout::Strategy::Manual,
                    _ => bit_core::checkout::Strategy::None,
                };
                let opts = bit_core::switch::SwitchOptions { lane, skip_fetch, fetch, strategy, workspace_only, pattern, alias, scopes: None, dry_run };
                // the workspace's write lock, once for the whole command (docs/harmony-2.md, D1)
                let _lock = crate::cap_cmd::lock_writes("lanes.switch")?;
                crate::switch_view::switch(&opts, verbose, skip_dependency_installation, json, branch)
            }
            Cmd::CheckTypes { pattern, unmodified, strict, json, .. } => crate::component_cmds::check_types(pattern.as_deref(), unmodified, strict, json),
            Cmd::Api { pattern, unmodified, full, diff, syntax, base, json } => {
                crate::remote_cmds::fetch_pending_objects();
                crate::component_cmds::api(pattern.as_deref(), unmodified, full, diff, syntax, base.as_deref(), json)
            }
            Cmd::Impact { pattern, offline, details, json, markdown, base, repo, package, fail_on } => {
                if !offline {
                    crate::remote_cmds::fetch_pending_objects();
                }
                crate::component_cmds::impact(pattern.as_deref(), offline, details, json, markdown, base.as_deref(), &repo, &package, fail_on)
            }
            Cmd::Lint { pattern, changed, fix, fix_type, json } => warn_dangling_global_bit_links().and_then(|_| crate::component_cmds::defender(true, pattern.as_deref(), changed, fix, fix_type.as_deref(), false, json)),
            Cmd::Format { pattern, changed, check, json } => crate::component_cmds::defender(false, pattern.as_deref(), changed, false, None, check, json),
            Cmd::Watch => crate::remote_cmds::watch(),
            Cmd::Globals { json } => crate::system_cmds::globals(json),
            Cmd::ClearCache { remote } => crate::system_cmds::clear_cache(remote.as_deref()),
            Cmd::Store(StoreCmd::Prune { auto: true, .. }) => {
                bit_core::install::prune::prune_and_log();
                Ok(())
            }
            Cmd::Store(StoreCmd::Prune { max_age_days, dry_run, json, .. }) => crate::system_cmds::store_prune(max_age_days, dry_run, json),
            Cmd::Store(StoreCmd::InstallRuntime { version, json }) => crate::system_cmds::store_install_runtime(version.as_deref(), json),
            Cmd::Test { args, unmodified, all, junit, json, summary, env, scope, watch, debug, coverage, update_snapshot, .. } => {
                for (on, flag) in [(watch, "--watch"), (debug, "--debug"), (coverage, "--coverage"), (update_snapshot, "--update-snapshot")] {
                    if on {
                        eprintln!(" · {BIT} test {flag} isn't in bitx yet: the tests run once, as usual");
                    }
                }
                if all {
                    eprintln!(" · --all is deprecated, use --unmodified instead");
                }
                // (legacy: --scope prefixes the patterns, `scopeName/**` without any)
                let args = match scope.as_deref() {
                    Some(s) => {
                        eprintln!(" · --scope is deprecated, use the pattern argument instead. e.g. \"scopeName/**\" for the entire scope");
                        vec![format!("{s}/{}", if args.is_empty() { "**".to_string() } else { args.join(", ") })]
                    }
                    None => args,
                };
                let opts = crate::remote_cmds::TestOptions { summary, env };
                if json {
                    crate::remote_cmds::test_json(&args, unmodified || all, junit.as_deref(), &opts)
                } else {
                    warn_dangling_global_bit_links().and_then(|_| crate::remote_cmds::test(&args, unmodified || all, junit.as_deref(), &opts))
                }
            }
            Cmd::Ide { endpoint, body } => crate::ide::run(&endpoint, body),
            Cmd::Cap { method, input } => crate::cap_cmd::run(method.as_deref(), input.as_deref()),
            Cmd::External(args) => passthrough(args),
        }
    }
}

/// `localhost`, `127.x.x.x` or `::1`: an address only this machine reaches.
fn is_loopback_host(host: &str) -> bool {
    host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

impl Cmd {
    /// Whether the command works on the workspace (legacy's `loadAspects`): the debug, account, global-config and
    /// internal commands don't, and run no workspace start-up step.
    fn loads_workspace(&self) -> bool {
        !matches!(
            self,
            Cmd::CatObject { .. }
                | Cmd::CatComponent { .. }
                | Cmd::CatLane { .. }
                | Cmd::VerifyScope { .. }
                | Cmd::Init { .. }
                | Cmd::Mcp { .. }
                | Cmd::Whoami
                | Cmd::Login { .. }
                | Cmd::Logout
                | Cmd::Version { .. }
                | Cmd::Upgrade { .. }
                | Cmd::Config { .. }
                | Cmd::RefreshHeads
                | Cmd::Globals { .. }
                | Cmd::ClearCache { .. }
                | Cmd::Store(_)
                | Cmd::RunAction { .. }
                | Cmd::Scope(ScopeCmd::Serve { .. })
                | Cmd::InternalCompleteFetch { .. }
                | Cmd::InternalApiTypesRefresh
                | Cmd::InternalWarmEnvData
                | Cmd::External(_)
        )
    }

    /// Whether bit.lock's released soft tags are settled in memory (bit_core::read_only::settle_in_memory): every
    /// command but CI's, whose runs settle them on disk and say so (a rerun's release is matched by what it settled)
    fn settles_lock_in_memory(&self) -> bool {
        !matches!(self, Cmd::Ci(_))
    }
}

/// `bitmapAutoSync`'s start-up step (bit_core::bitmap_sync): never fails the command it runs before, and says
/// nothing to a `--json` run (its output is the JSON alone).
/// `bitx ci pr|merge|run --create-scopes`: said to the export through the environment, which every CI step's export
/// reads (scope_create::Policy), rather than threaded through each step's options.
fn ci_create_scopes(on: bool) {
    if on {
        std::env::set_var("BITX_CREATE_SCOPES", "1");
    }
}

/// `bitx ci verify|pr|run|merge`: the workspace's write lock (docs/harmony-2.md, D1), taken once here for the whole
/// flow - its steps (import, install, switch, snap, export, merge, lane cleanup, change requests) take none of their
/// own (the lock isn't reentrant). As install's: none outside a workspace, nor in a manifest workspace whose
/// lifecycle scripts run (a script running bitx again would wait on this lock until it gave up).
fn ci_write_lock(method: &str) -> Result<Option<harmony::WriteLock>> {
    crate::remote_cmds::install_write_lock(&crate::cap_cmd::app()?, method)
}

/// `bitx scope create`: bitx-only (legacy creates bit.cloud scopes in the web UI only)
fn scope_create(scope: &str, description: Option<String>, display_name: Option<String>, public: bool, json: bool) -> Result<()> {
    // through the remote-scopes capability (docs/harmony-2.md): the same bit-core call. A write to bit.cloud only
    // (the workspace is only read): no workspace lock
    let input = bitx_capabilities::cloud::ScopeCreateInput { scope: scope.to_string(), description, display_name, public };
    let outcome = crate::cap_cmd::app()?.get::<bitx_capabilities::cloud::RemoteScopes>()?.create(input, &harmony::Progress::silent())?;
    let st = crate::pretty::Style::detect();
    if json {
        println!("{}", serde_json::json!({ "scope": scope, "created": outcome.created, "alreadyExists": outcome.already_exists }));
    } else if outcome.created {
        let (owner, name) = scope.split_once('.').unwrap_or((scope, scope));
        println!(" {} created scope {}  {}", st.green("✓"), st.bold(scope), st.dim(&format!("https://bit.cloud/{owner}/{name} · {}", if public { "public" } else { "private" })));
    } else {
        println!(" {} scope {scope} already exists", st.dim("·"));
    }
    Ok(())
}

/// `bitx scope update`: bitx-only (legacy changes a bit.cloud scope's settings in the web UI only)
fn scope_update(scope: &str, display_name: Option<String>, description: Option<String>, public: Option<bool>, json: bool) -> Result<()> {
    // through the remote-scopes capability (docs/harmony-2.md): the same bit-core call; a write to bit.cloud only: no
    // workspace lock
    let input = bitx_capabilities::cloud::ScopeUpdateInput { scope: scope.to_string(), display_name, description, public };
    let out = crate::cap_cmd::app()?.get::<bitx_capabilities::cloud::RemoteScopes>()?.update(input, &harmony::Progress::silent())?.core;
    if json {
        println!("{}", serde_json::json!({ "scope": scope, "changed": out.changed, "before": out.before.to_json(), "after": out.after.to_json() }));
        return Ok(());
    }
    let st = crate::pretty::Style::detect();
    if !out.changed {
        println!(" {} scope {scope} already has those settings", st.dim("·"));
        return Ok(());
    }
    let (owner, name) = scope.split_once('.').unwrap_or((scope, scope));
    println!(" {} updated scope {}  {}", st.green("✓"), st.bold(scope), st.dim(&format!("https://bit.cloud/{owner}/{name}")));
    let show = |v: &Option<String>| v.as_deref().map_or("(none)".to_string(), |s| if s.is_empty() { "(none)".to_string() } else { format!("\"{s}\"") });
    let vis = |p: Option<bool>| p.map_or("(unknown)", |p| if p { "public" } else { "private" }).to_string();
    for (label, before, after) in [
        ("display name", show(&out.before.display_name), show(&out.after.display_name)),
        ("description", show(&out.before.description), show(&out.after.description)),
        ("visibility", vis(out.before.public), vis(out.after.public)),
    ] {
        if before != after {
            println!("   {label}: {} → {after}", st.dim(&before));
        }
    }
    Ok(())
}

/// The current lane fetched when .bitmap names one the local scope lacks (legacy importCurrentLaneIfMissing, on
/// the start of every command that loads aspects - not mini-status or doctor). Outside a workspace: nothing.
fn import_current_lane_if_missing() -> Result<()> {
    let Ok(cwd) = std::env::current_dir() else { return Ok(()) };
    // on main (most runs): nothing to check, and nothing parsed to find out
    if bit_core::workspace::Workspace::peek(&cwd).is_none_or(|p| p.lane.is_none()) {
        return Ok(());
    }
    let Ok(ws) = bit_core::workspace::Workspace::find(&cwd) else { return Ok(()) };
    bit_core::lane::import_current_lane_if_missing(&ws, &bit_core::remote::Remote::new())?;
    Ok(())
}

fn bitmap_auto_sync() {
    let Ok(cwd) = std::env::current_dir() else { return };
    let quiet = std::env::args().any(|a| a == "--json" || a == "-j");
    match bit_core::bitmap_sync::reconcile_if_needed(&cwd, &bit_core::remote::Remote::new()) {
        Ok(Some(n)) if n > 0 && !quiet => eprintln!("bitmapAutoSync: synced {n} component(s) to scope HEAD"),
        Ok(_) => {}
        Err(e) => bit_core::progress::log(&format!("bitmapAutoSync: {e:#}")),
    }
}

fn open_scope(explicit: Option<PathBuf>) -> Result<Repository> {
    if let Some(p) = explicit {
        return Repository::open(p);
    }
    let cwd = std::env::current_dir()?;
    // inside a bare scope (a scope directory, no workspace): that scope
    if cwd.join("scope.json").is_file() && bit_core::workspace::Workspace::find(&cwd).is_err() {
        return Repository::open(cwd);
    }
    let ws = bit_core::workspace::Workspace::find(&cwd)?;
    Repository::open(ws.scope_path)
}

/// `bitx cat-version-history <id>` (debug): the component's VersionHistory object, as stored.
fn cat_version_history(repo: &Repository, id: &str) -> Result<()> {
    let (cid, _) = ComponentId::parse(id);
    let hash = bit_core::hash::sha1_hex(format!("{cid}:VersionHistory").as_bytes());
    let obj = repo.load(&hash)?.with_context(|| format!("{cid} has no VersionHistory in this scope"))?;
    println!("{}", bit_core::json::stringify_indent(&obj.json_value()?, 2)?);
    Ok(())
}

fn cat_object(repo: &Repository, hash: &str, raw: bool) -> Result<()> {
    let full = repo.resolve_hash(hash)?.with_context(|| format!("object {hash} not found"))?;
    let obj = repo.load_required(&full)?;
    if raw || !obj.kind.is_json() {
        use std::io::Write;
        std::io::stdout().write_all(&obj.body)?;
        return Ok(());
    }
    println!("{}", bit_core::json::stringify_indent(&obj.json_value()?, 2)?);
    Ok(())
}

fn cat_component(repo: &Repository, id: &str) -> Result<()> {
    let (cid, version) = ComponentId::parse(id);
    let comp = match ModelComponent::load(repo, &cid)? {
        Some(c) => c,
        None => {
            // allow a bare name when the scope is unknown
            let bare = id.split_once('@').filter(|(n, _)| !n.is_empty()).map_or(id, |(n, _)| n);
            let index = repo.read_index()?;
            let item = index.find_component(bare).with_context(|| format!("component {bare} not found"))?;
            ModelComponent::from_raw(&repo.load_required(&item.hash)?)?
        }
    };
    if let Some(v) = version.filter(|v| !v.is_empty()) {
        // `latest` on a lane is the lane's head (legacy getHeadRegardlessOfLane)
        let lane_head = (v == "latest")
            .then(|| bit_core::workspace::Workspace::find(&std::env::current_dir().ok()?).ok())
            .flatten()
            .and_then(|ws| ws.bitmap().ok()?.lane_id())
            .and_then(|l| bit_core::heads::LaneId::parse(&l))
            .and_then(|l| bit_core::heads::Lane::load(repo, &l).ok().flatten())
            .and_then(|l| l.head_of(&bit_core::models::ComponentId::new(comp.value["scope"].as_str().unwrap_or_default(), comp.value["name"].as_str().unwrap_or_default())).cloned());
        let hash = if v == "latest" { lane_head.or_else(|| comp.head()) } else { comp.resolve(&v) };
        let hash = hash.with_context(|| format!("version {v} of {id} not found"))?;
        let ver = bit_core::models::Version::load(repo, &hash)?.with_context(|| format!("Version {hash} is missing"))?;
        println!("{}", bit_core::json::stringify_indent(&ver.value, 2)?);
        return Ok(());
    }
    println!("{}", bit_core::json::stringify_indent(&comp.value, 2)?);
    Ok(())
}

fn verify_scope(path: PathBuf) -> Result<()> {
    let repo = Repository::open(&path)?;
    let start = std::time::Instant::now();
    let r = bit_core::verify::verify_scope(&repo)?;
    println!("objects:               {}", r.total);
    for (t, n) in &r.by_type {
        println!("  {t:<20} {n}");
    }
    println!("json re-encode diffs:  {}", r.json_mismatch.len());
    println!("header size diffs:     {}", r.size_mismatch.len());
    println!("content hash diffs:    {}", r.hash_mismatch.len());
    println!("address diffs:         {}", r.address_mismatch.len());
    println!("errors:                {}", r.errors.len());
    println!("identical compressed:  {} / {}", r.identical_compressed, r.total);
    println!("time:                  {:?}", start.elapsed());
    for (label, list) in [
        ("json", &r.json_mismatch),
        ("size", &r.size_mismatch),
        ("hash", &r.hash_mismatch),
        ("address", &r.address_mismatch),
        ("error", &r.errors),
    ] {
        for item in list.iter().take(5) {
            println!("  {label}: {item}");
        }
    }
    if !r.ok() {
        bail!("scope verification found differences");
    }
    Ok(())
}

/// Before a build, lint or test: the workspace's links to Bit's core aspects that point into a Bit install this
/// machine doesn't have (another tool's, or node_modules from another machine) - its envs would fail to load with
/// "Cannot find package '@teambit/…'" - named, with the fix: `bitx install` replaces them with links into bitx's runtime.
/// Links into bitx's runtime whose directory its layout no longer has (an in-place update, node_modules from another
/// home) are re-pointed at the runtime's own copy first; links into another bitx runtime (an earlier Bit's), or at a
/// version the runtime doesn't have, are named as that.
fn warn_dangling_global_bit_links() -> anyhow::Result<()> {
    let Ok(ws) = std::env::current_dir().and_then(|d| bit_core::workspace::Workspace::find(&d).map_err(std::io::Error::other)) else { return Ok(()) };
    let named = |names: &[String]| -> String {
        let more = if names.len() > 1 { format!(" and {} more", names.len() - 1) } else { String::new() };
        format!("{}{more}", names[0])
    };
    let relink = bit_core::install::heal_runtime_links(&ws.root).unwrap_or_default();
    let current = bit_core::semver::Semver::parse(&bit_core::install::bit_runtime_version());
    for (bit, names) in &relink.other_runtime {
        let earlier = bit_core::semver::Semver::parse(bit).zip(current.clone()).is_some_and(|(v, c)| v < c);
        let which = if earlier { "an earlier" } else { "another" };
        eprintln!("⚠ node_modules links {} to {which} bitx runtime (Bit {bit}): run `{BIT} install` to link them from this one's", named(names));
    }
    if !relink.unresolved.is_empty() {
        eprintln!("⚠ node_modules links {} to a version bitx's runtime doesn't have: run `{BIT} install` to link them again", named(&relink.unresolved));
    }
    let reported: std::collections::HashSet<&String> = relink.other_runtime.values().flatten().chain(&relink.unresolved).collect();
    let gone: Vec<String> = bit_core::env_host::dangling_global_bit_links(&ws.root).into_iter().filter(|n| !reported.contains(n)).collect();
    if !gone.is_empty() {
        eprintln!("⚠ node_modules links {} to a Bit install that isn't on this machine: run `{BIT} install` to link them from bitx's runtime", named(&gone));
    }
    Ok(())
}

/// What `bitx run`'s script reads (it runs in a child process): the app's arguments (`--args`), and whether
/// to open the browser once the app is up (legacy does, unless --no-browser).
fn run_env(no_browser: bool, args: Option<&str>) {
    std::env::set_var("BITX_RUN_OPEN", if no_browser { "0" } else { "1" });
    if let Some(a) = args {
        std::env::set_var("BITX_RUN_ARGS", a);
    }
}

/// A command bitx doesn't define: git's everyday commands (and `bitx git <anything>`) run git, with the same
/// arguments and exit code; anything else is an unknown command - a typo never turns into a git command.
/// On Unix the delegate replaces this process (it keeps the PID, terminal and signals); `BITX_TRACE=1`
/// prints the decision.
fn passthrough(mut args: Vec<OsString>) -> Result<()> {
    let first = args.first().and_then(|a| a.to_str()).unwrap_or_default().to_string();
    if first == "git" {
        args.remove(0);
        return run_tool("git", args);
    }
    // a Bit command bitx doesn't have yet: say so (git would run something else, or fail confusingly)
    // legacy commands bitx has no use for: why, instead of running legacy
    match first.as_str() {
        "capsule" => bail!("bitx doesn't use capsules: compile, build and test run on the workspace's components where they are"),
        "ui-build" => bail!("{BIT} start serves its UI natively, there is nothing to pre-build"),
        "outdated" => bail!("{BIT} update lists the outdated dependencies (pick which to update, or --yes for all)"),
        "preview" => bail!("{BIT} start serves the components' previews natively ({BIT} build writes them for a deploy)"),
        _ => {}
    }
    if BIT_ONLY_COMMANDS.contains(&first.as_str()) {
        bail!("bitx doesn't have \"{first}\" yet");
    }

    // Bit's clone only, from bit.cloud - a git repository is git's to clone (`bitx git clone` reaches git
    // explicitly) - and Bit's remote when the arguments are Bit's (else git's)
    if first == "clone" {
        let name = bit_core::program::name().to_string();
        if crate::clone_cmds::wants_help(&args[1..]) {
            crate::clone_cmds::clone_help(&name);
            return Ok(());
        }
        if !crate::clone_cmds::is_bit_clone(&args[1..]) {
            return Err(crate::clone_cmds::not_a_bit_clone(&name));
        }
        return crate::clone_cmds::clone(args[1..].to_vec());
    }
    if first == "remote" && crate::clone_cmds::is_bit_remote(&args[1..]) {
        return crate::clone_cmds::remote(args[1..].to_vec());
    }
    // legacy `bit fetch --lanes [lane…]`: the lanes' objects (remote refs updated, the workspace unchanged); any
    // other fetch is git's
    if first == "fetch" && args[1..].iter().any(|a| a == "--lanes" || a == "-l") {
        let lanes: Vec<String> = args[1..].iter().filter_map(|a| a.to_str()).filter(|a| !a.starts_with('-')).map(String::from).collect();
        let all_history = args[1..].iter().any(|a| a == "--all-history");
        // no lanes named: every remote-tracked lane, and main
        if lanes.is_empty() {
            return crate::lane_view::fetch_tracked(all_history);
        }
        for l in &lanes {
            crate::lane_view::fetch(Some(l), false)?;
        }
        return Ok(());
    }
    // Bit's apply (Bit Cloud's: files and config into components from JSON) when the arguments are Bit's, else git's
    if first == "apply" && crate::apply_cmd::is_bit_apply(&args[1..]) {
        return crate::apply_cmd::run(args[1..].to_vec());
    }
    if GIT_COMMANDS.contains(&first.as_str()) {
        return run_tool("git", args);
    }
    if let Some(code) = aspect_command(&first, &args[1..])? {
        bit_core::diag::exit(code);
    }
    let mut known: Vec<String> = <Cli as clap::CommandFactory>::command()
        .get_subcommands()
        .filter(|c| !c.is_hide_set())
        .flat_map(|c| std::iter::once(c.get_name().to_string()).chain(c.get_visible_aliases().map(String::from)))
        .collect();
    known.extend(GIT_COMMANDS.iter().map(|s| s.to_string()));
    let hint = known
        .iter()
        .map(|k| (edit_distance(&first, k), k))
        .filter(|(d, k)| *d <= 1.max(first.len() / 3) && *d < k.len())
        .min_by_key(|(d, _)| *d)
        .map(|(_, k)| format!("\n\n  did you mean \"{k}\"?"))
        .unwrap_or_default();
    bail!("unknown command \"{first}\"{hint}\n\n  {BIT} --help lists the commands; {BIT} git <command> runs any git command")
}

/// A command one of the workspace's configured aspects registers on the CLI (legacy: their providers'
/// `cli.register(...)`), run in the env host: what it printed and its output, and its exit code. None outside a
/// workspace, or when no configured aspect registers `name`.
fn aspect_command(name: &str, args: &[OsString]) -> Result<Option<i32>> {
    let Ok(ws) = bit_core::workspace::Workspace::find(&std::env::current_dir()?) else { return Ok(None) };
    let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let Some(run) = bit_core::aspect_runtime::run_command(&ws, name, &args)? else { return Ok(None) };
    for line in &run.logs {
        println!("{line}");
    }
    if !run.output.is_empty() {
        println!("{}", run.output);
    }
    Ok(Some(run.code))
}

/// git's everyday commands bitx doesn't define itself: they run git (the rest of git: `bitx git …`)
const GIT_COMMANDS: &[&str] = &[
    "am", "apply", "archive", "bisect", "branch", "bundle", "cherry-pick", "clean", "clone", "commit",
    "describe", "fetch", "format-patch", "gc", "grep", "ls-files", "mv", "notes", "pull", "push", "range-diff",
    "rebase", "reflog", "remote", "restore", "rev-parse", "rm", "shortlog", "show-branch", "sparse-checkout",
    "submodule", "worktree",
];

/// Levenshtein distance (for "did you mean")
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push((prev[j] + usize::from(ca != *cb)).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// `bitx ripple`'s subcommands (legacy `bit ripple`, teambit.cloud/ripple)
#[derive(Subcommand)]
pub enum RippleCmd {
    /// list recent Ripple CI jobs (filtered by workspace owner by default)
    List {
        /// show jobs from all owners, not just the workspace owner
        #[arg(long)]
        all: bool,
        /// filter by organization (default: detected from workspace defaultScope)
        #[arg(short, long)]
        owner: Option<String>,
        /// filter by scope (e.g. "teambit.cloud")
        #[arg(short, long)]
        scope: Option<String>,
        /// filter by lane ID (e.g. "scope/lane-name")
        #[arg(long)]
        lane: Option<String>,
        /// filter by username
        #[arg(short, long)]
        user: Option<String>,
        /// filter by status (e.g. SUCCESS, FAILURE, RUNNING)
        #[arg(long)]
        status: Option<String>,
        /// max number of jobs to show (default: 20)
        #[arg(short, long)]
        limit: Option<String>,
        /// return the output as JSON
        #[arg(short, long)]
        json: bool,
    },
    /// show job details and component build task summaries (auto-detects current lane, or your last export when on main)
    Log {
        /// the Ripple CI job: its ID, its slug or its bit.cloud URL (optional — auto-detects from current lane, or your last export when on main)
        job_id: Option<String>,
        /// lane ID to find the latest job for (default: detected from .bitmap)
        #[arg(long)]
        lane: Option<String>,
        /// show build tasks for a specific component (full component ID)
        #[arg(short, long)]
        component: Option<String>,
        /// return the output as JSON
        #[arg(short, long)]
        json: bool,
    },
    /// show build errors for a Ripple CI job (auto-detects current lane, or your last export when on main)
    Errors {
        /// the Ripple CI job: its ID, its slug or its bit.cloud URL (optional — auto-detects from current lane, or your last export when on main)
        job_id: Option<String>,
        /// lane ID to find the latest job for (default: detected from .bitmap)
        #[arg(long)]
        lane: Option<String>,
        /// show full build log for failed containers (not just the error summary)
        #[arg(long)]
        full_log: bool,
        /// return the output as JSON
        #[arg(short, long)]
        json: bool,
    },
    /// retry a failed Ripple CI job (auto-detects current lane when no job-id given)
    Retry {
        /// the Ripple CI job to retry: its ID, its slug or its bit.cloud URL (optional — auto-detects from current lane)
        job_id: Option<String>,
        /// lane ID to find the latest job for (default: detected from .bitmap)
        #[arg(long)]
        lane: Option<String>,
        /// return the output as JSON
        #[arg(short, long)]
        json: bool,
    },
    /// stop a running Ripple CI job (auto-detects current lane when no job-id given)
    Stop {
        /// the Ripple CI job to stop: its ID, its slug or its bit.cloud URL (optional — auto-detects from current lane)
        job_id: Option<String>,
        /// lane ID to find the latest job for (default: detected from .bitmap)
        #[arg(long)]
        lane: Option<String>,
        /// return the output as JSON
        #[arg(short, long)]
        json: bool,
    },
    /// start a Ripple CI simulation for a lane to reveal which dependents break (auto-detects current lane)
    ///
    /// a simulation builds the dependents of the lane components against the lane heads on bit.cloud, without
    /// merging or publishing anything. it runs against the lane as it exists on bit.cloud, so export the lane
    /// first. simulations are heavy jobs and are billed as such: run them at review time, not on every change.
    /// dependents are searched in the lane's own scope by default; widen or narrow the search with --scopes,
    /// --owners and --exclude-scopes. follow the job with "bitx ripple log"; once it finishes, "bitx ripple
    /// errors" shows what broke.
    Simulate {
        /// lane ID to simulate, e.g. "scope/lane-name" (default: detected from .bitmap)
        #[arg(long)]
        lane: Option<String>,
        /// comma-separated scopes to search for dependents in (default: the lane scope)
        #[arg(long)]
        scopes: Option<String>,
        /// comma-separated owners (organizations) to search for dependents in
        #[arg(long)]
        owners: Option<String>,
        /// comma-separated scopes to exclude from the dependents search
        #[arg(long, value_name = "SCOPES")]
        exclude_scopes: Option<String>,
        /// return the output as JSON
        #[arg(short, long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum CiCmd {
    /// Ensures the workspace passes CI checks on every commit: status, then each component built and tested
    Verify {
        /// run every build task on every component: no results reused from earlier builds (same as BITX_TASK_CACHE=0)
        #[arg(long)]
        no_cache: bool,
        /// build in the capsules the last build left, as they are (hand edits included): no package store clone, no
        /// relink, no files rewritten, no task cache. Fails when there's no earlier build
        #[arg(long)]
        reuse_capsules: bool,
    },
    /// Exports a feature lane when a pull request is opened or updated (lane from --lane or the git branch)
    Pr {
        /// the snap message (default: the last git commit's message)
        #[arg(short, long)]
        message: Option<String>,
        /// the lane id (default: <defaultScope>/<git branch>)
        #[arg(short, long)]
        lane: Option<String>,
        /// run the env's whole build pipeline in this job before the export, instead of on Ripple CI
        #[arg(short, long)]
        build: bool,
        /// with --build: don't run the components' tests (the env's tester task)
        #[arg(long)]
        skip_tests: bool,
        /// with --build: test failures don't fail the build
        #[arg(long)]
        loose: bool,
        /// with --build: export even when the build fails (the failed components unbuilt)
        #[arg(long)]
        ignore_build_errors: bool,
        /// with --build: build in the capsules the last build left, as they are (hand edits included): no package
        /// store clone, no relink, no files rewritten, no task cache. Fails when there's no earlier build
        #[arg(long, requires = "build")]
        reuse_capsules: bool,
        /// fail on warnings as well as errors
        #[arg(short, long)]
        strict: bool,
        /// run everything but the export
        #[arg(short, long)]
        dry_run: bool,
        /// reuse the remote lane across commits (keeps its history) instead of recreating it
        #[arg(long)]
        keep_lane: bool,
        /// stay on the PR lane afterwards (the workspace is discarded, e.g. an ephemeral CI container)
        #[arg(long)]
        skip_cleanup: bool,
        /// Ripple CI build tasks to skip (comma separated); also `[skip-tasks: …]` in the commit message
        #[arg(long)]
        skip_tasks: Option<String>,
        /// the result as JSON on stdout: status, error, lane, components, dependents, export, git, timings
        #[arg(long)]
        json: bool,
        /// then open the lane's bit.cloud change request, or update it (title and description from the pull request)
        #[arg(long)]
        change_request: bool,
        /// wait for the Ripple CI build of the export, report its result on the pull request, fail when it fails (or, for an
        /// export to bit.cloud, when there is no bit.cloud login to read it: BIT_CLOUD_TOKEN)
        #[arg(long)]
        wait: bool,
        /// how long --wait waits for the build (e.g. 30m, 1h)
        #[arg(long, default_value = "30m", value_parser = crate::ci_cmds::parse_duration)]
        wait_timeout: std::time::Duration,
        /// how often --wait polls the build
        #[arg(long, default_value = "10s", value_parser = crate::ci_cmds::parse_duration, hide = true)]
        wait_interval: std::time::Duration,
        /// also run a Ripple CI simulation of the lane's dependents (a heavy, billed job: opt in)
        #[arg(long)]
        simulate: bool,
        /// the API change that fails the pull request's check run: breaking (the default), review (a type
        /// change TypeScript couldn't judge, or an --impact-repo consumer to review or not checked, too), or never;
        /// a consumer that breaks is breaking; the run itself doesn't fail on it
        #[arg(long, default_value = "breaking", value_parser = crate::ci_cmds::parse_fail_on, value_name = "breaking|review|never")]
        fail_on: crate::ci_cmds::FailOn,
        /// a repository that uses the workspace's packages (a path or a git URL; repeatable): the pull request's
        /// report shows what the API changes do to its code, each use linked to its line (as `bitx impact --repo`)
        #[arg(long, value_name = "PATH|URL")]
        impact_repo: Vec<String>,
        /// create a missing bit.cloud scope the export needs, when you're an admin of its owner (no question asked)
        #[arg(long)]
        create_scopes: bool,
    },
    /// One CI entry point: reads the git event (GitHub Actions) and runs the matching step - a branch push or pull
    /// request updates its lane (and change request), a merge to the default branch releases, a closed pull request
    /// or a deleted branch removes the lane
    Run {
        /// the lane id (default: <defaultScope>/<git branch of the event>)
        #[arg(short, long)]
        lane: Option<String>,
        /// show what the event would do; a lane update snaps but doesn't export
        #[arg(short, long)]
        dry_run: bool,
        /// as --dry-run - nothing reaches bit.cloud, no tag, no release pull request - but a pull request still gets
        /// its comment and check: the impact, and with --build this job's build (a repository trying bitx in CI)
        #[arg(long, conflicts_with = "dry_run")]
        no_export: bool,
        /// the result as JSON on stdout (the run's output on stderr)
        #[arg(long)]
        json: bool,
        /// skip `ci verify` (build and tests) before a lane update
        #[arg(long)]
        no_verify: bool,
        /// don't install the workspace's dependencies first (the pipeline installs them itself)
        #[arg(long)]
        skip_install: bool,
        /// also open, update and close the pull request's change request on bit.cloud (off by default: lanes,
        /// exports and the pull request's comment and check don't need it)
        #[arg(long)]
        change_request: bool,
        /// run the env's whole build pipeline in this job before the export and report it on the pull
        /// request, instead of Ripple CI's build
        #[arg(short, long)]
        build: bool,
        /// with --build: don't run the components' tests (the env's tester task)
        #[arg(long)]
        skip_tests: bool,
        /// with --build: test failures don't fail the build
        #[arg(long)]
        loose: bool,
        /// with --build: export even when the build fails (the failed components unbuilt)
        #[arg(long)]
        ignore_build_errors: bool,

        /// wait for the Ripple CI build of the export, report its result on the pull request, fail when it fails (or, for an
        /// export to bit.cloud, when there is no bit.cloud login to read it: BIT_CLOUD_TOKEN)
        #[arg(long)]
        wait: bool,
        /// how long --wait waits for the build (e.g. 30m, 1h)
        #[arg(long, default_value = "30m", value_parser = crate::ci_cmds::parse_duration)]
        wait_timeout: std::time::Duration,
        /// how often --wait polls the build
        #[arg(long, default_value = "10s", value_parser = crate::ci_cmds::parse_duration, hide = true)]
        wait_interval: std::time::Duration,
        /// also run a Ripple CI simulation of the lane's dependents (a heavy, billed job: opt in)
        #[arg(long)]
        simulate: bool,
        /// the API change that fails the pull request's check run: breaking (the default), review (a type
        /// change TypeScript couldn't judge, or an --impact-repo consumer to review or not checked, too), or never;
        /// a consumer that breaks is breaking; the run itself doesn't fail on it
        #[arg(long, default_value = "breaking", value_parser = crate::ci_cmds::parse_fail_on, value_name = "breaking|review|never")]
        fail_on: crate::ci_cmds::FailOn,
        /// a repository that uses the workspace's packages (a path or a git URL; repeatable): the pull request's
        /// report shows what the API changes do to its code, each use linked to its line (as `bitx impact --repo`)
        #[arg(long, value_name = "PATH|URL")]
        impact_repo: Vec<String>,
        /// create a missing bit.cloud scope the export needs, when you're an admin of its owner (no question asked)
        #[arg(long)]
        create_scopes: bool,
        /// how a merge to the default branch releases: `pr` keeps a release pull request with the next versions
        /// (merging it tags and exports; nothing is pushed to the default branch), `on-merge` tags, exports and
        /// commits the versions back on every merge (legacy's). Default: workspace.jsonc's
        /// `teambit.git/ci.release`, else `on-merge`; `pr` takes a manifest-mode workspace (`bitx ci init --release-mode
        /// pr` writes it into the CI file)
        #[arg(long, value_name = "pr|on-merge", value_parser = crate::ci_cmds::parse_release_mode)]
        release_mode: Option<crate::ci_cmds::ReleaseMode>,
    },
    /// Writes the CI file that installs @cocycles/bitx and runs its ci run step (GitHub Actions, GitLab CI, Azure Pipelines or Bitbucket Pipelines: detected, or a flag), then lists the manual steps - the bit.cloud token is the BIT_CLOUD_TOKEN secret
    Init {
        /// a GitHub Actions workflow (.github/workflows/bit.yml)
        #[arg(long, group = "ci_provider")]
        github: bool,
        /// a GitLab CI pipeline (.gitlab-ci.yml)
        #[arg(long, group = "ci_provider")]
        gitlab: bool,
        /// an Azure Pipelines pipeline (azure-pipelines.yml)
        #[arg(long, group = "ci_provider")]
        azure: bool,
        /// a Bitbucket Pipelines pipeline (bitbucket-pipelines.yml)
        #[arg(long, group = "ci_provider")]
        bitbucket: bool,
        /// replace a bitx block edited by hand; overwrite a bit.yml bitx didn't write
        #[arg(short, long)]
        force: bool,
        /// write nothing: show the file, or the diff against the existing one
        #[arg(short, long)]
        dry_run: bool,
        /// write nothing; exit non-zero when the Bit CI is missing, differs from what init writes, or is duplicated by
        /// another Bit workflow (a block from an older template is reported: it keeps working)
        #[arg(long, conflicts_with_all = ["force", "dry_run", "migrate", "keep_existing"])]
        check: bool,
        /// replace existing Bit CI (bit-tasks workflows, `bit ci` steps) with bitx's block
        #[arg(long, conflicts_with = "keep_existing")]
        migrate: bool,
        /// add bitx's block even though other Bit CI exports too (duplicate exports)
        #[arg(long)]
        keep_existing: bool,
        /// how merges release: `on-merge` (the default) tags, exports and commits the versions back on every merge;
        /// `pr` (manifest mode) keeps a release pull request with the next versions, and merging it releases. Without
        /// it, a CI file bitx wrote keeps its mode
        #[arg(long, value_name = "pr|on-merge", value_parser = crate::ci_cmds::parse_release_mode, conflicts_with = "check")]
        release_mode: Option<crate::ci_cmds::ReleaseMode>,
        /// add the component issues the workspace already has, which would fail every CI run (circular dependencies,
        /// relative imports between components, ...), to workspace.jsonc's `teambit.component/issues` `ignoreIssues`
        /// without asking. Init lists them either way; on a terminal it asks
        #[arg(long, conflicts_with = "check")]
        ignore_existing_issues: bool,
    },
    /// Tags and exports new versions after a pull request is merged, commits .bitmap, archives the PR lane
    Merge {
        /// the tag message (default: the last git commit's message)
        #[arg(short, long)]
        message: Option<String>,
        /// run the env's whole build pipeline in this job before the export, instead of on Ripple CI
        #[arg(short, long)]
        build: bool,
        /// with --build: don't run the components' tests (the env's tester task)
        #[arg(long)]
        skip_tests: bool,
        /// with --build: test failures don't fail the build
        #[arg(long)]
        loose: bool,
        /// with --build: export even when the build fails (the failed components unbuilt)
        #[arg(long)]
        ignore_build_errors: bool,
        /// with --build: run every task on every component, no results reused from earlier builds (same as
        /// BITX_TASK_CACHE=0)
        #[arg(long)]
        no_cache: bool,
        /// with --build: build in the capsules the last build left, as they are (hand edits included): no package
        /// store clone, no relink, no files rewritten, no task cache. Fails when there's no earlier build
        #[arg(long, requires = "build")]
        reuse_capsules: bool,
        /// fail on warnings as well as errors
        #[arg(short, long)]
        strict: bool,
        /// major, premajor, minor, preminor, patch, prepatch or prerelease (default: from the commit message, else patch)
        #[arg(short = 'l', long)]
        increment: Option<String>,
        /// pre-release identifier (e.g. "dev" for 1.0.0-dev.1)
        #[arg(long)]
        prerelease_id: Option<String>,
        /// --increment patch
        #[arg(short, long)]
        patch: bool,
        /// --increment minor
        #[arg(long)]
        minor: bool,
        /// --increment major
        #[arg(long)]
        major: bool,
        /// --increment prerelease, with this identifier
        #[arg(long, num_args = 0..=1, default_missing_value = "")]
        pre_release: Option<String>,
        /// the increment of auto-tagged dependents
        #[arg(long)]
        auto_tag_increment: Option<String>,
        /// increment by this much (default 1)
        #[arg(long, default_value_t = 1)]
        increment_by: u32,
        /// tag even versions the registry has (bitx doesn't publish locally: accepted)
        #[arg(long, hide = true)]
        no_skip_published_versions: bool,
        /// a file of `component-id: version` lines
        #[arg(long)]
        versions_file: Option<String>,
        /// show the git diff before committing
        #[arg(long)]
        verbose: bool,
        /// on a merge conflict during checkout: ours, theirs or manual
        #[arg(short = 'r', long)]
        auto_merge_resolve: Option<String>,
        /// don't merge during checkout, overwrite with the incoming files
        #[arg(long)]
        force_theirs: bool,
        /// the lane to archive after the merge (default: detected from the merged branch)
        #[arg(long)]
        lane_name: Option<String>,
        /// commit, but don't push (CI pushes)
        #[arg(long)]
        skip_push: bool,
        /// no .bitmap commit at all
        #[arg(long)]
        no_bitmap_commit: bool,
        /// the result as JSON on stdout: status, error, components, dependents, export, git, timings
        #[arg(long)]
        json: bool,
        /// create a missing bit.cloud scope the export needs, when you're an admin of its owner (no question asked)
        #[arg(long)]
        create_scopes: bool,
        /// wait for the Ripple CI build of the release's export and fail when it fails (after the .bitmap commit);
        /// without it the run looks once, and a failed build is a warning
        #[arg(long)]
        wait: bool,
        /// how long --wait waits for the build (e.g. 30m, 1h)
        #[arg(long, default_value = "30m", value_parser = crate::ci_cmds::parse_duration)]
        wait_timeout: std::time::Duration,
        /// how often --wait polls the build
        #[arg(long, default_value = "10s", value_parser = crate::ci_cmds::parse_duration, hide = true)]
        wait_interval: std::time::Duration,
    },
    /// Reconciles Bit lanes and the main scope with git branches (pull requests: a git host isn't wired yet)
    Sync {
        /// the lane to reconcile: a name on the defaultScope, or scope/name
        lane: Option<String>,
        /// the lane a git branch mirrors
        #[arg(long)]
        branch: Option<String>,
        /// every mapped lane, then the main scope (what runs with no target)
        #[arg(long)]
        all: bool,
        /// the main scope against the default branch
        #[arg(long)]
        main: bool,
        /// plan only: write nothing to git or the scope
        #[arg(long)]
        dry_run: bool,
        /// scaffold the onboarding files (workflows, the sync config block) and exit
        #[arg(long)]
        init: bool,
    },
}

#[derive(Subcommand)]
pub enum ConfigCmd {
    /// every key and value (secrets masked)
    #[command(alias = "ls")]
    List {
        /// only this origin's configs, as stored: scope, workspace or global
        #[arg(short, long)]
        origin: Option<String>,
        #[arg(short, long)]
        json: bool,
    },
    Get { key: String },
    Set {
        key: String,
        value: String,
        /// save it in the local scope (scope.json)
        #[arg(short, long)]
        local: bool,
        /// save it in the workspace (workspace.jsonc)
        #[arg(short = 't', long)]
        local_track: bool,
    },
    #[command(alias = "delete", alias = "rm")]
    Del {
        key: String,
        /// delete it from this origin (scope, workspace or global), not the first that has it
        #[arg(short, long)]
        origin: Option<String>,
    },
}

/// Bit's commands git doesn't have (and bitx doesn't implement yet): never passed to git.
const BIT_ONLY_COMMANDS: &[&str] = &[
    "aspect", "cloud", "details", "eject-conf",
    "internalize", "local-only", "npmrc",
    "system",
];

fn run_tool(tool: &str, args: Vec<OsString>) -> Result<()> {
    if std::env::var_os("BITX_TRACE").is_some_and(|v| v != "0") {
        let line: Vec<String> = args.iter().map(|a| a.to_string_lossy().to_string()).collect();
        eprintln!("bitx: not native, running: {tool} {}", line.join(" "));
    }
    // (a tool can be a .cmd shim on Windows, which Command doesn't look up by itself)
    let mut cmd = Command::new(bit_core::platform::which(tool).unwrap_or_else(|| tool.into()));
    cmd.args(&args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = cmd.exec();
        return Err(err).with_context(|| format!("running {tool}"));
    }
    #[cfg(not(unix))]
    {
        let status = cmd.status().with_context(|| format!("running {tool}"))?;
        bit_core::diag::exit(status.code().unwrap_or(1));
    }
}
