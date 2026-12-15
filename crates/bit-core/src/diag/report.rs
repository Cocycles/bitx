//! `bitx doctor --report [path]`: one tar.gz with what a bug report needs - the last commands' lines of bitx.log, the
//! versions (bitx, OS, Node, npm), the workspace's workspace.jsonc, .bitmap and package.json, the npm registry
//! settings, the bitx and Node processes running, the lock files and who holds them, and the disk space left. Every
//! file is passed through [`super::redact`]; no source file is included.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{json, Value};

use super::redact;

/// The environment variables a report shows the value of: bitx's switches and the terminal's, nothing a credential
/// can be in.
const SAFE_ENV: &[&str] = &[
    "BITX_LOG",
    "BITX_BIT_CLOUD",
    "BITX_RUNTIME",
    "BITX_STORE",
    "BITX_IMPORTER",
    "BITX_DEPS_GRAPH",
    "BITX_HEARTBEAT_MS",
    "BITX_BUILD_IDLE_TIMEOUT",
    "BITX_REGISTRY_RESPONSE_TIMEOUT",
    "BITX_REMOTE_CONNECT_TIMEOUT",
    "BITX_ENV_PROBE_TIMEOUT",
    "BITX_BUILD_OUTPUT",
    "BITX_CI_FORMAT",
    "BITX_INVOKED_AS",
    "BITX_COMMAND",
    "BITX_NO_KEYCHAIN",
    "BITX_ERROR_TRACE",
    "CI",
    "SHELL",
    "TERM",
    "LANG",
    "TZ",
];

/// The commands' lines it keeps from the log.
pub const COMMANDS: usize = 30;
/// At most this much of the log.
const MAX_LOG: usize = 8 << 20;

/// One file of the report: its name in the archive, what it is, its text.
pub struct Entry {
    pub name: &'static str,
    pub about: &'static str,
    pub text: String,
}

/// Where the report goes: `path` as given (`.tar.gz` added when it has no such extension; a directory gets the default
/// name inside), else `bitx-report-<timestamp>.tar.gz` in the current directory.
pub fn file_name(path: &str, timestamp: u128) -> PathBuf {
    let default = format!("bitx-report-{timestamp}.tar.gz");
    if path.is_empty() {
        return PathBuf::from(default);
    }
    let p = PathBuf::from(path);
    if p.is_dir() {
        return p.join(default);
    }
    if path.ends_with(".tar.gz") || path.ends_with(".tgz") {
        p
    } else {
        PathBuf::from(format!("{path}.tar.gz"))
    }
}

/// Collect the report's files (`build`: the binary's build id).
pub fn collect(cwd: &Path, build: &str) -> Vec<Entry> {
    // the config file's token too (never the OS credential store's: that could ask the user)
    if let Some(t) = crate::remote::GlobalConfig::load().file_token() {
        redact::register(&t);
    }
    let root = cwd
        .ancestors()
        .find(|d| d.join("workspace.jsonc").is_file())
        .map(Path::to_path_buf);
    let mut out = vec![
        Entry { name: "commands.log", about: "the last commands' lines of ~/.bitx/logs/bitx.log", text: last_commands(&crate::progress::log_path(), COMMANDS) },
        Entry { name: "environment.json", about: "bitx's version and build, the OS, Node and npm, bitx's environment variables (secrets masked)", text: environment(build) },
    ];
    if let Some(root) = &root {
        for (name, about) in [
            ("workspace.jsonc", "the workspace's config"),
            (".bitmap", "the workspace's .bitmap"),
            ("package.json", "the workspace's package.json"),
        ] {
            if let Ok(t) = std::fs::read_to_string(root.join(name)) {
                out.push(Entry {
                    name,
                    about,
                    text: redact_lines(&t),
                });
            }
        }
    }
    out.push(Entry { name: "npm-registry.txt", about: "the npm registry settings installs use, and the registry lines of the npmrc files (credentials masked)", text: npm_registry(root.as_deref().unwrap_or(cwd)) });
    out.push(Entry {
        name: "processes.txt",
        about: "the bitx and Node processes running, with their ages",
        text: processes(root.as_deref()),
    });
    out.push(Entry {
        name: "locks.txt",
        about: "bitx's lock files, who holds them and since when",
        text: locks(root.as_deref()),
    });
    out.push(Entry {
        name: "disk.txt",
        about: "the disk space left where bitx writes",
        text: disk(root.as_deref()),
    });
    out
}

