//! Manifest mode: `bitx install` runs the workspace's own lifecycle scripts, as pnpm runs a project's - each package's
//! preinstall/install/postinstall and prepare, a package after the workspace packages it depends on, the root last.
//! Again only when the install changed something or the scripts did; a failing one is reported and the install
//! stands; `--ignore-scripts` skips them; a `.bitmap` workspace runs none.

use crate::common;

use common::Helper;
use serde_json::json;

/// each script appends `<package>:<script>` to the workspace's `ran.txt`
fn appends(tag: &str) -> String {
    format!("node -e \"require('fs').appendFileSync(require('path').join(process.env.INIT_CWD || '{{root}}', 'ran.txt'), '{tag}\\n')\"")
}

fn workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    let root = h.ws.to_string_lossy().replace('\\', "/");
    let s = |tag: &str| appends(tag).replace("{root}", &root);
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"], "scripts": { "postinstall": s("root:postinstall") } }).to_string());
    h.write("packages/core/package.json", &json!({ "name": "@acme/core", "version": "1.0.0", "main": "index.js", "scripts": { "preinstall": s("core:preinstall"), "postinstall": s("core:postinstall"), "prepare": s("core:prepare") } }).to_string());
    h.write("packages/core/index.js", "module.exports = 1;\n");
    h.write(
        "packages/ui/package.json",
        &json!({ "name": "@acme/ui", "version": "1.0.0", "main": "index.js", "scripts": { "postinstall": s("ui:postinstall") }, "dependencies": { "@acme/core": "workspace:*" } }).to_string(),
    );
    h.write(
        "packages/ui/index.js",
        "module.exports = require('@acme/core');\n",
    );
    h
}

fn ran(h: &Helper) -> Vec<String> {
    std::fs::read_to_string(h.ws.join("ran.txt"))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn install_runs_the_workspaces_own_lifecycle_scripts_in_order() {
    let h = workspace();
    let out = h.bit("install");
    assert!(out.contains("ran . postinstall"), "{out}");
    assert_eq!(
        ran(&h),
        [
            "core:preinstall",
            "core:postinstall",
            "core:prepare",
            "ui:postinstall",
            "root:postinstall"
        ],
        "{out}"
    );
    // nothing changed: they don't run again
    h.bit("install");
    assert_eq!(ran(&h).len(), 5);
    // a script changed: they run again
    let mut pj: serde_json::Value =
        serde_json::from_str(&h.read("packages/ui/package.json")).unwrap();
    pj["scripts"]["postinstall"] =
        json!(appends("ui:postinstall-2")
            .replace("{root}", &h.ws.to_string_lossy().replace('\\', "/")));
    h.write("packages/ui/package.json", &pj.to_string());
    h.bit("install");
    assert!(
        ran(&h).contains(&"ui:postinstall-2".to_string()),
        "{:?}",
        ran(&h)
    );
}

#[test]
fn a_failing_script_is_reported_and_the_install_stands() {
    let h = workspace();
    let mut pj: serde_json::Value =
        serde_json::from_str(&h.read("packages/core/package.json")).unwrap();
    pj["scripts"]["postinstall"] =
        json!("node -e \"console.error('codegen needs a token'); process.exit(3)\"");
    h.write("packages/core/package.json", &pj.to_string());
    let out = h.bit("install");
    assert!(
        out.contains("packages/core")
            && out.contains("failed")
            && out.contains("codegen needs a token"),
        "{out}"
    );
    // the others still ran; the next install tries again
    assert!(ran(&h).contains(&"ui:postinstall".to_string()), "{out}");
    let again = h.bit("install");
    assert!(again.contains("codegen needs a token"), "{again}");
}

#[test]
fn ignore_scripts_skips_them() {
    let h = workspace();
    h.bit("install --ignore-scripts");
    assert!(ran(&h).is_empty());
}

#[test]
fn a_bitmap_workspace_runs_none() {
    let h = Helper::new();
    let root = h.ws.to_string_lossy().replace('\\', "/");
    h.write("package.json", &json!({ "name": "ws", "private": true, "scripts": { "postinstall": appends("root:postinstall").replace("{root}", &root) } }).to_string());
    h.bit("install");
    assert!(ran(&h).is_empty());
}

/// A lifecycle script that never finishes (a server, a watcher, something waiting) is stopped at the limit with what
/// it started, and reported; the install stands
#[test]
fn a_script_that_never_finishes_is_stopped() {
    let h = workspace();
    let mut pj: serde_json::Value =
        serde_json::from_str(&h.read("packages/core/package.json")).unwrap();
    pj["scripts"]["postinstall"] = json!("node -e \"setInterval(() => {}, 1000)\"");
    h.write("packages/core/package.json", &pj.to_string());
    let started = std::time::Instant::now();
    let r = h.run_with("install", &[("BITX_LIFECYCLE_TIMEOUT", "3")]);
    assert!(r.ok, "{}", r.out);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(60),
        "{}",
        r.out
    );
    assert!(r.out.contains("didn't finish within 3s"), "{}", r.out);
    // the others ran
    assert!(ran(&h).contains(&"ui:postinstall".to_string()), "{}", r.out);
}

/// bitx stopped (a Ctrl-C, a kill) while a script runs: the script and what it started stop with it. It ran in a
/// process group of its own that nothing stopped, and went on running after bitx was gone.
#[cfg(unix)]
#[test]
fn a_script_running_when_bitx_is_stopped_stops_with_it() {
    let h = workspace();
    let mut pj: serde_json::Value =
        serde_json::from_str(&h.read("packages/core/package.json")).unwrap();
    pj["scripts"]["postinstall"] = json!("node -e \"require('fs').writeFileSync('script.pid', String(process.pid)); setInterval(() => {}, 1000)\"");
    h.write("packages/core/package.json", &pj.to_string());
    let mut bitx = h.spawn_with("install", &[("BITX_LIFECYCLE_TIMEOUT", "600")]);
    let pid_file = h.ws.join("packages/core/script.pid");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let pid: i32 = loop {
        if let Some(p) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|s| s.trim().parse().ok())
        {
            break p;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the script didn't start"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    let alive = |p: i32| {
        std::process::Command::new("kill")
            .args(["-0", &p.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(std::process::Command::new("kill")
        .args(["-TERM", &bitx.id().to_string()])
        .status()
        .unwrap()
        .success());
    let _ = bitx.wait();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while alive(pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let left = alive(pid);
    if left {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
    }
    assert!(!left, "the script (pid {pid}) outlived bitx");
}

/// A script that starts a daemon and exits (the daemon keeping its output open) doesn't hold the install
#[test]
fn a_daemon_a_script_leaves_running_doesnt_hold_the_install() {
    let h = workspace();
    let mut pj: serde_json::Value =
        serde_json::from_str(&h.read("packages/core/package.json")).unwrap();
    // the daemon inherits the script's output and lives 20s
    pj["scripts"]["postinstall"] = json!("node -e \"require('child_process').spawn(process.execPath, ['-e', 'setTimeout(() => {}, 20000)'], { detached: true, stdio: 'inherit' }).unref()\"");
    h.write("packages/core/package.json", &pj.to_string());
    let started = std::time::Instant::now();
    let r = h.run_with("install", &[("BITX_LIFECYCLE_TIMEOUT", "60")]);
    assert!(r.ok, "{}", r.out);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(18),
        "waited for the daemon: {:?}\n{}",
        started.elapsed(),
        r.out
    );
    assert!(r.out.contains("ran packages/core"), "{}", r.out);
}
