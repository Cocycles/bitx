//! The bit.cloud account (legacy cloud aspect): `whoami`, `login` (the browser flow with a local callback, the token
//! saved in the OS credential store - see keychain.rs - and the username in Bit's global config, npm's registry config for the user's organizations), `logout`, and the
//! global config itself (`bitx config`).

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::json;

use crate::remote::GlobalConfig;

const TOKEN_KEY: &str = "user.token";
const NAME_KEY: &str = "user.name";
/// legacy CloudMain.DEFAULT_PORT
const LOGIN_PORT: u16 = 8888;
/// legacy CloudMain.PRESET_ORGS: scopes npm resolves from bit.cloud's registry for everyone
const PRESET_ORGS: [&str; 5] = ["bitdev", "teambit", "bitdesign", "frontend", "backend"];

/// The logged-in user: bit.cloud's answer, else the username saved at login. None without a token.
pub fn whoami() -> Result<Option<String>> {
    let cfg = GlobalConfig::load();
    if cfg.token().is_none() {
        return Ok(None);
    }
    let me = crate::impact::symphony("query GET_ME { me { username } }", json!({}))
        .ok()
        .and_then(|d| d["me"]["username"].as_str().map(String::from));
    Ok(me.or_else(|| cfg.get(NAME_KEY)))
}

/// Removes the token from wherever it is (the OS store and the config file; the legacy CLI's login, read as a fallback,
/// is ignored from then on), this machine's signing key, and the
/// saved username.
pub fn logout() -> Result<()> {
    // the legacy CLI's login is read as a fallback, and its files are never written: remember that this one logged out
    if let Some(t) = GlobalConfig::legacy_login_token() {
        GlobalConfig::write(
            crate::remote::LEGACY_LOGGED_OUT_KEY,
            Some(&crate::remote::token_fingerprint(&t)),
        )?;
    }
    crate::keychain::delete_token()?;
    crate::device::delete_key()?;
    GlobalConfig::write(TOKEN_KEY, None)?;
    GlobalConfig::write(NAME_KEY, None)
}

/// Saves a login's token: in the OS credential store, the config file's plain-text copy removed - else (no store, or
/// it refused) in the config file.
fn save_token(token: &str) -> Result<()> {
    match crate::keychain::set_token(token) {
        Ok(()) => GlobalConfig::write(TOKEN_KEY, None),
        Err(e) => {
            if crate::keychain::enabled() {
                crate::progress::log(&format!("login: the OS credential store refused the token ({e}); saved in the config file"));
            }
            GlobalConfig::write(TOKEN_KEY, Some(token))
        }
    }
}

pub struct LoginOptions {
    pub port: Option<u16>,
    /// print the URL instead of opening a browser
    pub no_browser: bool,
    /// leave npm's config (~/.npmrc) alone
    pub skip_config_update: bool,
    pub machine_name: Option<String>,
    /// log in again even when logged in already (a new token)
    pub refresh_token: bool,
}

/// ~/.npmrc has a token for bit.cloud's registry other than the one Bit's config saved: installs send that one.
pub fn npmrc_token_differs() -> bool {
    let cfg = GlobalConfig::load();
    let Some(saved) = cfg.token() else {
        return false;
    };
    let registry = cfg
        .get("registry_url")
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| format!("https://node-registry.{}", cfg.cloud_domain()));
    let key = format!(
        "//{}/:_authToken",
        registry
            .trim_end_matches('/')
            .split("://")
            .nth(1)
            .unwrap_or(&registry)
    );
    let npmrc =
        std::fs::read_to_string(crate::platform::home_dir().join(".npmrc")).unwrap_or_default();
    npmrc
        .lines()
        .filter_map(|l| l.split_once('='))
        .any(|(k, v)| k.trim() == key && v.trim().trim_matches('"') != saved)
}

pub struct LoginResult {
    pub username: Option<String>,
    /// the registry lines written to ~/.npmrc
    pub npmrc: Vec<String>,
}

/// The login URL to open, and the listener waiting for bit.cloud's redirect with the token.
pub struct PendingLogin {
    pub url: String,
    listener: TcpListener,
    client_id: String,
    /// this login's signing key (its public key is in the URL), kept once the token arrives
    device_key: p256::ecdsa::SigningKey,
}