/// Write `entries` into a tar.gz at `path`, with a README listing them.
pub fn write(path: &Path, entries: &[Entry]) -> Result<()> {
    let f = std::fs::File::create(path).with_context(|| format!("writing {}", path.display()))?;
    let gz = flate2::write::GzEncoder::new(f, flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut add = |name: &str, data: &[u8]| -> Result<()> {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_mtime(now);
        h.set_cksum();
        tar.append_data(&mut h, format!("bitx-report/{name}"), data)?;
        Ok(())
    };
    let mut readme = String::from("bitx doctor --report: what a bug report needs. Secrets are masked; no source file is included.\n\n");
    for e in entries {
        readme.push_str(&format!("{:<18} {}\n", e.name, e.about));
    }
    add("README.txt", readme.as_bytes())?;
    for e in entries {
        // (a last pass: anything secret-shaped left by a file's own format)
        add(e.name, redact::text(&e.text).as_bytes())?;
    }
    tar.into_inner()?.finish()?;
    Ok(())
}

/// Each line of a file, redacted.
fn redact_lines(text: &str) -> String {
    text.lines()
        .map(redact::text)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

/// A header line of a command in the log: `[<unix time>] bitx …`.
fn is_header(line: &str) -> bool {
    line.strip_prefix('[')
        .and_then(|r| r.split_once("] bitx"))
        .is_some_and(|(t, _)| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
}

/// The log from the `n`th last command's header on (the rotated file's end first, when the log has fewer), capped.
pub fn last_commands(log: &Path, n: usize) -> String {
    // (a regular file only: reading a FIFO there would hang)
    let read = |p: &Path| {
        if p.is_file() {
            std::fs::read_to_string(p).unwrap_or_default()
        } else {
            String::new()
        }
    };
    let current = read(log);
    let mut text = current;
    if text.lines().filter(|l| is_header(l)).count() < n {
        let mut rotated = log.as_os_str().to_owned();
        rotated.push(".1");
        let older = read(&PathBuf::from(rotated));
        if !older.is_empty() {
            text = older + &text;
        }
    }
    let starts: Vec<usize> = {
        let mut at = 0;
        let mut v = Vec::new();
        for l in text.split_inclusive('\n') {
            if is_header(l) {
                v.push(at);
            }
            at += l.len();
        }
        v
    };
    let from = if starts.len() > n {
        starts[starts.len() - n]
    } else {
        0
    };
    let mut from = from.max(text.len().saturating_sub(MAX_LOG));
    while !text.is_char_boundary(from) {
        from += 1;
    }
    redact_lines(&crate::ripple::strip_ansi(&text[from..]))
}

fn environment(build: &str) -> String {
    let version = |prog: &str| -> Option<String> {
        let bin = crate::platform::which(prog)?;
        let out = std::process::Command::new(bin)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    // values only of the variables known to hold nothing secret; of the others bitx reads, their names (an unknown
    // BIT_*/npm_config_* one can be a credential: npm_config_key is a TLS private key)
    let mut vars = serde_json::Map::new();
    let mut set_names: Vec<String> = Vec::new();
    let mut env: Vec<(String, String)> = std::env::vars().collect();
    env.sort();
    for (k, v) in env {
        let upper = k.to_ascii_uppercase();
        if SAFE_ENV.contains(&upper.as_str()) {
            vars.insert(k, Value::String(redact::text(&v)));
        } else if upper.starts_with("BITX_")
            || upper.starts_with("BIT_")
            || upper.starts_with("NPM_CONFIG_")
            || upper.starts_with("PNPM_")
            || matches!(
                upper.as_str(),
                "NODE_OPTIONS"
                    | "NODE_EXTRA_CA_CERTS"
                    | "HTTP_PROXY"
                    | "HTTPS_PROXY"
                    | "NO_PROXY"
                    | "ALL_PROXY"
            )
        {
            set_names.push(k);
        }
    }
    let v = json!({
        "bitx": crate::remote::CLIENT_VERSION,
        "build": build,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "osVersion": os_version(),
        "node": version("node"),
        "npm": version("npm"),
        "executable": std::env::current_exe().ok().map(|p| p.display().to_string()),
        "env": vars,
        "alsoSet": set_names,
    });
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

fn os_version() -> Option<String> {
    let out = if cfg!(target_os = "macos") {
        std::process::Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
    } else if cfg!(unix) {
        std::process::Command::new("uname").arg("-sr").output().ok()
    } else {
        std::process::Command::new("cmd")
            .args(["/C", "ver"])
            .output()
            .ok()
    }?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The npm settings an install uses (`bitx doctor`'s diagnosis: never a credential), then the registry, auth, proxy
/// and TLS lines of each npmrc file read, their secret values masked.
fn npm_registry(root: &Path) -> String {
    let mut out = String::new();
    let t = crate::doctor::Target::local(root);
    if let Ok(r) = crate::doctor::examine(crate::doctor::NPM_REGISTRY, &t) {
        for l in r
            .data
            .as_ref()
            .and_then(|d| d["settings"].as_array().cloned())
            .unwrap_or_default()
        {
            if let Some(l) = l.as_str() {
                out.push_str(l);
                out.push('\n');
            }
        }
        if !r.symptoms.is_empty() {
            out.push_str(&format!("problems: {}\n", r.symptoms));
        }
    }
    let regs = crate::install::registry::Registries::load(root, None);
    for (file, exists) in &regs.npm_config().files {
        if !exists {
            continue;
        }
        out.push_str(&format!("\n# {file}\n"));
        // (a source is named `<what> <path>`: the path is the part after a space that's a file)
        let path = std::iter::once(0)
            .chain(file.match_indices(' ').map(|(i, _)| i + 1))
            .map(|i| &file[i..])
            .find(|p| Path::new(p).is_file());
        let Some(text) = path.and_then(|p| std::fs::read_to_string(p).ok()) else {
            continue;
        };
        for line in text.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
                continue;
            }
            let key = l
                .split('=')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let wanted = [
                "registry",
                "auth",
                "token",
                "proxy",
                "ssl",
                "cafile",
                "ca",
                "cert",
                "always-auth",
                "username",
                "password",
                "noproxy",
                "network",
            ]
            .iter()
            .any(|w| key.contains(w));
            if !wanted {
                continue;
            }
            let shown = match l.split_once('=') {
                Some((k, _)) if is_secret_npmrc_key(k) => format!("{}={}", k.trim(), redact::MASK),
                _ => redact::text(l),
            };
            out.push_str(&shown);
            out.push('\n');
        }
    }
    out
}

/// An npmrc key whose value is a credential: `_auth`, `_authToken`, `_password`, `password`, `token`, `certfile`'s key.
fn is_secret_npmrc_key(k: &str) -> bool {
    let k = k.trim().to_ascii_lowercase();
    let last = k.rsplit(':').next().unwrap_or(&k);
    matches!(
        last,
        "_auth" | "_authtoken" | "_password" | "password" | "token" | "keyfile" | "key"
    ) || last.contains("token")
        || last.contains("secret")
}

/// The bitx processes and everything they started, and the Node processes working on this workspace or in ~/.bitx:
/// pid, parent, age, command (shortened, masked). Nothing else running on the machine.
fn processes(root: Option<&Path>) -> String {
    #[cfg(unix)]
    {
        let Ok(out) = std::process::Command::new("ps")
            .args(["-axo", "pid=,ppid=,etime=,command="])
            .stdin(std::process::Stdio::null())
            .output()
        else {
            return "(ps didn't run)\n".into();
        };
        let table: Vec<PsLine> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(PsLine::parse)
            .collect();
        let mut lines = vec![format!("{:>7} {:>7} {:>12}  command", "pid", "ppid", "age")];
        let roots: Vec<String> = root
            .map(|r| r.display().to_string())
            .into_iter()
            .chain([crate::platform::bitx_dir().display().to_string()])
            .collect();
        for p in shown_processes(&table, &roots) {
            let args: Vec<String> = p.command.split_whitespace().map(String::from).collect();
            let shown = redact::args(&args).join(" ");
            let shown: String = if shown.chars().count() > 200 {
                format!("{}…", shown.chars().take(200).collect::<String>())
            } else {
                shown
            };
            lines.push(format!("{:>7} {:>7} {:>12}  {shown}", p.pid, p.ppid, p.age));
        }
        lines.join("\n") + "\n"
    }
    #[cfg(not(unix))]
    {
        let _ = root;
        "(the process list is collected on macOS and Linux)\n".into()
    }
}

/// A line of `ps -axo pid=,ppid=,etime=,command=`.
#[derive(Clone, Debug, PartialEq)]
struct PsLine {
    pid: u32,
    ppid: u32,
    age: String,
    command: String,
}

impl PsLine {
    fn parse(l: &str) -> Option<PsLine> {
        let mut parts = l.split_whitespace();
        let pid = parts.next()?.parse().ok()?;
        let ppid = parts.next()?.parse().ok()?;
        let age = parts.next()?.to_string();
        let command = parts.collect::<Vec<_>>().join(" ");
        (!command.is_empty()).then_some(PsLine {
            pid,
            ppid,
            age,
            command,
        })
    }

    fn program(&self) -> &str {
        let prog = self.command.split_whitespace().next().unwrap_or("");
        prog.rsplit('/').next().unwrap_or(prog)
    }
}

/// The processes a report lists: every bitx (or bit) process and its descendants, and the Node processes whose
/// command line names a path under `roots` (the workspace, ~/.bitx).
fn shown_processes<'a>(table: &'a [PsLine], roots: &[String]) -> Vec<&'a PsLine> {
    let mut keep: std::collections::HashSet<u32> = table
        .iter()
        .filter(|p| matches!(p.program(), "bit" | "bitx" | "bit.exe" | "bitx.exe"))
        .map(|p| p.pid)
        .collect();
    loop {
        let before = keep.len();
        for p in table {
            if keep.contains(&p.ppid) {
                keep.insert(p.pid);
            }
        }
        if keep.len() == before {
            break;
        }
    }
    table
        .iter()
        .filter(|p| {
            keep.contains(&p.pid)
                || (matches!(p.program(), "node" | "node.exe")
                    && roots
                        .iter()
                        .any(|r| !r.is_empty() && p.command.contains(r.as_str())))
        })
        .collect()
}

/// The lock files bitx uses for this workspace and its runtime: each one's holder (the pid in it, alive or not),
/// whether it's locked now, and its age.
fn locks(root: Option<&Path>) -> String {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(root) = root {
        paths.push(root.join("node_modules").join(".bitx-install.lock"));
        for scope in [root.join(".bit"), root.join(".git").join("bit")] {
            for f in [
                ".bitx-background.lock",
                ".bitx-api-refresh.lock",
                ".bitx-export.lock",
                ".bitx-journal.lock",
            ] {
                paths.push(scope.join(f));
            }
        }
        if let Ok(ws) = crate::workspace::Workspace::find(root) {
            paths.push(crate::build_pipeline::capsules_root(&ws).with_extension("lock"));
        }
    }
    for dir in [
        crate::platform::bitx_dir().join("runtime"),
        crate::platform::bitx_dir(),
    ] {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().ends_with(".lock") {
                paths.push(e.path());
            }
        }
    }
    let mut lines = Vec::new();
    for p in paths.into_iter().filter(|p| p.is_file()) {
        let holder = super::lock::holder(&p);
        let age = std::fs::metadata(&p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map(super::human)
            .unwrap_or_else(|| "?".into());
        // locked now (flock): asked without waiting, and let go at once
        let locked = std::fs::File::open(&p).ok().map(|f| match f.try_lock() {
            Ok(()) => "free",
            Err(std::fs::TryLockError::WouldBlock) => "locked",
            Err(_) => "?",
        });
        let holder = match holder {
            Some(pid) if super::lock::alive(pid) => format!("pid {pid} (running)"),
            Some(pid) => format!("pid {pid} (not running)"),
            None => "no pid".into(),
        };
        lines.push(format!(
            "{}  {}  {holder}  modified {age} ago",
            p.display(),
            locked.unwrap_or("?")
        ));
    }
    if lines.is_empty() {
        return "(no lock files)\n".into();
    }
    lines.join("\n") + "\n"
}

/// Free space where bitx writes: the workspace, ~/.bitx, the package store, the temp directory.
fn disk(root: Option<&Path>) -> String {
    let mut dirs: Vec<(&str, PathBuf)> = vec![
        ("~/.bitx", crate::platform::bitx_dir()),
        ("store", crate::platform::store_dir()),
        ("temp", std::env::temp_dir()),
    ];
    if let Some(r) = root {
        dirs.insert(0, ("workspace", r.to_path_buf()));
    }
    let mut out = String::new();
    for (what, d) in dirs {
        let free = free_space(&d)
            .map(|(free, total)| {
                format!(
                    "{:.1} GB free of {:.1} GB",
                    free as f64 / 1e9,
                    total as f64 / 1e9
                )
            })
            .unwrap_or_else(|| "unknown".into());
        out.push_str(&format!("{what:<10} {}  {free}\n", d.display()));
    }
    out
}

/// (free bytes, total bytes) of the file system `dir` is on (the nearest existing ancestor's).
fn free_space(dir: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let existing = dir.ancestors().find(|d| d.exists())?;
        let c = std::ffi::CString::new(existing.as_os_str().as_bytes()).ok()?;
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
            return None;
        }
        let frsize = s.f_frsize as u64;
        Some((s.f_bavail as u64 * frsize, s.f_blocks as u64 * frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_commands_are_cut_at_a_header() {
        let d = std::env::temp_dir().join(format!("bitx-report-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let log = d.join("bitx.log");
        let mut text = String::new();
        for i in 0..5 {
            text.push_str(&format!(
                "\n[{}] bitx status (pid {i})\n       0 ms [{i}]  line {i}\n",
                1000 + i
            ));
        }
        std::fs::write(&log, &text).unwrap();
        let last = last_commands(&log, 2);
        assert!(
            last.starts_with("[1003] bitx status")
                && last.contains("line 4")
                && !last.contains("line 2"),
            "{last}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn npmrc_secrets_are_recognised() {
        assert!(is_secret_npmrc_key("//registry.npmjs.org/:_authToken"));
        assert!(is_secret_npmrc_key("_auth") && is_secret_npmrc_key("//r/:_password"));
        assert!(!is_secret_npmrc_key("registry") && !is_secret_npmrc_key("@scope:registry"));
    }

    #[test]
    fn only_bitx_its_descendants_and_the_workspaces_node_processes_are_listed() {
        let t: Vec<PsLine> = [
            "10 1 01:00 /usr/local/bin/bitx install",
            "11 10 00:50 /usr/local/bin/node /tmp/bitx-env-host.cjs",
            "12 11 00:10 sh -c tsc",
            "20 1 05:00 /usr/local/bin/node /home/u/other-project/server.js --secret-flag",
            "21 1 05:00 /usr/local/bin/node /home/u/ws/node_modules/.bin/vite",
            "30 1 09:00 /Applications/Slack.app/Contents/MacOS/Slack",
        ]
        .iter()
        .filter_map(|l| PsLine::parse(l))
        .collect();
        let pids: Vec<u32> = shown_processes(&t, &["/home/u/ws".into(), "/home/u/.bitx".into()])
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(pids, vec![10, 11, 12, 21]);
    }

    #[test]
    fn report_names() {
        assert_eq!(file_name("", 7), PathBuf::from("bitx-report-7.tar.gz"));
        assert_eq!(file_name("out/r", 7), PathBuf::from("out/r.tar.gz"));
        assert_eq!(file_name("r.tgz", 7), PathBuf::from("r.tgz"));
    }
}
