//! bitx's diagnostics log (`~/.bitx/logs/bitx.log`): each command's start and end, a failure's whole error chain,
//! child processes (a slow one while it runs, a failing one with its stderr's tail), lock waits naming their holder,
//! the heartbeat of a long command, and `bitx doctor --report` - an archive of what a bug report needs, with no
//! secret and no source file in it.

#[allow(unused_imports)]
mod common;

use common::*;
use serde_json::json;
use std::path::PathBuf;

fn log_path(h: &Helper) -> PathBuf {
    h.root.join("home/.bitx/logs/bitx.log")
}

/// Everything logged since `from` bytes into the log.
fn log_since(h: &Helper, from: usize) -> String {
    let all = std::fs::read_to_string(log_path(h)).unwrap_or_default();
    all.get(from..).unwrap_or(&all).to_string()
}

fn log_len(h: &Helper) -> usize {
    std::fs::metadata(log_path(h)).map(|m| m.len() as usize).unwrap_or(0)
}

/// The lines of the process whose header says `bitx <args>` (the last such command): its pid's lines.
fn command_lines(log: &str, args: &str) -> Vec<String> {
    let header = log.lines().filter(|l| l.contains(&format!("] bitx {args}"))).last().unwrap_or_else(|| panic!("no `bitx {args}` in the log:\n{log}"));
    let pid = header.rsplit("(pid ").next().unwrap_or_default().trim_end_matches(')').to_string();
    let tag = format!("[{pid}]");
    log.lines().filter(|l| l.contains(&tag)).map(String::from).collect()
}

#[test]
fn a_command_logs_its_start_and_end_and_a_failure_its_error_chain() {
    let h = Helper::new();
    let from = log_len(&h);
    h.bit("status");
    let log = log_since(&h, from);
    let lines = command_lines(&log, "status");
    let joined = lines.join("\n");
    // the start: version, OS, cwd, workspace; the end: the exit code, the time and the memory
    assert!(joined.contains("  bitx 0.") && joined.contains(" cwd ") && joined.contains("(workspace root)"), "{joined}");
    assert!(lines.last().is_some_and(|l| l.contains("exit 0 after") && l.contains("peak RSS")), "{joined}");
    // a healthy quick command adds a handful of lines, not one per file, request or process
    assert!(lines.len() <= 6, "{} lines:\n{joined}", lines.len());

    let from = log_len(&h);
    h.fails("doctor --report no-such-dir/sub/report.tar.gz");
    let log = log_since(&h, from);
    let joined = command_lines(&log, "doctor --report").join("\n");
    assert!(joined.contains("error: writing no-such-dir/sub/report.tar.gz"), "{joined}");
    assert!(joined.contains("caused by: ") && joined.contains("exit 1 after"), "{joined}");
}

/// A manifest-mode workspace whose root postinstall runs `script`.
fn with_postinstall(script: &str) -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "scripts": { "postinstall": script } }).to_string());
    h
}

#[test]
fn a_slow_child_process_and_the_heartbeat_show_up_while_it_runs() {
    let h = with_postinstall("node -e \"setTimeout(() => {}, 3000)\"");
    let from = log_len(&h);
    h.command("install").envs([("BITX_DIAG_SLOW_PROCESS_MS", "1000"), ("BITX_HEARTBEAT_MS", "700")]).output().unwrap();
    let log = log_since(&h, from);
    let joined = command_lines(&log, "install").join("\n");
    assert!(joined.contains("process: sh -c node -e") || joined.contains("process: cmd"), "{joined}");
    assert!(joined.contains("still running after"), "{joined}");
    // the heartbeat: the phase, and the process in flight
    assert!(joined.contains("heartbeat: ") && joined.contains("processes 1"), "{joined}");
    assert!(joined.contains("phase \""), "{joined}");
}

#[test]
fn a_failing_child_process_logs_its_stderr_tail() {
    let h = with_postinstall("node -e \"console.error('codegen needs a token'); process.exit(3)\"");
    let from = log_len(&h);
    h.run("install");
    let joined = command_lines(&log_since(&h, from), "install").join("\n");
    assert!(joined.contains("exit 3 after") && joined.contains("stderr (last") && joined.contains("codegen needs a token"), "{joined}");
}