/// Starts the local callback (port 8888, or the next free one) and builds bit.cloud's login URL for it.
pub fn start_login(opts: &LoginOptions) -> Result<PendingLogin> {
    let first = opts.port.unwrap_or(LOGIN_PORT);
    let listener = (first..first.saturating_add(20))
        .find_map(|p| TcpListener::bind(("127.0.0.1", p)).ok())
        .ok_or_else(|| anyhow!("no free port from {first} for the login callback"))?;
    let port = listener.local_addr()?.port();
    let client_id = uuid::Uuid::new_v4().to_string();
    let domain = GlobalConfig::load().cloud_domain();
    let host = opts.machine_name.clone().unwrap_or_else(hostname);
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        o => o,
    };
    // binding the token to this machine (device.rs): its id, and the public key of the key its requests are signed with
    let device_key = crate::device::generate_key();
    let mut params = vec![
        ("port", port.to_string()),
        ("clientId", client_id.clone()),
        ("responseType", "token".into()),
        ("deviceName", host),
        ("os", os.into()),
    ];
    if let Some(id) = crate::device::machine_id() {
        params.push(("machineId", id));
    }
    params.push(("devicePublicKey", crate::device::public_key(&device_key)?));
    params.push(("deviceKeyAlg", crate::device::KEY_ALG.into()));
    let query: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencode(v)))
        .collect();
    Ok(PendingLogin {
        url: format!("https://{domain}/bit-login?{}", query.join("&")),
        listener,
        client_id,
        device_key,
    })
}

impl PendingLogin {
    /// Waits for the browser's redirect (`/?token=…&username=…`), saves the token and username, answers the
    /// browser, and updates ~/.npmrc for bit.cloud's registry.
    pub fn finish(self, opts: &LoginOptions) -> Result<LoginResult> {
        loop {
            let (mut stream, _) = self.listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(30)))?;
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line)?;
            // GET /?token=…&username=…&clientId=…&redirectUri=… HTTP/1.1
            let target = line.split_whitespace().nth(1).unwrap_or("/");
            let Some(query) = target.strip_prefix("/?") else {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            };
            let params: Vec<(String, String)> = query
                .split('&')
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (k.to_string(), urldecode(v)))
                .collect();
            let get = |k: &str| {
                params
                    .iter()
                    .find(|(pk, _)| pk == k)
                    .map(|(_, v)| v.clone())
            };
            let Some(token) = get("token").filter(|t| !t.is_empty()) else {
                let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 20\r\nConnection: close\r\n\r\nInvalid token format");
                continue;
            };
            if get("clientId").is_some_and(|c| c != self.client_id) {
                let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 12\r\nConnection: close\r\n\r\nLogin failed");
                continue;
            }
            let username = get("username").filter(|u| !u.is_empty());
            // the key first: a token saved without the key it's bound to couldn't sign a request
            crate::device::save_key(&self.device_key)?;
            save_token(&token)?;
            if let Some(u) = &username {
                GlobalConfig::write(NAME_KEY, Some(u))?;
            }
            let response = match get("redirectUri").filter(|u| u.starts_with("http")) {
                Some(u) => format!("HTTP/1.1 302 Found\r\nLocation: {u}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                None => "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 16\r\nConnection: close\r\n\r\nLogin successful".to_string(),
            };
            let _ = stream.write_all(response.as_bytes());
            let npmrc = if opts.skip_config_update {
                Vec::new()
            } else {
                update_npmrc(&token, username.as_deref()).unwrap_or_default()
            };
            return Ok(LoginResult { username, npmrc });
        }
    }
}

/// ~/.npmrc for bit.cloud's registry (legacy updateNpmConfig): the preset orgs', the user's organizations' and the
/// user's own scope resolve from it, with the token. Other lines stay.
fn update_npmrc(token: &str, username: Option<&str>) -> Result<Vec<String>> {
    let cfg = GlobalConfig::load();
    let registry = cfg
        .get("registry_url")
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| format!("https://node-registry.{}", cfg.cloud_domain()));
    let host = registry
        .trim_end_matches('/')
        .split("://")
        .nth(1)
        .unwrap_or(&registry)
        .to_string();
    let orgs: Vec<String> = crate::impact::symphony(
        "query GET_USER_ORGANIZATIONS { getUserOrganizations { name } }",
        json!({}),
    )
    .ok()
    .and_then(|d| d["getUserOrganizations"].as_array().cloned())
    .unwrap_or_default()
    .iter()
    .filter_map(|o| o["name"].as_str().map(String::from))
    .collect();
    let mut scopes: Vec<String> = PRESET_ORGS
        .iter()
        .map(|s| s.to_string())
        .chain(orgs)
        .chain(username.map(String::from))
        .collect();
    scopes.sort();
    scopes.dedup();
    let mut entries: Vec<(String, String)> = scopes
        .iter()
        .map(|o| (format!("@{o}:registry"), registry.clone()))
        .collect();
    entries.push((format!("//{host}/:_authToken"), token.to_string()));
    let path = crate::platform::home_dir().join(".npmrc");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = existing
        .lines()
        .filter(|l| {
            !entries
                .iter()
                .any(|(k, _)| l.split_once('=').is_some_and(|(lk, _)| lk.trim() == k))
        })
        .map(String::from)
        .collect();
    lines.extend(entries.iter().map(|(k, v)| format!("{k}={v}")));
    std::fs::write(&path, lines.join("\n") + "\n")?;
    // what was written, the token masked
    Ok(entries
        .iter()
        .map(|(k, v)| {
            if k.ends_with("_authToken") {
                format!("{k}=***")
            } else {
                format!("{k}={v}")
            }
        })
        .collect())
}

