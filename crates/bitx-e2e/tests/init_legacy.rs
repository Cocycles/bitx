//! `bit init`: Bit's e2e scenarios of `e2e/commands/init.e2e.ts` (describe 'run bit init'), rewritten to assert on
//! behavior (files created, their content, exit codes, `status --json`) rather than console wording. Legacy-style
//! workspaces map to bitx's `.bitmap` mode (`init --bitmap`, or an existing `.bitmap`).
//!
//! 'interactive mode' > 'should run interactive mode by default in git repository' (a TTY prompt) is in
//! init_agents_legacy.rs, which runs init on a pseudo-terminal.

use crate::common;

use common::*;
use std::fs;
use std::path::Path;
use std::process::Command;

// ---------------------------------------------------------------------------------------------------------------
// helpers

/// `scopeHelper.cleanWorkspace()`: a case whose workspace directory is empty (no `init` run). The harness's private
/// HOME and directory layout are kept; what `Helper::new()`'s `init` wrote into the workspace is removed.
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

/// `scopeHelper.reInitWorkspace()`: an initialized `.bitmap` workspace.
fn reinit() -> Helper {
    Helper::new()
}

/// `git.initNewGitRepo()`.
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

/// `npm.initNpm()`: the package.json `npm init -y` writes (2-space indent, trailing newline).
fn npm_init(h: &Helper) {
    let name = h.ws.file_name().unwrap().to_string_lossy().to_string();
    let pkg = json!({
        "name": name,
        "version": "1.0.0",
        "description": "",
        "main": "index.js",
        "scripts": { "test": "echo \"Error: no test specified\" && exit 1" },
        "keywords": [],
        "author": "",
        "license": "ISC"
    });
    h.write(
        "package.json",
        &format!("{}\n", serde_json::to_string_pretty(&pkg).unwrap()),
    );
}

/// `bitMap.createHarmony()`: a `.bitmap` with `bar/foo` (its files don't exist).
fn create_harmony_bitmap(h: &Helper) {
    let bitmap = json!({
        "version": "0.11.1-testing",
        "bar/foo": { "scope": "", "version": "", "defaultScope": "my-scope", "mainFile": "bar/foo.js", "rootDir": "bar" }
    });
    h.write(".bitmap", &serde_json::to_string_pretty(&bitmap).unwrap());
}

/// The indentation of the first indented line (`detect-indent`'s amount, for these files).
fn indent(s: &str) -> usize {
    s.lines()
        .find(|l| l.starts_with(' '))
        .map_or(0, |l| l.len() - l.trim_start_matches(' ').len())
}

fn package_json(h: &Helper) -> Value {
    serde_json::from_str(&h.read("package.json")).unwrap()
}

/// `workspace.jsonc` parsed (comments stripped).
fn workspace_jsonc(h: &Helper) -> Value {
    let s = h.read("workspace.jsonc");
    let mut out = String::new();
    let (mut in_str, mut esc) = (false, false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            c => out.push(c),
        }
    }
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("workspace.jsonc: {e}\n{s}"))
}

/// `fs.getConsumerFiles('*', true)` filtered of the bitmap/workspace-config histories: every workspace file.
fn consumer_files(h: &Helper) -> Vec<String> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, base, out);
            } else {
                out.push(p.strip_prefix(base).unwrap().to_string_lossy().to_string());
            }
        }
    }
    let mut out = Vec::new();
    walk(&h.ws, &h.ws, &mut out);
    out.retain(|f| !f.contains("bitmap-history") && !f.contains("workspace-config-history"));
    out.sort();
    out
}

const EXTERNAL_PM_POSTINSTALL_SCRIPT: &str = "bit link && bit compile && bit ws-config write";

// ---------------------------------------------------------------------------------------------------------------
// running bit init with path

/// 'running bit init with path' > 'should init Bit at that path'
#[test]
fn init_with_path_inits_bit_at_that_path() {
    let h = bare();
    h.bit("init my-dir --bitmap");
    assert!(h.path("my-dir/workspace.jsonc").is_file());
}

// ---------------------------------------------------------------------------------------------------------------
// automatic bit init when .bit.map.json already exists

