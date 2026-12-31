//! `bitx run`: the app it starts stops with it. Offline: Bit's framework is a stand-in in the workspace's
//! node_modules whose `loadBit` starts the app the way a node app type does - it forks a server process it stops
//! on 'exit' - and never returns, as a running app doesn't.

use crate::common;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::*;

/// The stand-in framework (`@teambit/bit`): `loadBit` forks a "server" and records both pids in `pids.txt`.
fn stand_in_bit(h: &Helper) {
    h.write("node_modules/@teambit/bit/package.json", &json!({ "name": "@teambit/bit", "version": "1.0.0" }).to_string());
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const { fork } = require('child_process');
const path = require('path');
exports.loadBit = async (ws) => {
  const server = fork(path.join(__dirname, 'server.js'));
  process.on('exit', () => server.kill('SIGKILL'));
  require('fs').writeFileSync(path.join(ws, 'pids.txt'), `${process.pid} ${server.pid}`);
  return new Promise(() => {});
};
"#,
    );
    h.write("node_modules/@teambit/bit/dist/server.js", "setInterval(() => {}, 1000);\n");
}

/// `kill -<sig> <pid>` succeeded (`-0`: the process exists)
fn kill(sig: &str, pid: u32) -> bool {
    Command::new("kill").args([sig, &pid.to_string()]).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

#[cfg(unix)]
#[test]
fn a_killed_bitx_run_stops_its_app_and_what_the_app_forked() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    let mut bitx = Command::new(bin())
        .current_dir(&h.ws)
        .args(["run", "my-app", "--skip-compile", "--no-browser"])
        .env("HOME", h.root.join("home"))
        .env("BITX_BIT_CLOUD", "off")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let pids: Vec<u32> = loop {
        let p: Vec<u32> = std::fs::read_to_string(h.ws.join("pids.txt")).unwrap_or_default().split_whitespace().filter_map(|p| p.parse().ok()).collect();
        if p.len() == 2 {
            break p;
        }
        assert!(Instant::now() < deadline, "the app didn't start");
        std::thread::sleep(Duration::from_millis(200));
    };
    // a plain kill reaches bitx alone (not the terminal's process group)
    kill("-TERM", bitx.id());
    assert!(exited_within(&mut bitx, STOP_BOUND).is_some(), "bitx didn't stop within {STOP_BOUND:?} of kill -TERM");
    let deadline = Instant::now() + Duration::from_secs(10);
    while pids.iter().any(|&p| kill("-0", p)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let left: Vec<u32> = pids.iter().copied().filter(|&p| kill("-0", p)).collect();
    for &p in &left {
        kill("-KILL", p);
    }
    assert!(left.is_empty(), "still running after bitx was killed: {left:?} (app, server: {pids:?})");
}

/// Bit's dependencies cache (`.bit/cache/components/deps`) is shared by every Bit that loads the workspace. A newer Bit
/// (bvm's, run in the workspace by an IDE) no longer has teambit.dependencies/yarn among its core aspects, so it
/// recorded an aspect's `@teambit/yarn` import as a component dependency. Bit trusted the entry until node_modules
/// changed, so `bitx run` put yarn and its dependencies (@teambit/dependency-resolver…) in the app's aspects graph and
/// failed until `bitx install`. Now an entry that doesn't match the runtime's core aspects is recomputed. The stand-in
/// runtime asks its cache for each entry the way Bit's component loader does.
#[test]
fn run_recomputes_dependency_cache_entries_another_bit_wrote_with_core_aspects_as_components() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    deps_cache_stand_in(&h);
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    let r = h.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    assert!(r.ok, "{}", r.out);
    assert_deps_cache_guarded(&h);
}

