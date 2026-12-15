//! Drivers shared by the `bitx ci sync` suites (legacy's e2e/harmony/ci-sync-support.ts and the e2e-helper calls it
//! makes). Include it next to the harness:
//!
//! ```ignore
//! mod common;
//! #[path = "common/ci_sync.rs"]
//! mod ci_sync;
//! use ci_sync::*;
//! ```
//!
//! The environment of every case (legacy's PR-less path): a local bare git repository as `origin` (`<root>/origin.git`),
//! a `file://` remote scope (`R`) the workspace's defaultScope points at, and the git-host env (`GIT_HOST_ENV_KEYS`)
//! removed from every process the drivers start. Shell lines (legacy's `runCmd`) run through `/bin/sh -c` with `bit`
//! on PATH as a wrapper around the bitx under test (`BITX_E2E_BIN`), `HOME` the case's home and `CI=1`, so a line
//! like `git add -A && git commit -m "x"` or `bit snap --message "x"` reads as it does in legacy. The case's home has
//! a `.gitconfig` with a git identity (legacy's machines have a global one; bitx's own git commits need it too) and
//! `init.defaultBranch = main`.
//!
//! Add new drivers at the end; don't rewrite the existing ones (other suites rely on them).
#![allow(dead_code)]

use crate::common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The remote scope (legacy's `scopes.remote`): the workspace's defaultScope, a bare scope directory in the case.
pub const R: &str = "sync-remote";

/// env keys that would flip a run out of the PR-less path these suites assert on
pub const GIT_HOST_ENV_KEYS: [&str; 4] = [
    "GITHUB_TOKEN",
    "BIT_GITHUB_TOKEN",
    "GITHUB_REPOSITORY",
    "GITHUB_HEAD_REF",
];

/// Asserting on this warning proves a run really took the PR-less path.
pub const NO_GIT_HOST_WARNING: &str = "no git host provider is configured";

/// Two components with NO dependency between them (a comp1 -> comp2 chain would auto-tag comp2 into every snap of
/// comp1 and make "which side moved which component" ambiguous).
pub fn comp1_src(marker: &str) -> String {
    format!("module.exports = () => 'comp1: {marker}';\n")
}

pub fn comp2_src(marker: &str) -> String {
    format!("module.exports = () => 'comp2: {marker}';\n")
}

/// One process run: stdout and stderr together (`"{stdout}\n{stderr}"`, colors stripped) and the exit code.
#[derive(Debug, Clone)]
pub struct Res {
    pub output: String,
    pub exit_code: i32,
}

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

/// The case's HOME.
pub fn home(h: &Helper) -> PathBuf {
    h.root.join("home")
}

/// `<root>/bin` with `bit` (a wrapper exec-ing the bitx under test, keeping its own argv[0]) and the case's
/// `.gitconfig`. Idempotent.
pub fn prepare_case(h: &Helper) {
    let bin_dir = h.root.join("bin");
    let shim = bin_dir.join("bit");
    if !shim.exists() {
        fs::create_dir_all(&bin_dir).unwrap();
        fs::write(
            &shim,
            format!("#!/bin/sh\nexec \"{}\" \"$@\"\n", shell_path(&bin())),
        )
        .unwrap();
        make_executable(&shim);
    }
    let gitconfig = home(h).join(".gitconfig");
    if !gitconfig.exists() {
        fs::create_dir_all(home(h)).unwrap();
        fs::write(
            &gitconfig,
            "[user]\n\tname = Test User\n\temail = test@example.com\n[init]\n\tdefaultBranch = main\n[advice]\n\tdetachedHead = false\n",
        )
        .unwrap();
    }
}

/// A process with the case's environment: HOME, CI=1, `bit` on PATH, no git-host env, no BITX_DEBUG; `extra` added.
/// (On Windows Git's sh would rewrite arguments that look like POSIX paths - `origin/x:.bitmap` into
/// `origin\x;.bitmap` - for the Windows programs it starts: MSYS2_ARG_CONV_EXCL and MSYS_NO_PATHCONV turn that off.)
fn command(h: &Helper, program: &str, dir: &Path, extra: &[(&str, &str)]) -> Command {
    prepare_case(h);
    let mut c = Command::new(program);
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(h.root.join("bin")).chain(std::env::split_paths(&inherited)),
    )
    .unwrap();
    c.current_dir(dir)
        .env("HOME", home(h))
        .env("USERPROFILE", home(h))
        .env("LOCALAPPDATA", home(h).join("AppData").join("Local"))
        .env("CI", "1")
        .env("PATH", path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("MSYS2_ARG_CONV_EXCL", "*")
        .env("MSYS_NO_PATHCONV", "1")
        .env_remove("BITX_DEBUG");
    for k in GIT_HOST_ENV_KEYS {
        c.env_remove(k);
    }
    // the host's own GitHub Actions context must not leak in (a run that needs it passes it in `extra`)
    for k in [
        "GITHUB_SERVER_URL",
        "GITHUB_API_URL",
        "GITHUB_ACTIONS",
        "GITHUB_REF",
        "GITHUB_REF_NAME",
        "GITHUB_BASE_REF",
        "GITHUB_EVENT_NAME",
        "GITHUB_EVENT_PATH",
    ] {
        c.env_remove(k);
    }
    for k in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
    ] {
        c.env_remove(k);
    }
    // (the suite's machine's npm config and proxies stay out: see common/mod.rs isolate_npm_config)
    for (k, _) in std::env::vars_os() {
        let k = k.to_string_lossy().to_string();
        let l = k.to_lowercase();
        if l.starts_with("npm_config_")
            || l.starts_with("pnpm_config_")
            || [
                "https_proxy",
                "http_proxy",
                "proxy",
                "all_proxy",
                "no_proxy",
                "node_extra_ca_certs",
                "xdg_config_home",
                "prefix",
            ]
            .contains(&l.as_str())
        {
            c.env_remove(&k);
        }
    }
    c.env("NPM_CONFIG_GLOBALCONFIG", home(h).join(".npm-globalconfig"));
    for (k, v) in extra {
        c.env(k, v);
    }
    c
}