/// 'automatic bit init when .bit.map.json already exists' > 'should not tell you there is already a scope when
/// running "bit init"': re-running init in a workspace succeeds (legacy: "successfully re-initialized").
#[test]
fn reinit_in_existing_workspace_succeeds() {
    let h = reinit();
    h.bit("init");
    assert!(h.path("workspace.jsonc").is_file());
    assert!(h.path(".bitmap").is_file());
}

/// 'automatic bit init when .bit.map.json already exists' > 'bitmap should contain version'
#[test]
fn bitmap_contains_schema_version() {
    let h = reinit();
    assert_eq!(h.bitmap()["$schema-version"], "17.0.0");
}

// ---------------------------------------------------------------------------------------------------------------
// init .bit

/// 'init .bit' > 'when .git exists and bit already initialized with .bit' > 'should not create bit inside .git'
#[test]
fn existing_dot_bit_then_git_init_does_not_create_bit_inside_git() {
    let h = reinit();
    git_init(&h);
    h.bit("init");
    assert!(!h.path(".git/bit").exists());
    assert!(h.path(".bit").is_dir());
}

// ---------------------------------------------------------------------------------------------------------------
// git integration

/// 'git integration' > 'when .git exists' > 'should nest the bit folder inside .git by default'
#[test]
fn git_exists_nests_bit_folder_inside_git() {
    let h = bare();
    git_init(&h);
    h.bit("init --bitmap");
    assert!(h.path(".git/bit").is_dir());
    assert!(!h.path(".bit").exists());
}

/// 'git integration' > 'when .git exists' > 'should not nest the bit folder inside .git if --standalone provided'
#[test]
fn git_exists_standalone_does_not_nest_bit_inside_git() {
    let h = bare();
    git_init(&h);
    h.bit("init --bitmap --standalone");
    assert!(h.path(".bit").is_dir());
    assert!(!h.path(".git/bit").exists());
}

// ---------------------------------------------------------------------------------------------------------------
// when scope.json is missing

/// 'when scope.json is missing' > 'running bit init' > 'should show a success message', 'should recreate scope.json
/// file'
#[test]
fn scope_json_missing_init_recreates_it() {
    let h = reinit();
    h.remove(".bit/scope.json");
    h.bit("init");
    assert!(h.path(".bit/scope.json").is_file());
}

// ---------------------------------------------------------------------------------------------------------------
// bit init --reset

/// 'bit init --reset' > 'when bitMap file is invalid' > 'bit status should throw an exception InvalidBitMap'
#[test]
fn invalid_bitmap_status_fails() {
    let h = reinit();
    h.write(".bitmap", "this is an invalid json");
    let out = h.fails("status");
    assert!(
        out.contains(".bitmap"),
        "the error names the .bitmap file: {out}"
    );
}

/// 'bit init --reset' > 'when bitMap file is invalid' > 'should create a new bitMap file'
#[test]
fn invalid_bitmap_init_reset_creates_new_bitmap() {
    let h = reinit();
    h.write(".bitmap", "this is an invalid json");
    h.bit("init --reset");
    assert!(h.bitmap().get("$schema-version").is_some());
}