/// A stand-in framework whose app forks a server and has no 'exit' hook of its own to stop it (not every app type
/// does): `pids.txt` gets both pids.
fn stand_in_bit_without_exit_hooks(h: &Helper) {
    stand_in_bit(h);
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const { fork } = require('child_process');
const path = require('path');
exports.loadBit = async (ws) => {
  const server = fork(path.join(__dirname, 'server.js'));
  require('fs').writeFileSync(path.join(ws, 'pids.txt'), `${process.pid} ${server.pid}`);
  return new Promise(() => {});
};
"#,
    );
}

/// Start `bitx run my-app` on the stand-in; returns it with the app's and its server's pids.
#[cfg(unix)]
fn started_run(h: &Helper) -> (std::process::Child, Vec<u32>) {
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    let bitx = Command::new(bin())
        .current_dir(&h.ws)
        .args(["run", "my-app", "--skip-compile", "--no-browser"])
        .env("HOME", h.root.join("home"))
        .env("BITX_BIT_CLOUD", "off")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let p: Vec<u32> = std::fs::read_to_string(h.ws.join("pids.txt")).unwrap_or_default().split_whitespace().filter_map(|p| p.parse().ok()).collect();
        if p.len() == 2 {
            return (bitx, p);
        }
        assert!(Instant::now() < deadline, "the app didn't start");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// How long bitx gives its children after a SIGTERM before it kills them (bit-core's `children::GRACE_MS`).
#[cfg(unix)]
const STOP_GRACE: Duration = Duration::from_millis(3000);

/// How long a stop may take: the grace, and a margin for a loaded CI machine (a macOS runner took 8.1s, the grace
/// 3s of it). A stop that hangs - the grace never ending, the kill never sent - fails at it, rather than leaving the
/// test waiting on bitx for good.
#[cfg(unix)]
const STOP_BOUND: Duration = Duration::from_millis(STOP_GRACE.as_millis() as u64 + 12_000);

/// Waits for `child` to exit, at most `bound`: how long it took, or None - then it's killed (SIGKILL) and reaped, so
/// the test fails on it instead of hanging.
#[cfg(unix)]
fn exited_within(child: &mut std::process::Child, bound: Duration) -> Option<Duration> {
    let started = Instant::now();
    loop {
        if child.try_wait().ok().flatten().is_some() {
            return Some(started.elapsed());
        }
        if started.elapsed() >= bound {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What of `pids` is still running after 10 s (killed then, so nothing is left behind).
#[cfg(unix)]
fn left_running(pids: &[u32]) -> Vec<u32> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while pids.iter().any(|&p| kill("-0", p)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let left: Vec<u32> = pids.iter().copied().filter(|&p| kill("-0", p)).collect();
    for &p in &left {
        kill("-KILL", p);
    }
    left
}

/// bitx killed outright (SIGKILL: no handler runs, nothing forwarded) - or its parent dying with it: the app notices
/// its parent is gone and exits, and what it forked goes with it though the app type has no 'exit' hook for it.
#[cfg(unix)]
#[test]
fn an_app_whose_bitx_run_was_sigkilled_stops_with_what_it_forked() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_bit_without_exit_hooks(&h);
    let (mut bitx, pids) = started_run(&h);
    kill("-KILL", bitx.id());
    let _ = bitx.wait();
    let left = left_running(&pids);
    assert!(left.is_empty(), "still running after bitx was SIGKILLed: {left:?} (app, server: {pids:?})");
}

/// SIGINT to bitx alone (not the terminal's process group) and SIGTERM: the app and its forked server stop, the app
/// type having no 'exit' hook of its own.
#[cfg(unix)]
#[test]
fn an_interrupted_or_terminated_bitx_run_stops_what_the_app_forked() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    for sig in ["-INT", "-TERM", "-HUP"] {
        let h = Helper::new();
        stand_in_bit_without_exit_hooks(&h);
        let (mut bitx, pids) = started_run(&h);
        kill(sig, bitx.id());
        let _ = bitx.wait();
        let left = left_running(&pids);
        assert!(left.is_empty(), "still running after kill {sig} of bitx: {left:?} (app, server: {pids:?})");
    }
}

/// An app whose startup blocks Node's event loop (a heavy app's synchronous startup work): its SIGTERM handler and
/// its parent watchdog never run, so a SIGTERM to bitx used to leave it running, reparented. bitx stops its whole
/// process group, and kills what's still there after a grace period.
#[cfg(unix)]
#[test]
fn a_terminated_bitx_run_stops_an_app_whose_startup_blocks() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const { fork } = require('child_process');
const path = require('path');
exports.loadBit = async (ws) => {
  const server = fork(path.join(__dirname, 'server.js'));
  require('fs').writeFileSync(path.join(ws, 'pids.txt'), `${process.pid} ${server.pid}`);
  for (;;) {}
};
"#,
    );
    let (mut bitx, pids) = started_run(&h);
    kill("-TERM", bitx.id());
    // (the app ignores the SIGTERM - its event loop never runs: bitx's kill after the grace is what stops it)
    let took = exited_within(&mut bitx, STOP_BOUND);
    assert!(took.is_some(), "bitx didn't stop within {STOP_BOUND:?} of kill -TERM (its grace: {STOP_GRACE:?})");
    let left = left_running(&pids);
    assert!(left.is_empty(), "still running after kill -TERM of bitx: {left:?} (app, server: {pids:?})");
}

