//! bitx's global config (`<globals dir>/config/config.json`, `BIT_CONFIG_<KEY>`) and the bit.cloud token the
//! environment, the config file or the OS credential store gives. Below remote: the HTTP plumbing (platform, net,
//! diag) reads it too.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value;

/// bitx's global config (`<globals dir>/config/config.json`): its own, no longer the legacy CLI's - the legacy one is
/// imported once (`config_dir`).
pub struct GlobalConfig {
    values: Value,
}

impl GlobalConfig {
    /// bitx's global directory: `BIT_GLOBALS_DIR`, else ~/Library/Caches/Bitx on macOS and Linux alike; on Windows
    /// %LOCALAPPDATA%\Bitx, else ~/.bitx.
    pub fn dir() -> PathBuf {
        globals_dir("Bitx", ".bitx")
    }

    /// The legacy CLI's global directory (its CACHE_ROOT: ~/Library/Caches/Bit, %LOCALAPPDATA%\Bit, else ~/.bit):
    /// imported from once, and where its own files (debug.log, global scope, capsules) are.
    pub fn legacy_dir() -> PathBuf {
        globals_dir("Bit", ".bit")
    }

    /// `<globals dir>/config`. Its first use in a process imports the legacy CLI's config when bitx has none yet.
    pub fn config_dir() -> PathBuf {
        static IMPORTED: std::sync::Once = std::sync::Once::new();
        let dir = Self::dir().join("config");
        IMPORTED.call_once(|| {
            if let Err(e) = import_legacy_config(&dir) {
                crate::progress::log(&format!("config: importing the legacy CLI's config failed: {e:#}"));
            }
        });
        dir
    }

    pub fn load() -> Self {
        let path = Self::config_dir().join("config.json");
        let values = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
        Self { values }
    }

    /// The config as it is on disk, nothing imported or moved (for `main`'s first moments, before any thread starts):
    /// bitx's file, else - not imported yet - the legacy CLI's, which the import would bring over.
    pub fn load_without_import() -> Self {
        let read = |dir: PathBuf| std::fs::read(dir.join("config").join("config.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let values = read(Self::dir()).or_else(|| read(Self::legacy_dir())).unwrap_or(Value::Null);
        Self { values }
    }

    /// `BIT_CONFIG_<KEY>` (dots → underscores, upper-cased) overrides the file, like the legacy CLI. `user.token`
    /// is the token from the environment first (`env_token`: BIT_CLOUD_TOKEN, then BIT_CONFIG_USER_TOKEN).
    pub fn get(&self, key: &str) -> Option<String> {
        if key == TOKEN_KEY {
            if let Some((t, _)) = env_token() {
                return Some(t);
            }
        }
        let env_key = format!("BIT_CONFIG_{}", key.replace('.', "_").to_uppercase());
        if let Ok(v) = std::env::var(env_key) {
            return Some(v);
        }
        self.values[key].as_str().map(String::from)
    }

    /// The bit.cloud token: the environment's (`env_token`: `--token`, BIT_CLOUD_TOKEN, BIT_CONFIG_USER_TOKEN), else
    /// the config file's `user.token` (set explicitly with `bitx config set`, or where there's no OS credential
    /// store), else the store `bitx login` saves it in.
    pub fn token(&self) -> Option<String> {
        self.token_with_source().map(|(t, _)| t)
    }

    /// `token`, with where it came from (for messages: never the token itself).
    pub fn token_with_source(&self) -> Option<(String, TokenSource)> {
        let t = env_token().or_else(|| self.login_token().map(|t| (t, TokenSource::Login)));
        // (never in the log, wherever it came from)
        if let Some((t, _)) = &t {
            crate::diag::redact::register(t);
        }
        t
    }

    /// The token in the config file itself (`user.token`), not the environment's or the OS store's: for masking it.
    pub fn file_token(&self) -> Option<String> {
        self.values[TOKEN_KEY].as_str().filter(|t| !t.is_empty()).map(String::from)
    }

    /// The token `bitx login` saved (the config file's `user.token`, the OS store), else the legacy CLI's login -
    /// never the environment's.
    pub fn login_token(&self) -> Option<String> {
        self.values[TOKEN_KEY].as_str().filter(|t| !t.is_empty()).map(String::from).or_else(crate::keychain::token).or_else(|| {
            // (`bitx logout` ignores the legacy login it logged out of: that token, until a new login replaces it)
            Self::legacy_token().filter(|t| self.values[LEGACY_LOGGED_OUT_KEY].as_str() != Some(token_fingerprint(t).as_str()))
        })
    }

    /// The legacy CLI's login token, if any (see [`Self::login_token`]).
    pub fn legacy_login_token() -> Option<String> {
        Self::legacy_token()
    }

    /// The legacy CLI's login: `user.token` in its config file, read on every use while bitx has no token of its own
    /// (the config was imported once, before that login perhaps; or the store is off after the import moved the
    /// token into it). Read only: the legacy CLI's files are never written. (`BIT_GLOBALS_DIR`: one directory for
    /// both, the file bitx's own config already read.)
    fn legacy_token() -> Option<String> {
        let legacy = Self::legacy_dir().join("config").join("config.json");
        std::fs::read(legacy).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v[TOKEN_KEY].as_str().map(String::from)).filter(|t| !t.is_empty())
    }

    /// Every key and value in the file (as the legacy CLI stores them, all strings).
    pub fn all(&self) -> Vec<(String, String)> {
        self.values.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))).collect()
    }

    /// Sets (`Some`) or deletes (`None`) a key in the file, read fresh so concurrent writers' other keys stay. The
    /// file can hold the token: written owner-only (0600, `platform::write_private`).
    pub fn write(key: &str, value: Option<&str>) -> anyhow::Result<()> {
        write_config_key(&Self::config_dir().join("config.json"), key, value)
    }

    /// bit.cloud's domain (`cloud_domain`, default bit.cloud).
    pub fn cloud_domain(&self) -> String {
        self.get("cloud_domain").filter(|d| !d.is_empty()).unwrap_or_else(|| "bit.cloud".into())
    }

    pub fn symphony_url(&self) -> String {
        if let Some(u) = self.get("symphony_url") {
            return if u.starts_with("http") { u } else { format!("https://{u}") };
        }
        match self.get("cloud_domain").as_deref() {
            None | Some("bit.cloud") => "https://api.v2.bit.cloud".into(),
            Some(d) => format!("https://api.{d}"),
        }
    }
}