#[cfg(unix)]
#[test]
fn a_lock_wait_names_its_holder() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.bit("add comp1");
    // another live process holds the workspace's install lock for a moment
    let mut holder = std::process::Command::new("sleep").arg("3").spawn().unwrap();
    let pid = holder.id();
    // (reaped as soon as it ends: a zombie would still look alive)
    let reaper = std::thread::spawn(move || holder.wait());
    std::fs::create_dir_all(h.path("node_modules")).unwrap();
    std::fs::write(h.path("node_modules/.bitx-install.lock"), pid.to_string()).unwrap();
    let from = log_len(&h);
    h.bit("install");
    let _ = reaper.join();
    let joined = command_lines(&log_since(&h, from), "install").join("\n");
    assert!(joined.contains("lock: waiting for the workspace's install lock") && joined.contains(&format!("held by pid {pid}")), "{joined}");
    assert!(joined.contains("lock: got the workspace's install lock after"), "{joined}");
}

#[test]
fn doctor_report_holds_what_a_bug_report_needs_and_no_secret() {
    let h = Helper::new();
    h.write("comp1/index.js", "module.exports = 'SOURCE-CODE-MARKER-4242';\n");
    h.bit("add comp1");
    const NPM_TOKEN: &str = "npm_PLANTEDSECRETPLANTEDSECRET0123456789";
    const BASIC: &str = "cGxhbnRlZDpzZWNyZXQtYmFzaWM=";
    const URL_PASSWORD: &str = "hunter2-planted";
    const CLOUD_TOKEN: &str = "planted-bit-cloud-token-5678";
    const GH_TOKEN: &str = "ghp_PLANTEDplantedPLANTEDplanted0123";
    const FLAG_TOKEN: &str = "planted-flag-token-9999";
    h.write(".npmrc", &format!("registry=https://user:{URL_PASSWORD}@registry.example.test/\n//registry.example.test/:_authToken={NPM_TOKEN}\n//other.example.test/:_auth={BASIC}\n@acme:registry=https://npm.acme.example.test/\n"));
    let env = [("BIT_CLOUD_TOKEN", CLOUD_TOKEN), ("GITHUB_TOKEN", GH_TOKEN)];
    // commands that saw the secrets: on the command line, in the environment
    let _ = h.run_with(&format!("status --token {FLAG_TOKEN}"), &env);
    let out = h.run_with("doctor --report report.tar.gz", &env);
    assert!(out.ok, "{}", out.out);
    assert!(out.out.contains("Report written to") && out.out.contains("commands.log") && out.out.contains("npm-registry.txt"), "{}", out.out);
    let dir = h.root.join("report");
    std::fs::create_dir_all(&dir).unwrap();
    let x = std::process::Command::new("tar").arg("-xzf").arg(h.path("report.tar.gz")).arg("-C").arg(&dir).output().unwrap();
    assert!(x.status.success(), "{}", String::from_utf8_lossy(&x.stderr));
    let mut all = String::new();
    let mut names = Vec::new();
    for e in std::fs::read_dir(dir.join("bitx-report")).unwrap().flatten() {
        names.push(e.file_name().to_string_lossy().into_owned());
        all.push_str(&std::fs::read_to_string(e.path()).unwrap_or_default());
    }
    names.sort();
    for want in ["README.txt", "commands.log", "environment.json", "workspace.jsonc", ".bitmap", "npm-registry.txt", "processes.txt", "locks.txt", "disk.txt"] {
        assert!(names.iter().any(|n| n == want), "{want} missing: {names:?}");
    }
    for secret in [NPM_TOKEN, BASIC, URL_PASSWORD, CLOUD_TOKEN, GH_TOKEN, FLAG_TOKEN] {
        assert!(!all.contains(secret), "the report has {secret}:\n{all}");
    }
    assert!(!all.contains("SOURCE-CODE-MARKER-4242"), "the report has source code");
    // what it does have: the registries (credentials masked), the commands' lines, the versions
    assert!(all.contains("@acme:registry") && all.contains("_authToken=***"), "{all}");
    assert!(all.contains("] bitx status --token ***"), "{all}");
    assert!(all.contains("\"bitx\": \""), "{all}");
}