/// `bitx config` listing: values of secret-looking keys masked.
/// `pairs` sorted by key, secrets (tokens, passwords) masked - for printing.
pub fn config_for_display(mut pairs: Vec<(String, String)>) -> Vec<(String, String)> {
    pairs.sort();
    pairs
        .into_iter()
        .map(|(k, v)| (k.clone(), if is_secret(&k) { mask(&v) } else { v }))
        .collect()
}

/// legacy ConfigStoreAspect's id: the workspace.jsonc key holding the workspace's configs (`config set --local-track`)
const CONFIG_STORE_ASPECT: &str = "teambit.harmony/config-store";

/// Where a config lives (legacy's config-store origins): the global config file, the workspace's workspace.jsonc
/// (`--local-track`) or the local scope's scope.json (`--local`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConfigOrigin {
    Global,
    Workspace,
    Scope,
}

impl ConfigOrigin {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "global" => Ok(Self::Global),
            "workspace" => Ok(Self::Workspace),
            "scope" => Ok(Self::Scope),
            other => bail!("unknown config origin \"{other}\": use scope, workspace or global"),
        }
    }
}

/// The keys and values of one origin, as stored. The local origins are empty outside a workspace.
pub fn config_store_list(
    origin: ConfigOrigin,
    ws: Option<&crate::workspace::Workspace>,
) -> Result<Vec<(String, String)>> {
    let as_pairs = |v: Option<&serde_json::Value>| -> Vec<(String, String)> {
        v.and_then(|v| v.as_object())
            .into_iter()
            .flatten()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.as_str()
                        .map(String::from)
                        .unwrap_or_else(|| v.to_string()),
                )
            })
            .collect()
    };
    Ok(match (origin, ws) {
        (ConfigOrigin::Global, _) => GlobalConfig::load().all(),
        (_, None) => Vec::new(),
        (ConfigOrigin::Workspace, Some(ws)) => {
            let src = std::fs::read_to_string(ws.root.join(crate::workspace::WORKSPACE_JSONC))
                .unwrap_or_default();
            let v = if src.trim().is_empty() {
                serde_json::Value::Null
            } else {
                crate::workspace::jsonc::parse(&src)?
            };
            as_pairs(v.get(CONFIG_STORE_ASPECT))
        }
        (ConfigOrigin::Scope, Some(ws)) => {
            let sj = crate::repo::read_json_opt(&ws.scope_path.join("scope.json"))?
                .unwrap_or(serde_json::Value::Null);
            as_pairs(sj.get("config"))
        }
    })
}

/// Every config with the local ones layered over the global (legacy's configGetter: global, then workspace, then
/// scope - a later origin wins).
pub fn config_list_layered(
    ws: Option<&crate::workspace::Workspace>,
) -> Result<Vec<(String, String)>> {
    let mut all: Vec<(String, String)> = Vec::new();
    for origin in [
        ConfigOrigin::Global,
        ConfigOrigin::Workspace,
        ConfigOrigin::Scope,
    ] {
        for (k, v) in config_store_list(origin, ws)? {
            match all.iter_mut().find(|(key, _)| *key == k) {
                Some(slot) => slot.1 = v,
                None => all.push((k, v)),
            }
        }
    }
    Ok(all)
}