/// [`GlobalConfig::write`] to the config file at `path`.
fn write_config_key(path: &std::path::Path, key: &str, value: Option<&str>) -> Result<()> {
    let mut values: serde_json::Map<String, Value> = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    match value {
        Some(v) => {
            values.insert(key.to_string(), Value::String(v.to_string()));
        }
        None => {
            values.shift_remove(key);
        }
    }
    crate::platform::write_private(path, &serde_json::to_vec_pretty(&Value::Object(values))?)
}

const TOKEN_KEY: &str = "user.token";
/// The legacy login `bitx logout` logged out of (a fingerprint of its token, never the token): ignored from then on.
pub const LEGACY_LOGGED_OUT_KEY: &str = "bitx.legacy_login_logged_out";

/// A token's fingerprint (sha256, hex): matches a token without storing it.
pub fn token_fingerprint(token: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}
/// The bit.cloud token's environment variable (CI secrets): wins over the legacy name.
pub const TOKEN_ENV: &str = "BIT_CLOUD_TOKEN";
/// Legacy Bit's `user.token` config as an environment variable: still read, after `TOKEN_ENV`.
pub const LEGACY_TOKEN_ENV: &str = "BIT_CONFIG_USER_TOKEN";

/// `--token` on the command line (it wins over the environment's).
static TOKEN_FLAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Where the bit.cloud token came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenSource {
    Flag,
    BitCloudToken,
    BitConfigUserToken,
    /// `bitx login`'s saved token (the OS store, bitx's config, or the legacy CLI's)
    Login,
}

impl TokenSource {
    /// How a message names it.
    pub fn describe(self) -> &'static str {
        match self {
            TokenSource::Flag => "the --token flag",
            TokenSource::BitCloudToken => "the BIT_CLOUD_TOKEN environment variable",
            TokenSource::BitConfigUserToken => "the BIT_CONFIG_USER_TOKEN environment variable",
            TokenSource::Login => crate::cmds!("this machine's login ({BIT} login)"),
        }
    }
}

fn non_empty_env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.trim().is_empty())
}

