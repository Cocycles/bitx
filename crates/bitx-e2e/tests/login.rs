//! `bitx login` when logged in already (legacy `bit login` asks to re-login, `--refresh-token` forces it): without a
//! terminal it says how to refresh, and points out a ~/.npmrc token for bit.cloud's registry other than the saved one
//! (installs send that one); `--refresh-token` runs the login flow - the browser's redirect to the local callback
//! saves the new token and writes it to ~/.npmrc.
//!
//! bit.cloud is never reached: `symphony_url` points at a closed port, so `whoami` falls back to the saved username,
//! and the test plays the browser's redirect itself.

use crate::common;

use common::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};

const NPMRC_KEY: &str = "//node-registry.bit.cloud/:_authToken";

fn logged_in(h: &Helper) {
    h.bit("config set user.token old-token");
    h.bit("config set user.name someone");
    h.bit("config set symphony_url http://127.0.0.1:9");
}

fn npmrc(h: &Helper) -> std::path::PathBuf {
    h.root.join("home").join(".npmrc")
}

#[test]
fn already_logged_in_without_a_terminal_says_how_to_refresh() {
    let h = Helper::new();
    logged_in(&h);
    let out = h.bit("login");
    assert!(out.contains("already logged in as someone"), "{out}");
    assert!(out.contains("bitx login --refresh-token"), "{out}");
    assert!(!out.contains("another token"), "{out}");
    // a stale ~/.npmrc token for bit.cloud's registry is pointed out
    std::fs::write(npmrc(&h), format!("{NPMRC_KEY}=stale-token\n")).unwrap();
    let out = h.bit("login");
    assert!(out.contains("~/.npmrc has another token for bit.cloud's registry"), "{out}");
}

#[test]
fn refresh_token_logs_in_again_and_updates_npmrc() {
    let h = Helper::new();
    logged_in(&h);
    std::fs::write(npmrc(&h), format!("registry=https://registry.npmjs.org/\n{NPMRC_KEY}=stale-token\n")).unwrap();
    let home = h.root.join("home");
    let mut child = Command::new(bin())
        .current_dir(&h.ws)
        .args(["login", "--refresh-token", "--no-browser", "--port", "18899"])
        .env("HOME", &home).env("USERPROFILE", &home).env("LOCALAPPDATA", home.join("AppData").join("Local"))
        .env("CI", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // the printed login URL: its port and clientId, every parameter kept (`&`-joined)
    let mut lines = BufReader::new(child.stdout.take().unwrap());
    let url = loop {
        let mut line = String::new();
        assert!(lines.read_line(&mut line).unwrap() > 0, "no login URL printed");
        if let Some(i) = line.find("https://") {
            break line[i..].trim().to_string();
        }
    };
    let param = |k: &str| url.split(['?', '&']).find_map(|kv| kv.strip_prefix(&format!("{k}="))).map(String::from);
    let port = param("port").unwrap_or_else(|| panic!("no port in {url}"));
    let client_id = param("clientId").unwrap_or_else(|| panic!("no clientId in {url}"));
    assert_eq!(param("responseType").as_deref(), Some("token"), "{url}");
    // the browser's redirect with the new token
    let mut s = TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).unwrap();
    write!(s, "GET /?token=new-token&username=someone&clientId={client_id} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut answer = String::new();
    s.read_to_string(&mut answer).unwrap();
    assert!(answer.contains("Login successful"), "{answer}");
    let status = child.wait().unwrap();
    let mut rest = String::new();
    lines.read_to_string(&mut rest).unwrap();
    assert!(status.success(), "{rest}");
    assert!(rest.contains("logged in as someone"), "{rest}");
    assert_eq!(h.bit("config get user.token").trim(), "new-token");
    let npmrc = std::fs::read_to_string(npmrc(&h)).unwrap();
    assert!(npmrc.contains(&format!("{NPMRC_KEY}=new-token")) && !npmrc.contains("stale-token"), "{npmrc}");
    assert!(npmrc.contains("registry=https://registry.npmjs.org/"), "other lines stay: {npmrc}");
    // the token's files readable by the user alone: the config, and ~/.npmrc (written 0644 above) as npm writes it
    #[cfg(unix)]
    {
        assert_eq!(mode(&config_json(&h)), 0o600);
        assert_eq!(mode(&home.join(".npmrc")), 0o600);
    }
}

#[cfg(unix)]
fn mode(p: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap_or_else(|e| panic!("{}: {e}", p.display())).permissions().mode() & 0o777
}

fn config_json(h: &Helper) -> std::path::PathBuf {
    h.root.join("home").join("Library").join("Caches").join("Bitx").join("config").join("config.json")
}

/// The token in bitx's config is readable by the user alone: the file 0600 in a 0700 directory - and a file an
/// earlier bitx left 0644 is 0600 after the next write.
#[test]
#[cfg(unix)]
fn the_saved_token_is_readable_by_the_user_alone() {
    use std::os::unix::fs::PermissionsExt;
    let h = Helper::new();
    let config = config_json(&h);
    // (an earlier command may have made the directory: a new one is 0700)
    let dir_existed = config.parent().unwrap().exists();
    h.bit("config set user.token fake-token");
    assert_eq!(mode(&config), 0o600);
    if !dir_existed {
        assert_eq!(mode(config.parent().unwrap()), 0o700);
    }
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o644)).unwrap();
    h.bit("config set user.name someone");
    assert_eq!(mode(&config), 0o600);
    assert_eq!(h.bit("config get user.token").trim(), "fake-token", "the other keys stay");
    h.bit("config del user.token");
    assert_eq!(mode(&config), 0o600);
}

/// The legacy CLI's login is read as a fallback, and its files are never written: `bitx logout` logs out of it all
/// the same (that token is ignored from then on), the legacy CLI stays logged in, and a new legacy login counts again.
#[test]
#[cfg(not(windows))] // (the globals live under %LOCALAPPDATA% there)
fn logout_ignores_the_legacy_login_it_logged_out_of() {
    let h = Helper::new();
    let legacy = h.root.join("home").join("Library").join("Caches").join("Bit").join("config").join("config.json");
    let write_legacy = |token: &str| {
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, format!(r#"{{"user.token": "{token}", "user.name": "someone"}}"#)).unwrap();
    };
    write_legacy("legacy-token");
    h.bit("config set symphony_url http://127.0.0.1:9");
    let out = h.bit("whoami");
    assert!(out.contains("logged in as someone"), "the legacy login counts: {out}");

    h.bit("logout");
    let out = h.fails("whoami");
    assert!(out.contains("not logged in"), "{out}");
    assert!(std::fs::read_to_string(&legacy).unwrap().contains("legacy-token"), "the legacy CLI's file is left alone");
    let cfg = std::fs::read_to_string(h.root.join("home").join("Library").join("Caches").join("Bitx").join("config").join("config.json")).unwrap_or_default();
    assert!(!cfg.contains("legacy-token"), "only a fingerprint is stored: {cfg}");

    // a new legacy login (another token) counts again (bit.cloud is unreachable here: whoami shows the saved username,
    // which logout removed)
    write_legacy("new-legacy-token");
    h.bit("config set user.name someone");
    let out = h.bit("whoami");
    assert!(out.contains("logged in as someone"), "{out}");
}