/// 'bit init --reset' > 'when workspace.jsonc file is invalid' > 'bit status should throw a descriptive error'
#[test]
fn invalid_workspace_jsonc_status_fails() {
    let h = reinit();
    h.write("workspace.jsonc", "\"corrupted");
    let out = h.fails("status");
    assert!(
        out.contains("workspace.jsonc"),
        "the error names workspace.jsonc: {out}"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// an existing environment with model and with modified bitMap

/// bar/foo added and tagged: the `.bitmap` and the workspace files at that point.
fn tagged_env() -> (Helper, Value, Vec<String>) {
    let h = reinit();
    h.bar_foo();
    h.bit("tag");
    let bitmap = h.bitmap();
    let files = consumer_files(&h);
    (h, bitmap, files)
}

/// 'an existing environment with model and with modified bitMap' > 'bit init' > 'should not change BitMap file',
/// 'should not change .bit directory'
#[test]
fn existing_env_init_keeps_bitmap_and_scope() {
    let (h, bitmap, files) = tagged_env();
    h.bit("init");
    let current = h.bitmap();
    assert_eq!(current, bitmap);
    assert!(current.get("bar/foo").is_some());
    assert_eq!(consumer_files(&h), files);
}

/// 'an existing environment with model and with modified bitMap' > 'bit init --reset' > 'should not change BitMap
/// file', 'should not change .bit directory'
#[test]
fn existing_env_init_reset_keeps_bitmap_and_scope() {
    let (h, bitmap, files) = tagged_env();
    h.bit("init --reset");
    let current = h.bitmap();
    assert_eq!(current, bitmap);
    assert!(current.get("bar/foo").is_some());
    assert_eq!(consumer_files(&h), files);
}

/// 'an existing environment with model and with modified bitMap' > 'bit init --reset-hard' > 'should recreate the
/// BitMap file', 'should recreate .bit directory', '.bit/objects directory should be empty', 'should not delete the
/// user files', 'bit status should show nothing-to-tag'
#[test]
fn existing_env_init_reset_hard_recreates_bitmap_and_scope() {
    let (h, bitmap, files) = tagged_env();
    h.bit("init --reset-hard");
    let current = h.bitmap();
    assert_ne!(current, bitmap);
    assert!(current.get("bar/foo").is_none());
    assert_ne!(consumer_files(&h), files);
    let objects = h.path(".bit/objects");
    assert!(objects.is_dir());
    assert_eq!(
        fs::read_dir(&objects).unwrap().count(),
        0,
        ".bit/objects is not empty"
    );
    assert!(h.path("bar/foo.js").is_file());
    let status = h.status();
    for key in [
        "newComponents",
        "modifiedComponents",
        "stagedComponents",
        "componentsWithIssues",
        "invalidComponents",
    ] {
        assert_eq!(
            status[key].as_array().map_or(0, Vec::len),
            0,
            "{key} not empty: {status}"
        );
    }
}

// ---------------------------------------------------------------------------------------------------------------
// --no-package-json

/// legacy's `bit init --no-package-json` (what its e2e workspaces are made with): a .bitmap workspace without the root
/// package.json, which plain `init` writes. A hidden flag: accepted, not listed in --help.
#[test]
fn no_package_json() {
    let h = bare();
    h.bit("init --no-package-json");
    assert!(h.path(".bitmap").exists());
    assert!(h.path("workspace.jsonc").exists());
    assert!(!h.path("package.json").exists());

    let plain = bare();
    plain.bit("init");
    assert_eq!(package_json(&plain)["type"], "module");

    assert!(!h.bit("init --help").contains("no-package-json"));
}

// ---------------------------------------------------------------------------------------------------------------
// when a project has package.json file

/// 'when a project has package.json file' > 'without --standalone flag' > 'should preserve the default npm
/// indentation of 2', 'should preserve the new line at the end of json as it was created by npm'
#[test]
fn package_json_keeps_npm_indent_and_trailing_newline() {
    let h = bare();
    npm_init(&h);
    h.bit("init --bitmap");
    let pkg = h.read("package.json");
    assert_eq!(indent(&pkg), 2, "{pkg}");
    assert!(pkg.ends_with('\n'), "{pkg:?}");
}

/// 'when a project has package.json file' > 'with --standalone flag' > 'should not write the "bit" prop into the
/// package.json file', 'should create workspace.jsonc file'
#[test]
fn package_json_standalone_no_bit_prop_and_workspace_jsonc() {
    let h = bare();
    npm_init(&h);
    h.bit("init --bitmap --standalone");
    assert!(package_json(&h).get("bit").is_none());
    assert!(h.path("workspace.jsonc").is_file());
}

/// 'when a project has package.json file' > 'with an indentation of 4' > 'should preserve the original indentation
/// and keep it as 4'
#[test]
fn package_json_keeps_indent_of_4() {
    let h = bare();
    npm_init(&h);
    // `fs.writeJSONSync(…, { spaces: 4 })`: the same JSON, re-indented from 2 to 4 spaces
    let pretty = serde_json::to_string_pretty(&package_json(&h)).unwrap();
    let four: Vec<String> = pretty
        .lines()
        .map(|l| {
            let n = l.len() - l.trim_start_matches(' ').len();
            format!("{}{}", " ".repeat(n * 2), l.trim_start_matches(' '))
        })
        .collect();
    h.write("package.json", &format!("{}\n", four.join("\n")));
    h.bit("init --bitmap");
    let pkg = h.read("package.json");
    assert_eq!(indent(&pkg), 4, "{pkg}");
}

// ---------------------------------------------------------------------------------------------------------------
// when there is .bitmap, bit.json but not .bit dir

/// 'when there is .bitmap, bit.json but not .bit dir' > 'when .bit located directly on workspace root' > 'bit ls (or
/// any other command) should not throw an error and should rebuild .bit dir'
#[test]
fn missing_dot_bit_any_command_rebuilds_it() {
    let h = reinit();
    create_harmony_bitmap(&h);
    h.remove(".bit");
    h.bit("list");
    assert!(h.path(".bit").is_dir());
}

/// 'when there is .bitmap, bit.json but not .bit dir' > 'when bit located on .git' > 'bit ls (or any other command)
/// should not throw an error and should rebuild .bit dir'
#[test]
fn missing_git_bit_any_command_rebuilds_it() {
    let h = bare();
    git_init(&h);
    h.bit("init --bitmap");
    create_harmony_bitmap(&h);
    h.remove(".git/bit");
    h.bit("list");
    assert!(h.path(".git/bit").is_dir());
}

// ---------------------------------------------------------------------------------------------------------------
// external package manager mode

/// 'external package manager mode' > 'bit init --external-package-manager' > 'should set externalPackageManager to
/// true in dependency-resolver config', 'should set rootComponent to false in dependency-resolver config', 'should
/// set enableWorkspaceConfigWrite and useDefaultDirectory to true', 'should create package.json with type module',
/// 'should create package.json with postinstall script'
#[test]
fn external_pm_init_writes_config_and_package_json() {
    let h = bare();
    h.bit("init --bitmap --external-package-manager");
    let ws = workspace_jsonc(&h);
    let dr = &ws["teambit.dependencies/dependency-resolver"];
    assert_eq!(dr["externalPackageManager"], true);
    assert_eq!(dr["rootComponent"], false);
    let cf = &ws["teambit.workspace/workspace-config-files"];
    assert_eq!(cf["enableWorkspaceConfigWrite"], true);
    assert_eq!(cf["useDefaultDirectory"], true);
    let pkg = package_json(&h);
    assert_eq!(pkg["type"], "module");
    assert_eq!(
        pkg["scripts"]["postinstall"],
        EXTERNAL_PM_POSTINSTALL_SCRIPT
    );
}

/// bitx: without a terminal, an install in external package manager mode never waits for an answer - a stdin left
/// open with nothing on it (an agent's, a CI step's) used to hold it forever
#[test]
fn external_pm_install_without_a_terminal_never_waits() {
    let h = bare();
    h.bit("init --bitmap --external-package-manager");
    let mut child = Command::new(bin())
        .arg("install")
        .current_dir(&h.ws)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // (stdin kept open, nothing written)
    let _stdin = child.stdin.take();
    let started = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > std::time::Duration::from_secs(60) {
            let _ = child.kill();
            panic!("install waited on stdin");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        err.contains("externalPackageManager") && err.contains("install"),
        "{err}"
    );
    assert_eq!(
        workspace_jsonc(&h)["teambit.dependencies/dependency-resolver"]["externalPackageManager"],
        true
    );
}

/// `bit install` with `answer` piped to its prompt (`echo <answer> | bitx install`), written to its stdin directly: no
/// shell, which on Windows can't run the binary's `\\?\` path
fn install_answering(h: &Helper, answer: &str) -> std::process::Output {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(bin())
        .arg("install")
        .current_dir(&h.ws)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // (a bitx that exits before reading it closes the pipe: the write may fail, as echo's would)
    let _ = writeln!(child.stdin.take().unwrap(), "{answer}");
    child.wait_with_output().unwrap()
}

/// 'external package manager mode' > 'bit install in external package manager mode' > 'should throw error when
/// answering no to prompt'
#[test]
fn external_pm_install_answer_no_fails() {
    let h = bare();
    h.bit("init --bitmap --external-package-manager");
    let out = install_answering(&h, "n");
    assert!(!out.status.success());
}

/// 'external package manager mode' > 'bit install in external package manager mode' > 'should switch to Bit package
/// manager when answering yes to prompt'
#[test]
fn external_pm_install_answer_yes_switches_to_bit_pm() {
    let h = bare();
    h.write("package.json", &serde_json::to_string_pretty(&json!({"name": "test-project", "version": "1.0.0", "scripts": {"start": "node index.js"}})).unwrap());
    h.bit("init --bitmap --external-package-manager");
    let ws = workspace_jsonc(&h);
    assert_eq!(
        ws["teambit.dependencies/dependency-resolver"]["externalPackageManager"],
        true
    );
    assert_eq!(
        ws["teambit.dependencies/dependency-resolver"]["rootComponent"],
        false
    );
    assert_eq!(
        package_json(&h)["scripts"]["postinstall"],
        EXTERNAL_PM_POSTINSTALL_SCRIPT
    );
    let out = install_answering(&h, "y");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ws = workspace_jsonc(&h);
    let dr = &ws["teambit.dependencies/dependency-resolver"];
    assert!(dr.get("externalPackageManager").is_none());
    assert_eq!(dr["rootComponent"], true);
    assert_eq!(
        ws["teambit.workspace/workspace-config-files"]["enableWorkspaceConfigWrite"],
        true
    );
    let pkg = package_json(&h);
    assert_eq!(pkg["scripts"]["start"], "node index.js");
    assert!(pkg["scripts"].get("postinstall").is_none());
}

/// 'external package manager mode' > 'validation of conflicting settings' > 'should throw error when manually
/// setting rootComponent to true'
#[test]
fn external_pm_root_component_true_fails_status() {
    let h = bare();
    h.bit("init --bitmap --external-package-manager");
    let mut ws = workspace_jsonc(&h);
    ws["teambit.dependencies/dependency-resolver"]["rootComponent"] = json!(true);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&ws).unwrap(),
    );
    let out = h.fails("status");
    assert!(out.contains("rootComponent"), "{out}");
}