/// Starts `cmd` on a new pseudo-terminal, as a terminal starts a shell: session leader, the terminal its controlling
/// one and its stdin, stdout and stderr. Returns it, the terminal's master end, and what's written to the terminal
/// (read as it comes, so nothing blocks on a full terminal).
#[cfg(unix)]
fn on_a_terminal(cmd: &mut Command) -> (std::process::Child, std::fs::File, std::sync::Arc<std::sync::Mutex<Vec<u8>>>) {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    let (master, slave) = unsafe {
        let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        assert!(m >= 0 && libc::grantpt(m) == 0 && libc::unlockpt(m) == 0);
        (m, std::ffi::CStr::from_ptr(libc::ptsname(m)).to_owned())
    };
    unsafe {
        cmd.pre_exec(move || {
            libc::setsid();
            let fd = libc::open(slave.as_ptr(), libc::O_RDWR);
            if fd < 0 || libc::ioctl(fd, libc::TIOCSCTTY as _, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            for to in 0..3 {
                libc::dup2(fd, to);
            }
            libc::close(fd);
            Ok(())
        });
    }
    let child = cmd.spawn().unwrap();
    let term = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(master) };
    let mut reader = term.try_clone().unwrap();
    let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let into = out.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            into.lock().unwrap().extend_from_slice(&buf[..n]);
        }
    });
    (child, term, out)
}