/// The token the environment gives: `--token`, else BIT_CLOUD_TOKEN, else BIT_CONFIG_USER_TOKEN (an empty variable -
/// a CI secret that isn't set - counts as unset).
pub fn env_token() -> Option<(String, TokenSource)> {
    if TOKEN_FLAG.load(std::sync::atomic::Ordering::Relaxed) {
        if let Some(t) = non_empty_env(TOKEN_ENV) {
            return Some((t, TokenSource::Flag));
        }
    }
    non_empty_env(TOKEN_ENV).map(|t| (t, TokenSource::BitCloudToken)).or_else(|| non_empty_env(LEGACY_TOKEN_ENV).map(|t| (t, TokenSource::BitConfigUserToken)))
}

/// At the start of a command (before any thread): `--token`'s value as the process's token, and the environment's
/// token under both names, so the processes bitx runs (Bit's runtime reads BIT_CONFIG_USER_TOKEN) get the same one.
pub fn init_token_env(flag: Option<&str>) {
    if let Some(t) = flag.filter(|t| !t.is_empty()) {
        std::env::set_var(TOKEN_ENV, t);
        TOKEN_FLAG.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if let Some(t) = non_empty_env(TOKEN_ENV) {
        std::env::set_var(LEGACY_TOKEN_ENV, t);
    }
}

/// `BIT_GLOBALS_DIR`, else `name` under ~/Library/Caches (macOS and Linux alike, legacy's layout); on Windows under
/// %LOCALAPPDATA%, else `dot_name` in the home dir.
fn globals_dir(name: &str, dot_name: &str) -> PathBuf {
    if let Some(d) = std::env::var_os("BIT_GLOBALS_DIR") {
        return PathBuf::from(d);
    }
    if cfg!(windows) {
        if let Some(d) = std::env::var_os("LOCALAPPDATA").filter(|d| !d.is_empty()) {
            return PathBuf::from(d).join(name);
        }
        return crate::platform::home_dir().join(dot_name);
    }
    crate::platform::home_dir().join("Library").join("Caches").join(name)
}

/// The legacy CLI's global config, brought into bitx's `config_dir` the first time bitx has none: every value
/// (user.name / user.email, cloud domain, `bit config set` values) and the global remotes. The token goes to the OS
/// credential store where there is one (keychain.rs), not into the new file. The legacy files stay as they are, so
/// the legacy CLI stays logged in and configured.
fn import_legacy_config(config_dir: &std::path::Path) -> Result<()> {
    let legacy = GlobalConfig::legacy_dir().join("config");
    // one directory for both (BIT_GLOBALS_DIR), or imported already
    if legacy == config_dir || config_dir.join("config.json").exists() {
        return Ok(());
    }
    let Some(mut values) = std::fs::read(legacy.join("config.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Map<String, Value>>(&b).ok()) else {
        return Ok(());
    };
    crate::platform::create_private_dir_all(config_dir)?;
    if let Some(token) = values.get("user.token").and_then(|t| t.as_str()).filter(|t| !t.is_empty()).map(String::from) {
        if crate::keychain::enabled() {
            match crate::keychain::token() {
                // a login with this bitx already put one there: that one is newer
                Some(_) => {
                    values.shift_remove("user.token");
                }
                None => match crate::keychain::set_token(&token) {
                    Ok(()) => {
                        values.shift_remove("user.token");
                    }
                    // (the store refused: the token stays in the file, as a login would keep it)
                    Err(e) => crate::progress::log(&format!("config: the OS credential store refused the imported token ({e}); kept in the config file")),
                },
            }
        }
    }
    let remotes = legacy.join("global-remotes.json");
    let new_remotes = config_dir.join("global-remotes.json");
    if remotes.is_file() && !new_remotes.exists() {
        // (a remote's URL can carry credentials: owner-only, like the config)
        crate::platform::write_private(&new_remotes, &std::fs::read(&remotes)?)?;
    }
    // written last, through a temporary file, owner-only (it can hold the token): config.json existing is what marks
    // the import done
    crate::platform::write_private(&config_dir.join("config.json"), &serde_json::to_vec_pretty(&Value::Object(values))?)?;
    crate::progress::log(&format!("config: imported the legacy CLI's config from {}", legacy.display()));
    Ok(())
}

/// Who is acting: Bit's `user.name`/`user.email`, then - in CI - the user who started the run, then git's config
/// (like legacy's getConfig).
#[derive(Debug, PartialEq)]
pub struct Identity {
    pub username: Option<String>,
    pub email: Option<String>,
}

impl Identity {
    pub fn load(ws_root: &Path) -> Self {
        let cfg = GlobalConfig::load();
        Self::resolve(cfg.get("user.name"), cfg.get("user.email"), ci_actor(), git_user(ws_root))
    }

    /// Bit's config wins (`BIT_CONFIG_USER_NAME` included). Without it, a CI run is authored by who started it: a
    /// runner's git config, when set, is a bot's (for commit-back), not the pusher. The CI actor comes without git's
    /// email - that email is the bot's - and none of its own: a runner's env has no verified one to publish.
    fn resolve(name: Option<String>, email: Option<String>, ci: Option<String>, git: (Option<String>, Option<String>)) -> Self {
        match (name, ci) {
            (Some(name), _) => Identity { username: Some(name), email: email.or(git.1) },
            (None, Some(actor)) => Identity { username: Some(actor), email },
            (None, None) => Identity { username: git.0, email: email.or(git.1) },
        }
    }
}

/// The user who started this CI run, as the CI provider names them: GitHub Actions `GITHUB_ACTOR`, GitLab CI
/// `GITLAB_USER_LOGIN`. None outside these CIs.
fn ci_actor() -> Option<String> {
    let var = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    if var("GITHUB_ACTIONS").as_deref() == Some("true") {
        return var("GITHUB_ACTOR");
    }
    if var("GITLAB_CI").is_some() {
        return var("GITLAB_USER_LOGIN");
    }
    None
}

/// `[user] name/email` from the repo's `.git/config`, then `~/.gitconfig` (no git process).
fn git_user(ws_root: &Path) -> (Option<String>, Option<String>) {
    let home = crate::platform::home_dir();
    let (mut name, mut email) = (None, None);
    for path in [ws_root.join(".git").join("config"), home.join(".gitconfig")] {
        let Ok(src) = std::fs::read_to_string(&path) else { continue };
        let mut in_user = false;
        for line in src.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_user = line == "[user]";
                continue;
            }
            if !in_user {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let v = v.trim().trim_matches('"').to_string();
                match k.trim() {
                    "name" if name.is_none() => name = Some(v),
                    "email" if email.is_none() => email = Some(v),
                    _ => {}
                }
            }
        }
    }
    (name, email)
}