/// A shell line in `dir`, whatever its exit code (legacy's `execa.sync(..., { shell: true, reject: false })`).
pub fn sh_try(h: &Helper, dir: &Path, line: &str, env: &[(&str, &str)]) -> Res {
    let out = command(h, &sh_program().to_string_lossy(), dir, env)
        .arg("-c")
        .arg(line)
        .output()
        .unwrap();
    let output = strip_ansi(&format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ));
    Res {
        output,
        exit_code: out.status.code().unwrap_or(-1),
    }
}

/// legacy's `runCmd(line, cwd)`: a shell line that must succeed; its stdout.
pub fn sh_in(h: &Helper, dir: &Path, line: &str) -> String {
    let out = command(h, &sh_program().to_string_lossy(), dir, &[])
        .arg("-c")
        .arg(line)
        .output()
        .unwrap();
    let stdout = strip_ansi(&String::from_utf8_lossy(&out.stdout));
    assert!(
        out.status.success(),
        "`{line}` (in {}) failed ({:?}):\n{stdout}\n{}",
        dir.display(),
        out.status.code(),
        strip_ansi(&String::from_utf8_lossy(&out.stderr))
    );
    stdout
}

/// `sh_in` in the workspace.
pub fn sh(h: &Helper, line: &str) -> String {
    sh_in(h, &h.ws, line)
}

/// Wait for bitx's detached background work (refresh-heads, __complete-fetch) so a copy doesn't race it.
pub fn settle() {
    settle_all();
}