/// The app suspended with Ctrl-Z, continued in the background (`bg`), then exiting: the shell keeps its terminal. bitx
/// used to take the terminal back from the background, and leave it to a group that was gone: bash lost its terminal
/// and exited.
#[cfg(unix)]
#[test]
fn an_app_continued_in_the_background_leaves_the_shell_its_terminal() {
    use std::io::Write;
    let bash = ["/bin/bash", "/usr/bin/bash"].into_iter().find(|b| std::path::Path::new(b).exists());
    if !common::require("bash", bash.is_some()) || !common::require("node", common::has("node")) {
        return;
    }
    let bash = bash.unwrap();
    let h = Helper::new();
    stand_in_bit(&h);
    // the app: ready, then running until told to exit (`exit.txt`), never reading the terminal
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const fs = require('fs');
const path = require('path');
exports.loadBit = async (ws) => {
  fs.writeFileSync(path.join(ws, 'ready.tmp'), String(process.pid));
  fs.renameSync(path.join(ws, 'ready.tmp'), path.join(ws, 'ready.txt'));
  setInterval(() => { if (fs.existsSync(path.join(ws, 'exit.txt'))) process.exit(0); }, 100);
  return new Promise(() => {});
};
"#,
    );
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    let mut cmd = Command::new(bash);
    cmd.args(["--norc", "--noprofile", "-i"]).current_dir(&h.ws).env("HOME", h.root.join("home")).env("BITX_BIT_CLOUD", "off").env("PS1", "$ ");
    let (mut shell, mut term, out) = on_a_terminal(&mut cmd);
    let said = |what: &str| String::from_utf8_lossy(&out.lock().unwrap()).contains(what);
    let wait_for = |what: &dyn Fn() -> bool, why: &str| {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !what() {
            assert!(Instant::now() < deadline, "{why}:\n{}", String::from_utf8_lossy(&out.lock().unwrap()));
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let state = |pid: u32| String::from_utf8_lossy(&Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap().stdout).trim().to_string();
    let tpgid = || String::from_utf8_lossy(&Command::new("ps").args(["-o", "tpgid=", "-p", &shell.id().to_string()]).output().unwrap().stdout).trim().to_string();
    writeln!(term, "'{}' run my-app --skip-compile --no-browser", bin().display()).unwrap();
    wait_for(&|| h.ws.join("ready.txt").exists(), "the app didn't start");
    let bitx: u32 = loop {
        let o = Command::new("pgrep").args(["-P", &shell.id().to_string()]).output().unwrap();
        if let Some(p) = String::from_utf8_lossy(&o.stdout).split_whitespace().next().and_then(|p| p.parse().ok()) {
            break p;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    term.write_all(b"\x1a").unwrap();
    wait_for(&|| state(bitx).starts_with('T'), "bitx wasn't suspended with the app");
    writeln!(term, "bg").unwrap();
    wait_for(&|| !state(bitx).starts_with('T'), "bitx didn't go on in the background");
    h.write("exit.txt", "");
    wait_for(&|| state(bitx).is_empty() || state(bitx).starts_with('Z'), "bitx didn't end with the app");
    // the shell still has its terminal: in the foreground, and answering
    writeln!(term, "echo still-$((6*7))-here").unwrap();
    wait_for(&|| said("still-42-here"), "the shell lost its terminal");
    assert_eq!(tpgid(), shell.id().to_string(), "the terminal's foreground isn't the shell's");
    writeln!(term, "exit").unwrap();
    let _ = shell.wait();
}

/// On a terminal the app keeps its keyboard: its process group gets the terminal, so what's typed reaches it (an
/// interactive app's prompt, a dev server's shortcuts). bitx used to close the app's stdin, and its prompt read EOF.
/// bitx runs here on a pseudo-terminal, as a shell runs it: session leader, the terminal its controlling one.
#[cfg(unix)]
#[test]
fn bitx_run_on_a_terminal_gives_the_app_its_keyboard() {
    use std::io::Write;
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const fs = require('fs');
const path = require('path');
exports.loadBit = async (ws) => {
  const line = new Promise((resolve) => {
    let got = '';
    process.stdin.setEncoding('utf8');
    process.stdin.on('data', (d) => { got += d; if (got.includes('\n')) resolve(got.split(/\r?\n/)[0]); });
    process.stdin.on('end', () => resolve('<eof>'));
  });
  // (written whole, then renamed: the case reads it as soon as it's there)
  fs.writeFileSync(path.join(ws, 'ready.tmp'), String(process.stdin.isTTY));
  fs.renameSync(path.join(ws, 'ready.tmp'), path.join(ws, 'ready.txt'));
  fs.writeFileSync(path.join(ws, 'line.txt'), await line);
  process.exit(0);
};
"#,
    );
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    let mut cmd = Command::new(bin());
    cmd.current_dir(&h.ws).args(["run", "my-app", "--skip-compile", "--no-browser"]).env("HOME", h.root.join("home")).env("BITX_BIT_CLOUD", "off");
    let (mut bitx, mut term, _) = on_a_terminal(&mut cmd);
    let deadline = Instant::now() + Duration::from_secs(60);
    while !h.ws.join("ready.txt").exists() {
        if Instant::now() > deadline {
            let _ = bitx.kill();
            panic!("the app didn't start");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let tty = h.read("ready.txt");
    assert_eq!(tty, "true", "the app's stdin isn't the terminal (isTTY: {tty:?})");
    // Ctrl-Z suspends the app, and bitx with it (a shell sees its job stopped); continued (`fg`), both go on
    let state = |pid: u32| String::from_utf8_lossy(&Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap().stdout).trim().to_string();
    term.write_all(b"\x1a").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !state(bitx.id()).starts_with('T') {
        assert!(Instant::now() < deadline, "bitx wasn't suspended with the app: {}", state(bitx.id()));
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(kill("-CONT", bitx.id()));
    let deadline = Instant::now() + Duration::from_secs(10);
    while state(bitx.id()).starts_with('T') {
        assert!(Instant::now() < deadline, "bitx didn't go on");
        std::thread::sleep(Duration::from_millis(100));
    }
    term.write_all(b"hello from the keyboard\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(s) = bitx.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > deadline {
            let _ = bitx.kill();
            panic!("bitx run didn't end after the app read its line");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(h.read("line.txt"), "hello from the keyboard");
    assert!(status.success(), "{status:?}");
}

/// The app's plugin fails to load (its compiled app file requires a file that isn't there): Bit only logs it and keeps
/// the app unregistered, and remembers the failure. `bitx run` shows the real error, with a hint to compile, rather than
/// "isn't registered".
#[test]
fn run_shows_why_the_app_did_not_register() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    // a framework whose app plugin failed: loaded, not registered, and not loaded again
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const path = require('path');
exports.loadBit = async (ws) => {
  const workspace = {
    path: ws,
    resolveComponentId: async (id) => ({ toString: () => id }),
    loadAspects: async () => [],
    get: async (id) => ({ id }),
    getComponentPackagePath: async () => path.join(ws, 'node_modules', '@my-scope', 'my-app'),
  };
  const application = { loadAllAppsAsAspects: async (ids) => ids, listApps: () => [], listAppsById: () => undefined };
  const aspects = { 'teambit.workspace/workspace': workspace, 'teambit.harmony/application': application };
  return { get: (id) => aspects[id] };
};
"#,
    );
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    h.write("node_modules/@my-scope/my-app/dist/my-app.bit-app.js", "require('./not-compiled-yet');\nmodule.exports = { name: 'my-app' };\n");
    let r = h.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("Cannot find module") && r.out.contains("not-compiled-yet"), "{}", r.out);
    assert!(r.out.contains("bitx compile"), "{}", r.out);
    assert!(!r.out.contains("isn't registered"), "{}", r.out);
}

/// An app type taking its name as `appName` (Svelte's and Vue's app types: `new SvelteApp(options.appName, …)`, the
/// name Bit registers the app under): the app is listed and run by that name, not one guessed from the component.
#[test]
fn an_app_named_by_app_name_is_known_by_it() {
    let h = Helper::new();
    h.write("site/site.bit-app.js", "const { FrameworkApp } = require('./framework-app');\nmodule.exports = FrameworkApp.from({\n  appName: 'storefront',\n  entry: './site.app-root'\n});\n");
    h.write("site/index.js", "module.exports = 1;\n");
    h.bit("add site");
    let out = h.bit("app list");
    assert!(out.contains("storefront"), "{out}");
    assert!(!out.contains("site?"), "{out}");
}

/// A stopped `bitx run` leaves no script in the temp dir (its signal handler re-raises the signal, ending bitx before
/// the removal after the app exits), and a start removes the scripts runs that are gone left behind.
#[cfg(unix)]
#[test]
fn a_stopped_run_leaves_no_script_behind() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    let tmp = h.root.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    // a run that's gone (its pid: a process that exited), and one of a live process (this test's)
    let mut gone = Command::new("true").spawn().unwrap();
    let gone_pid = gone.id();
    gone.wait().unwrap();
    std::fs::write(tmp.join(format!("bitx-run-{gone_pid}.cjs")), "").unwrap();
    std::fs::write(tmp.join(format!("bitx-run-{}.cjs", std::process::id())), "").unwrap();
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    for sig in ["-TERM", "-INT"] {
        let _ = std::fs::remove_file(h.ws.join("pids.txt"));
        let mut bitx = Command::new(bin())
            .current_dir(&h.ws)
            .args(["run", "my-app", "--skip-compile", "--no-browser"])
            .env("HOME", h.root.join("home"))
            .env("TMPDIR", &tmp)
            .env("BITX_BIT_CLOUD", "off")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while !h.ws.join("pids.txt").exists() {
            assert!(Instant::now() < deadline, "the app didn't start");
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(tmp.join(format!("bitx-run-{}.cjs", bitx.id())).exists());
        assert!(!tmp.join(format!("bitx-run-{gone_pid}.cjs")).exists(), "a gone run's script was kept");
        kill(sig, bitx.id());
        let _ = bitx.wait();
        assert!(!tmp.join(format!("bitx-run-{}.cjs", bitx.id())).exists(), "kill {sig} left the run's script");
    }
    assert!(tmp.join(format!("bitx-run-{}.cjs", std::process::id())).exists(), "a live process's script was removed");
}

/// `app list --json` ids as legacy's (listAppsIdsAndNames: the component id's toString): no version - and no trailing
/// `@` - for a new component, `id@version` once tagged
#[test]
fn app_list_json_ids_are_legacys() {
    let h = Helper::new();
    h.write("site/site.bit-app.js", "const { FrameworkApp } = require('./framework-app');\nmodule.exports = FrameworkApp.from({\n  appName: 'storefront',\n  entry: './site.app-root'\n});\n");
    h.write("site/framework-app.js", "module.exports = { FrameworkApp: { from: (o) => o } };\n");
    h.write("site/site.app-root.js", "module.exports = 1;\n");
    h.write("site/index.js", "module.exports = 1;\n");
    h.bit("add site");
    let ids = |h: &Helper| -> Vec<String> { h.json("app list").as_array().unwrap().iter().filter_map(|a| a["id"].as_str().map(String::from)).collect() };
    assert_eq!(ids(&h), vec!["my-scope/site"]);
    h.bit("tag -m first");
    assert_eq!(ids(&h), vec!["my-scope/site@0.0.1"]);
}

/// An app type registered by an installed aspect (a package in node_modules, not a workspace component, nothing in
/// workspace.jsonc): the app file `<name>.<type>.ts` imports the aspect, whose compiled dist registers the type.
#[test]
fn an_app_type_registered_by_an_installed_aspect_is_known() {
    let h = Helper::new();
    installed_app_type_fixture(&h);
    let apps = h.json("app list");
    let apps = apps.as_array().unwrap();
    assert_eq!(apps.len(), 1, "{apps:?}");
    assert_eq!(apps[0]["name"], "portal", "{apps:?}");
    assert_eq!(apps[0]["type"], "edge-host", "{apps:?}");
    assert_eq!(apps[0]["file"], "portal.edge-host.ts", "{apps:?}");
}

/// `run` of such an app has Bit's runtime load the installed aspect first, at its installed version (a bare id outside
/// the workspace would make Bit load the scope's latest, importing it from the remote): only then does Bit know the
/// type and register the app.
#[test]
fn run_loads_the_installed_aspect_registering_the_apps_type_first() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    installed_app_type_fixture(&h);
    h.write("node_modules/@teambit/bit/package.json", &json!({ "name": "@teambit/bit", "version": "1.0.0" }).to_string());
    // a framework that knows the edge-host type only once its aspect is loaded
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const fs = require('fs');
const path = require('path');
exports.loadBit = async (ws) => {
  const loaded = [];
  const log = (line) => fs.appendFileSync(path.join(ws, 'run-log.txt'), `${line}\n`);
  const workspace = {
    path: ws,
    resolveComponentId: async (id) => ({ toString: () => id }),
    loadAspects: async (ids) => { loaded.push(...ids); log(`loadAspects ${ids.join(',')}`); return ids; },
    setComponentPathsRegExps: async () => {},
    get: async (id) => ({ id }),
    getComponentPackagePath: async () => path.join(ws, 'portal'),
    componentDir: () => path.join(ws, 'portal'),
  };
  const known = () => loaded.includes('acme.edge/edge-host@1.0.0');
  const app = { name: 'portal', run: async () => { log('ran portal'); } };
  const application = {
    appService: {},
    loadAllAppsAsAspects: async (ids) => (known() ? ids : []),
    listApps: () => (known() ? [app] : []),
  };
  const envs = { createEnvironment: async () => ({ run: async () => ({ results: [{ data: {} }] }) }) };
  const aspects = { 'teambit.workspace/workspace': workspace, 'teambit.harmony/application': application, 'teambit.envs/envs': envs };
  return { get: (id) => aspects[id] };
};
"#,
    );
    h.write("node_modules/@teambit/bit/node_modules/@teambit/application/package.json", &json!({ "name": "@teambit/application", "version": "1.0.0", "main": "index.js" }).to_string());
    h.write("node_modules/@teambit/bit/node_modules/@teambit/application/index.js", "module.exports = {};\n");
    h.write("node_modules/@teambit/bit/node_modules/@teambit/application/app-context.js", "exports.AppContext = class AppContext {};\n");
    let r = h.run_with("run portal --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    let log = std::fs::read_to_string(h.ws.join("run-log.txt")).unwrap_or_default();
    assert!(r.ok, "{}\n{log}", r.out);
    assert_eq!(log, "loadAspects acme.edge/edge-host@1.0.0\nran portal\n", "{}", r.out);
}

/// Bit's runtime gets the token `bitx login` saved (as BIT_CONFIG_USER_TOKEN, the variable Bit reads), instead of
/// falling back to the classic CLI's own login - an expired one, or none, which bit.cloud refuses with "the remote
/// scope … was not found". A token from the environment wins; with bit.cloud off nothing is passed. The refusal ends
/// with a hint to log in again. The stand-in runtime records the token it got, then fails as a refused fetch does.
#[test]
fn the_runtime_gets_the_saved_login_and_a_refusal_hints_at_it() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"exports.loadBit = async (ws) => {
  require('fs').writeFileSync(require('path').join(ws, 'token.txt'), process.env.BIT_CONFIG_USER_TOKEN || '(none)');
  throw new Error('the remote scope "acme.design" was not found');
};
"#,
    );
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    h.bit("config set user.token fake-login-token");
    // (bit.cloud is never reached: its API at a closed port)
    h.bit("config set symphony_url http://127.0.0.1:9");
    let token = || std::fs::read_to_string(h.ws.join("token.txt")).unwrap_or_default();

    let r = h.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "on")]);
    assert!(!r.ok, "{}", r.out);
    assert_eq!(token(), "fake-login-token", "{}", r.out);
    assert!(r.out.contains("the remote scope \"acme.design\" was not found"), "{}", r.out);
    assert!(r.out.contains("hint: bit.cloud may have refused access") && r.out.contains("bitx login --refresh-token"), "{}", r.out);

    let r = h.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "on"), ("BIT_CLOUD_TOKEN", "fake-env-token")]);
    assert_eq!(token(), "fake-env-token", "the environment's token wins: {}", r.out);

    let r = h.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    assert_eq!(token(), "(none)", "bit.cloud off: no login passed on: {}", r.out);
}