/// 'external package manager mode' > 'preserving existing package.json' > 'should preserve existing package.json
/// properties', 'should preserve existing scripts and add postinstall', 'should not add type module to existing
/// package.json'
#[test]
fn external_pm_preserves_existing_package_json() {
    let h = bare();
    let existing = json!({"name": "my-project", "version": "1.0.0", "scripts": {"start": "node index.js", "build": "webpack"}});
    h.write(
        "package.json",
        &serde_json::to_string_pretty(&existing).unwrap(),
    );
    h.bit("init --bitmap --external-package-manager");
    let pkg = package_json(&h);
    assert_eq!(pkg["name"], "my-project");
    assert_eq!(pkg["version"], "1.0.0");
    assert_eq!(pkg["scripts"]["start"], "node index.js");
    assert_eq!(pkg["scripts"]["build"], "webpack");
    assert_eq!(
        pkg["scripts"]["postinstall"],
        EXTERNAL_PM_POSTINSTALL_SCRIPT
    );
    assert!(pkg.get("type").is_none());
}

// ---------------------------------------------------------------------------------------------------------------
// interactive mode

/// 'interactive mode' > 'when git repository exists and workspace is not initialized' > 'should skip interactive
/// mode with --skip-interactive flag'
#[test]
fn git_repo_skip_interactive_inits() {
    let h = bare();
    git_init(&h);
    h.bit("init --bitmap --skip-interactive");
    assert!(h.path("workspace.jsonc").is_file());
}

/// 'interactive mode' > 'when git repository exists and workspace is not initialized' > 'should skip interactive
/// mode with --external-package-manager and with --standalone'
#[test]
fn git_repo_external_pm_or_standalone_skip_interactive() {
    for flag in ["--external-package-manager", "--standalone"] {
        let h = bare();
        git_init(&h);
        h.bit(&format!("init --bitmap {flag}"));
        assert!(h.path("workspace.jsonc").is_file(), "{flag}");
    }
}