/// A config's value: `BIT_CONFIG_<KEY>` first, then the scope's, the workspace's and the global one.
pub fn config_get_layered(
    key: &str,
    ws: Option<&crate::workspace::Workspace>,
) -> Result<Option<String>> {
    // the token's environment variables: BIT_CLOUD_TOKEN, then BIT_CONFIG_USER_TOKEN (remote::env_token)
    if key == TOKEN_KEY {
        if let Some((t, _)) = crate::remote::env_token() {
            return Ok(Some(t));
        }
    }
    let env_key = format!("BIT_CONFIG_{}", key.replace('.', "_").to_uppercase());
    if let Ok(v) = std::env::var(env_key) {
        return Ok(Some(v));
    }
    Ok(config_list_layered(ws)?
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v))
}

/// Saves a config in an origin; the local origins need a workspace.
pub fn config_set_in(
    origin: ConfigOrigin,
    key: &str,
    value: &str,
    ws: Option<&crate::workspace::Workspace>,
) -> Result<()> {
    if key.trim().is_empty() {
        bail!("a config key is required");
    }
    write_local(origin, key, Some(value), ws)
}

/// Deletes a config from the given origin, or from the first origin holding it (global, workspace, scope - legacy's
/// order); a key no origin has is no error.
pub fn config_del_in(
    key: &str,
    origin: Option<ConfigOrigin>,
    ws: Option<&crate::workspace::Workspace>,
) -> Result<()> {
    let origin = match origin {
        Some(o) => o,
        None => {
            let mut found = None;
            for o in [
                ConfigOrigin::Global,
                ConfigOrigin::Workspace,
                ConfigOrigin::Scope,
            ] {
                if config_store_list(o, ws)?.iter().any(|(k, _)| k == key) {
                    found = Some(o);
                    break;
                }
            }
            match found {
                Some(o) => o,
                None => return Ok(()),
            }
        }
    };
    write_local(origin, key, None, ws)
}

/// Sets (`Some`) or deletes (`None`) a key in one origin's file, the rest of the file as written.
fn write_local(
    origin: ConfigOrigin,
    key: &str,
    value: Option<&str>,
    ws: Option<&crate::workspace::Workspace>,
) -> Result<()> {
    let ws = match (origin, ws) {
        (ConfigOrigin::Global, _) => return GlobalConfig::write(key, value),
        (_, Some(ws)) => ws,
        (o, None) => bail!(
            "unable to set config, \"{}\" origin is missing",
            if o == ConfigOrigin::Scope {
                "scope"
            } else {
                "workspace"
            }
        ),
    };
    match origin {
        ConfigOrigin::Workspace => {
            let path = ws.root.join(crate::workspace::WORKSPACE_JSONC);
            let src = std::fs::read_to_string(&path).unwrap_or_else(|_| "{}\n".into());
            let out = match value {
                Some(v) => {
                    crate::workspace::jsonc::set_string(&src, &[CONFIG_STORE_ASPECT, key], v)?
                }
                None => crate::workspace::jsonc::remove_key(&src, &[CONFIG_STORE_ASPECT, key])?.0,
            };
            if out != src {
                std::fs::write(&path, out)?;
            }
        }
        _ => {
            let path = ws.scope_path.join("scope.json");
            let mut sj = crate::repo::read_json_opt(&path)?.unwrap_or_else(|| json!({}));
            let obj = sj
                .as_object_mut()
                .ok_or_else(|| anyhow!("scope.json is malformed"))?;
            match value {
                Some(v) => {
                    let conf = obj.entry("config").or_insert_with(|| json!({}));
                    conf.as_object_mut()
                        .ok_or_else(|| anyhow!("scope.json's config isn't an object"))?
                        .insert(key.to_string(), v.into());
                }
                None => {
                    if let Some(conf) = obj.get_mut("config").and_then(|c| c.as_object_mut()) {
                        if conf.shift_remove(key).is_none() {
                            return Ok(());
                        }
                    }
                }
            }
            std::fs::write(&path, crate::json::stringify_indent(&sj, 4)?)?;
        }
    }
    Ok(())
}

fn is_secret(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    ["token", "password", "secret", "key"]
        .iter()
        .any(|s| k.contains(s))
        && k != "analytics_id"
}

fn mask(v: &str) -> String {
    if v.len() <= 8 {
        "***".into()
    } else {
        format!("{}…{} (hidden)", &v[..4], &v[v.len() - 4..])
    }
}

fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "bitx".into())
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn urldecode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(
                    std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""),
                    16,
                ) {
                    Ok(b) => {
                        out.push(b);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn url_codec() {
        assert_eq!(
            super::urlencode("home & away #1"),
            "home%20%26%20away%20%231"
        );
        assert_eq!(
            super::urldecode("home%20%26%20away%20%231"),
            "home & away #1"
        );
        assert_eq!(super::urldecode("a+b%2"), "a b%2");
    }
}