/// The app type's port taken (another process on it): its dev server moves to the next free one, as Vite does, while
/// the app type returns the port it asked for. `bitx run` says the port the server listens on. The stand-in's dev
/// server probes ports as Vite does (servers it closes right away), and the stand-in exits once started.
#[test]
fn run_says_the_port_the_dev_server_moved_to() {
    if Command::new("node").arg("--version").output().map(|o| !o.status.success()).unwrap_or(true) {
        return;
    }
    let h = Helper::new();
    stand_in_bit(&h);
    h.write(
        "node_modules/@teambit/bit/dist/load-bit.js",
        r#"const fs = require('fs');
const net = require('net');
const http = require('http');
const path = require('path');
// (bound to `localhost` only: a server on the same port and another address can still listen, as Vite's probe does)
const listen = (server, port, host) => new Promise((resolve) => {
  server.once('error', () => resolve(false));
  server.once('listening', () => resolve(true));
  server.listen(port, host);
});
exports.loadBit = async (ws) => {
  // another process's server, on the port the app type will ask for
  const taken = net.createServer();
  await listen(taken, 0, '127.0.0.1');
  const asked = taken.address().port;
  fs.writeFileSync(path.join(ws, 'asked.txt'), String(asked));
  const workspace = {
    path: ws,
    resolveComponentId: async (id) => ({ toString: () => id }),
    loadAspects: async () => [],
    setComponentPathsRegExps: async () => {},
    get: async (id) => ({ id }),
    getComponentPackagePath: async () => path.join(ws, 'my-app'),
    componentDir: () => path.join(ws, 'my-app'),
  };
  const app = {
    name: 'my-app',
    run: async () => {
      // Vite's httpServerStart: each port probed (a server listening a moment, closed), then bound - the next on
      // EADDRINUSE - and the app type returns the port it asked for
      const server = http.createServer();
      for (let port = asked; ; port++) {
        const probe = net.createServer();
        if (await listen(probe, port, '0.0.0.0')) await new Promise((r) => probe.close(r));
        if (await listen(server, port, '127.0.0.1')) break;
      }
      setTimeout(() => process.exit(0), 300);
      return { appName: 'my-app', port: asked };
    },
  };
  const application = { appService: {}, loadAllAppsAsAspects: async (ids) => ids, listApps: () => [app] };
  const envs = { createEnvironment: async () => ({ run: async () => ({ results: [{ data: {} }] }) }) };
  const aspects = { 'teambit.workspace/workspace': workspace, 'teambit.harmony/application': application, 'teambit.envs/envs': envs };
  return { get: (id) => aspects[id] };
};
"#,
    );
    h.write("node_modules/@teambit/bit/node_modules/@teambit/application/package.json", &json!({ "name": "@teambit/application", "version": "1.0.0", "main": "index.js" }).to_string());
    h.write("node_modules/@teambit/bit/node_modules/@teambit/application/index.js", "module.exports = {};\n");
    h.write("node_modules/@teambit/bit/node_modules/@teambit/application/app-context.js", "exports.AppContext = class AppContext {};\n");
    h.write("my-app/my-app.bit-app.js", "module.exports = { name: 'my-app' };\n");
    h.write("my-app/index.js", "module.exports = require('./my-app.bit-app.js');\n");
    h.bit("add my-app");
    let r = h.run_with("run my-app --skip-compile --no-browser", &[("BITX_BIT_CLOUD", "off")]);
    assert!(r.ok, "{}", r.out);
    let asked: u16 = std::fs::read_to_string(h.ws.join("asked.txt")).unwrap().trim().parse().unwrap();
    let line = r.out.lines().find(|l| l.contains("is running on")).unwrap_or_else(|| panic!("{}", r.out));
    let served: u16 = line.split("http://localhost:").nth(1).and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next()).and_then(|p| p.parse().ok()).unwrap_or_else(|| panic!("{line}"));
    assert!(served > asked && served <= asked + 100, "the port the server moved to, not the one asked for ({asked}): {line}");
}