#[cfg(test)]
mod identity_tests {
    use super::Identity;

    fn s(v: &str) -> Option<String> {
        Some(v.to_string())
    }

    #[test]
    fn bit_config_wins_over_the_ci_actor() {
        let who = Identity::resolve(s("ran"), None, s("octocat"), (s("bot"), s("bot@x.com")));
        assert_eq!(who, Identity { username: s("ran"), email: s("bot@x.com") });
    }

    #[test]
    fn a_ci_run_is_authored_by_its_actor_not_the_runner_git_bot() {
        let who = Identity::resolve(None, None, s("octocat"), (s("github-actions[bot]"), s("41898282+github-actions[bot]@users.noreply.github.com")));
        assert_eq!(who, Identity { username: s("octocat"), email: None });
    }

    #[test]
    fn a_configured_email_stays_with_the_ci_actor() {
        let who = Identity::resolve(None, s("ci@acme.com"), s("octocat"), (None, None));
        assert_eq!(who, Identity { username: s("octocat"), email: s("ci@acme.com") });
    }

    #[test]
    fn outside_ci_git_config_is_the_fallback() {
        let who = Identity::resolve(None, None, None, (s("ran"), s("ran@bit.dev")));
        assert_eq!(who, Identity { username: s("ran"), email: s("ran@bit.dev") });
    }
}

#[cfg(test)]
mod token_store_tests {
    /// A key written to the config: the file owner-only (0600) - an existing 0644 one too - in a 0700 directory it
    /// creates, the other keys kept.
    #[cfg(unix)]
    #[test]
    fn config_writes_are_owner_only_and_keep_other_keys() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let base = std::env::temp_dir().join(format!("bitx-config-perms-{}", uuid::Uuid::new_v4().simple()));
        let file = base.join("config").join("config.json");
        super::write_config_key(&file, "user.name", Some("someone")).unwrap();
        assert_eq!(mode(&base.join("config")), 0o700);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        super::write_config_key(&file, "user.token", Some("fake-token")).unwrap();
        assert_eq!(mode(&file), 0o600);
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(v["user.name"], "someone");
        assert_eq!(v["user.token"], "fake-token");
        super::write_config_key(&file, "user.token", None).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(v, serde_json::json!({ "user.name": "someone" }));
        assert_eq!(mode(&file), 0o600);
        std::fs::remove_dir_all(&base).unwrap();
    }
}