/// legacy's `fs.createNewDirectory()`: a new empty directory in the case.
pub fn new_directory(h: &Helper) -> PathBuf {
    let d = h
        .root
        .join(format!("dir-{}", NEXT_DIR.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir_all(&d).unwrap();
    d
}

/// legacy's `scopeHelper.cloneWorkspace()`: a copy of the workspace directory (its `.git` and `.bit` included) as
/// another workspace of the case.
pub fn clone_workspace(h: &Helper) -> Helper {
    let name = format!("clone-{}", NEXT_DIR.fetch_add(1, Ordering::Relaxed));
    let other = h.another_workspace(&name, R);
    settle();
    fs::remove_dir_all(&other.ws).unwrap();
    let ok = Command::new(posix_tool("cp"))
        .arg("-a")
        .arg(&h.ws)
        .arg(&other.ws)
        .status()
        .unwrap()
        .success();
    assert!(ok, "cp -a {} {}", h.ws.display(), other.ws.display());
    other
}

/// The scope.json of the workspace at `dir` (`.bit/` or `.git/bit/`).
pub fn scope_json_path(dir: &Path) -> PathBuf {
    for p in [
        dir.join(".bit").join("scope.json"),
        dir.join(".git").join("bit").join("scope.json"),
    ] {
        if p.is_file() {
            return p;
        }
    }
    panic!("no local scope (scope.json) under {}", dir.display());
}

/// legacy's `scopeHelper.addRemoteScope(remotePath, cwd)`: the remote scope `R` (at `<root>/R`) as a `file://` remote
/// of the workspace at `dir`, wherever its local scope lives.
pub fn add_remote_scope(h: &Helper, dir: &Path) {
    let p = scope_json_path(dir);
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][R] = Value::String(format!("file://{}", h.root.join(R).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

/// A JSONC text without its comments and trailing commas, parsed.
pub fn parse_jsonc(text: &str) -> Value {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_str = false;
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 1;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else {
            out.push(c);
            i += 1;
        }
    }
    // trailing commas
    let mut cleaned = String::with_capacity(out.len());
    let oc: Vec<char> = out.chars().collect();
    let mut in_str = false;
    for (j, &c) in oc.iter().enumerate() {
        if in_str {
            cleaned.push(c);
            if c == '"' && (j == 0 || oc[j - 1] != '\\') {
                in_str = false;
            }
            continue;
        }
        if c == '"' {
            in_str = true;
        }
        if c == ',' {
            let next = oc[j + 1..].iter().find(|ch| !ch.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        cleaned.push(c);
    }
    serde_json::from_str(&cleaned).unwrap_or_else(|e| panic!("invalid JSONC: {e}\n{cleaned}"))
}

/// legacy's `workspaceJsonc.read(dir)`.
pub fn read_workspace_jsonc(dir: &Path) -> Value {
    parse_jsonc(&fs::read_to_string(dir.join("workspace.jsonc")).unwrap())
}

/// legacy's `workspaceJsonc.addKeyVal(key, val, dir)`: sets a top-level key of workspace.jsonc. A new key is inserted
/// right after the root `{` (the comments kept); an existing one rewrites the file as plain JSON.
pub fn workspace_jsonc_add_key_val(dir: &Path, key: &str, val: &Value) {
    let p = dir.join("workspace.jsonc");
    let text = fs::read_to_string(&p).unwrap();
    let mut parsed = read_workspace_jsonc(dir);
    if parsed.get(key).is_some() {
        parsed[key] = val.clone();
        fs::write(&p, serde_json::to_string_pretty(&parsed).unwrap()).unwrap();
        return;
    }
    // the root `{`: the first one outside comments
    let b = text.as_bytes();
    let mut i = 0;
    let open = loop {
        assert!(i < b.len(), "no root object in {}", p.display());
        if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
        } else if b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i] == b'{' {
            break i;
        } else {
            i += 1;
        }
    };
    let entry = format!(
        "\n  {}: {},",
        serde_json::to_string(key).unwrap(),
        serde_json::to_string(val).unwrap()
    );
    let updated = format!("{}{}{}", &text[..=open], entry, &text[open + 1..]);
    fs::write(&p, updated).unwrap();
}

/// `bit lane list --json` in `dir`, parsed (legacy's `listLanesParsed`).
pub fn list_lanes_parsed(h: &Helper, dir: &Path) -> Value {
    let out = sh_in(h, dir, "bit lane list --json");
    let start = out.find(['[', '{']).unwrap_or(0);
    serde_json::from_str(&out[start..])
        .unwrap_or_else(|e| panic!("bit lane list --json: {e}\n{out}"))
}

/// `bit lane list --remote R --json`, parsed (legacy's `listRemoteLanesParsed`).
pub fn list_remote_lanes_parsed(h: &Helper) -> Value {
    let out = sh(h, &format!("bit lane list --remote {R} --json"));
    let start = out.find(['[', '{']).unwrap_or(0);
    serde_json::from_str(&out[start..])
        .unwrap_or_else(|e| panic!("bit lane list --remote --json: {e}\n{out}"))
}

/// legacy's `removeRemoteLane(lane, options)`: `bit lane remove R/<lane> <options> --remote --silent`.
pub fn remove_remote_lane(h: &Helper, lane: &str, options: &str) -> String {
    sh(
        h,
        &format!("bit lane remove {R}/{lane} {options} --remote --silent"),
    )
}

/// One case of the ci-sync suites (legacy's `syncE2eHelpers`): its first workspace (`h`), the default branch the
/// initial commit was pushed to and the bare `origin` repository.
pub struct SyncCase {
    pub h: Helper,
    pub default_branch: String,
    pub bare_repo_path: PathBuf,
}

impl SyncCase {
    /// A case with a workspace whose defaultScope is the remote scope `R` (legacy's `setWorkspaceWithRemoteScope`),
    /// and nothing else: no git repository, no components.
    pub fn bare_case() -> Self {
        let h = Helper::with_remote(R);
        prepare_case(&h);
        SyncCase {
            h,
            default_branch: String::new(),
            bare_repo_path: PathBuf::new(),
        }
    }

    /// legacy's `setupSyncWorkspace(sync)`: the workspace with the remote scope, a git repository with a bare
    /// `origin`, the sync config when given (`None`: no config block at all), comp1 and comp2 tagged and exported,
    /// committed and pushed to the default branch.
    pub fn setup(sync: Option<Value>) -> Self {
        let mut c = Self::bare_case();
        c.bare_repo_path = c.setup_git_remote();
        if let Some(sync) = sync {
            c.set_sync_config(sync);
        }
        c.default_branch = c.setup_components_and_initial_commit();
        c
    }

    /// `git init --bare <root>/origin.git`; `git init` in the workspace (with a local test user, as legacy's
    /// `initNewGitRepo(true)`), `origin` pointing at the bare repository.
    pub fn setup_git_remote(&self) -> PathBuf {
        let bare = self.h.root.join("origin.git");
        sh(&self.h, &format!("git init --bare {}", shell_path(&bare)));
        sh(&self.h, "git init");
        sh(&self.h, "git config --local user.name \"Test User\"");
        sh(&self.h, "git config --local user.email test@example.com");
        sh(
            &self.h,
            &format!("git remote add origin {}", shell_path(&bare)),
        );
        bare
    }

    pub fn setup_components_and_initial_commit(&self) -> String {
        self.h.write("comp1/index.js", &comp1_src("initial"));
        self.h.write("comp2/index.js", &comp2_src("initial"));
        sh(&self.h, "bit add comp1");
        sh(&self.h, "bit add comp2");
        sh(&self.h, "bit tag");
        sh(&self.h, "bit export");
        self.h.write(".gitignore", "node_modules/\n.bit/\n");
        sh(&self.h, "git add .");
        sh(&self.h, "git commit -m \"initial commit\"");
        let current = sh(&self.h, "git branch --show-current").trim().to_string();
        sh(&self.h, &format!("git push -u origin {current}"));
        current
    }

    /// The reconciler's config: `"teambit.git/ci": { "sync": <sync> }` in workspace.jsonc.
    pub fn set_sync_config(&self, sync: Value) {
        workspace_jsonc_add_key_val(&self.h.ws, "teambit.git/ci", &json!({ "sync": sync }));
    }

    /// A shell line in the workspace that must succeed (legacy's `runCmd`); its stdout.
    pub fn sh(&self, line: &str) -> String {
        sh(&self.h, line)
    }

    /// A shell line in `dir` that must succeed; its stdout.
    pub fn sh_in(&self, dir: &Path, line: &str) -> String {
        sh_in(&self.h, dir, line)
    }

    /// legacy's `cloneWorkspace()`.
    pub fn clone_workspace(&self) -> Helper {
        clone_workspace(&self.h)
    }

    /// A "developer on bit.cloud": a workspace clone that creates `lane` (`bit lane create <lane> <lane_args>`), snaps
    /// `files` onto it and exports. Returns the clone (the handle `lane_side_edit` / `lane_tip_file` take).
    pub fn create_lane_with_snap(
        &self,
        lane: &str,
        files: &[(&str, &str)],
        message: &str,
        lane_args: &str,
    ) -> Helper {
        let dev = self.clone_workspace();
        sh_in(
            &self.h,
            &dev.ws,
            format!("bit lane create {lane} {lane_args}").trim(),
        );
        for (p, content) in files {
            dev.write(p, content);
        }
        sh_in(
            &self.h,
            &dev.ws,
            &format!("bit snap --message \"{message}\""),
        );
        sh_in(&self.h, &dev.ws, "bit export");
        dev
    }

    /// legacy's `runBit(cmd, cwd, env)`: a line (`bit …` runs the bitx under test) capturing the output and the exit
    /// code; `bit ci sync` reports halts by exiting non-zero with the summary on stderr. `cwd`: default the workspace.
    pub fn run_bit(&self, line: &str, cwd: Option<&Path>, env: &[(&str, &str)]) -> Res {
        sh_try(&self.h, cwd.unwrap_or(&self.h.ws), line, env)
    }

    pub fn git_fetch(&self) {
        self.sh("git fetch origin --prune");
    }

    /// `bit ci sync <args>`, then the fetch every branch assertion needs to see the pushed refs.
    pub fn sync_run(&self, args: &str) -> Res {
        let res = self.run_bit(&format!("bit ci sync {args}"), None, &[]);
        self.git_fetch();
        res
    }

    /// A sync run that is fixture setup rather than an assertion target: it must succeed.
    pub fn seed_sync(&self, args: &str) {
        let res = self.sync_run(args);
        assert!(
            res.exit_code == 0,
            "setup run \"bit ci sync {args}\" failed:\n{}",
            res.output
        );
    }

    pub fn remote_branch_exists(&self, branch: &str) -> bool {
        !self
            .sh(&format!("git ls-remote --heads origin {branch}"))
            .trim()
            .is_empty()
    }

    pub fn remote_refs(&self) -> String {
        self.sh("git ls-remote origin").trim().to_string()
    }

    pub fn branch_tip_sha(&self, branch: &str) -> String {
        self.sh(&format!("git rev-parse origin/{branch}"))
            .trim()
            .to_string()
    }

    pub fn branch_tip_message(&self, branch: &str) -> String {
        self.sh(&format!("git log origin/{branch} -1 --format=%B"))
    }

    /// The `Bit-Lane-Head:` trailer of the branch tip's message.
    pub fn lane_head_trailer(&self, branch: &str) -> Option<String> {
        self.branch_tip_message(branch)
            .lines()
            .find_map(|l| {
                l.strip_prefix("Bit-Lane-Head:")
                    .map(|v| v.trim().split_whitespace().next().unwrap_or("").to_string())
            })
            .filter(|v| !v.is_empty())
    }

    /// File content as committed on the remote branch (not as it sits in the working tree).
    pub fn file_on_branch(&self, branch: &str, file: &str) -> String {
        self.sh(&format!("git show origin/{branch}:{file}"))
    }

    /// The paths on the remote branch's tree whose name contains `needle` (path-agnostic: bit picks a materialized
    /// component's directory from `defaultDirectory`).
    pub fn branch_paths_matching(&self, branch: &str, needle: &str) -> Vec<String> {
        self.sh(&format!("git ls-tree -r --name-only origin/{branch}"))
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && l.contains(needle))
            .collect()
    }

    /// Content fingerprint of the remote lane (its per-component heads), independent of the lane's hash; `LANE-MISSING`
    /// when the remote has no such lane.
    pub fn remote_lane_fingerprint(&self, lane_name: &str) -> String {
        let parsed = list_remote_lanes_parsed(&self.h);
        let lanes = parsed
            .get("lanes")
            .and_then(|l| l.as_array())
            .cloned()
            .unwrap_or_default();
        lanes
            .iter()
            .find(|l| l["id"]["name"].as_str().or(l["name"].as_str()) == Some(lane_name))
            .map(|l| l["components"].to_string())
            .unwrap_or_else(|| "LANE-MISSING".to_string())
    }

    /// Read the lane's own content (not the branch's mirror of it) via a developer workspace. legacy runs
    /// `bit fetch --lanes` first: bitx has no `fetch` command (an unknown command goes to git), `lane fetch` (the
    /// current lane's objects and heads) stands in; `checkout head` fetches the remote anyway.
    pub fn lane_tip_file(&self, dev: &Helper, file: &str) -> String {
        sh_in(&self.h, &dev.ws, "bit lane fetch");
        sh_in(&self.h, &dev.ws, "bit checkout head -x");
        dev.read(file)
    }

    /// Move the lane forward from a developer workspace: edit a file, snap, export.
    pub fn lane_side_edit(&self, dev: &Helper, file: &str, content: &str, message: &str) {
        sh_in(&self.h, &dev.ws, "bit lane fetch");
        sh_in(&self.h, &dev.ws, "bit checkout head -x");
        dev.write(file, content);
        sh_in(
            &self.h,
            &dev.ws,
            &format!("bit snap --message \"{message}\""),
        );
        sh_in(&self.h, &dev.ws, "bit export");
    }

    /// Commit onto the branch and push, then return the checkout to the default branch (where a fresh CI clone would
    /// start). Returns the pushed sha.
    pub fn branch_side_commit(
        &self,
        branch: &str,
        default_branch: &str,
        file: &str,
        content: &str,
        message: &str,
    ) -> String {
        self.git_fetch();
        self.sh(&format!("git checkout -f -B {branch} origin/{branch}"));
        self.h.write(file, content);
        self.sh("git add -A");
        self.sh(&format!("git commit -m \"{message}\""));
        self.sh(&format!("git push origin {branch}"));
        let sha = self.sh("git rev-parse HEAD").trim().to_string();
        self.sh(&format!("git checkout -f {default_branch}"));
        sha
    }

    /// Make the local scope cold (an ephemeral runner's state): both scope locations removed, `bit init`, the remote
    /// re-registered (it lives in the scope).
    pub fn make_local_scope_cold(&self) {
        // bitx's background work (refresh-heads) may still be writing into the scope: wait, and retry the removal
        settle();
        for dir in [self.h.ws.join(".bit"), self.h.ws.join(".git").join("bit")] {
            for _ in 0..50 {
                if !dir.exists() || fs::remove_dir_all(&dir).is_ok() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(
                !dir.exists(),
                "could not remove the local scope at {}",
                dir.display()
            );
        }
        self.sh("bit init");
        add_remote_scope(&self.h, &self.h.ws);
    }

    /// How many objects the local scope holds (the measurable form of "cold").
    pub fn scope_object_count(&self) -> usize {
        let root = [
            self.h.ws.join(".bit").join("objects"),
            self.h.ws.join(".git").join("bit").join("objects"),
        ]
        .into_iter()
        .find(|d| d.exists());
        fn walk(d: &Path) -> usize {
            fs::read_dir(d)
                .map(|it| {
                    it.flatten()
                        .map(|e| {
                            if e.path().is_dir() {
                                walk(&e.path())
                            } else {
                                1
                            }
                        })
                        .sum()
                })
                .unwrap_or(0)
        }
        root.map(|r| walk(&r)).unwrap_or(0)
    }

    /// `git branch --show-current` in the workspace.
    pub fn current_git_branch(&self) -> String {
        self.sh("git branch --show-current").trim().to_string()
    }
}

/// An armed `pre-push` hook in the workspace's repository (legacy's `armPrePushHook`); dropping it disarms: the hook is
/// removed and the prior `core.hooksPath` restored.
pub struct PrePushHook<'a> {
    h: &'a Helper,
    prior_hooks_path: Option<String>,
}

pub fn arm_pre_push_hook<'a>(h: &'a Helper, script: &str) -> PrePushHook<'a> {
    let prior = sh_try(h, &h.ws, "git config --local --get core.hooksPath", &[]);
    let prior_hooks_path = if prior.exit_code == 0 {
        Some(prior.output.trim().to_string()).filter(|s| !s.is_empty())
    } else {
        None
    };
    sh(h, "git config core.hooksPath .git/hooks");
    let hook = h.ws.join(".git").join("hooks").join("pre-push");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, format!("#!/bin/sh\n{script}\nexit 0\n")).unwrap();
    make_executable(&hook);
    PrePushHook {
        h,
        prior_hooks_path,
    }
}

impl Drop for PrePushHook<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.h.ws.join(".git").join("hooks").join("pre-push"));
        let line = match &self.prior_hooks_path {
            Some(p) => format!("git config core.hooksPath \"{p}\""),
            None => "git config --unset core.hooksPath".to_string(),
        };
        let _ = sh_try(self.h, &self.h.ws, &line, &[]);
    }
}
