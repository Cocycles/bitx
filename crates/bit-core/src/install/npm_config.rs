//! npm's configuration, resolved the way npm resolves it (@npmcli/config), for what an install reads of it: the
//! registries, their credentials, the proxies, TLS and the network concurrency.
//!
//! Sources, highest precedence first:
//! - the environment: `pnpm_config_*`, then `npm_config_*` (any case; past its first character a `_` reads as `-`
//!   and the key is lowercased, a `//host/…` key is kept as it is - npm's `loadEnv`);
//! - the project's `.npmrc` (the workspace root: npm's localPrefix);
//! - pnpm's `auth.ini` in pnpm's config directory (where `pnpm login` keeps tokens since pnpm 11);
//! - the user's (`userconfig`: `$NPM_CONFIG_USERCONFIG`, else `~/.npmrc`);
//! - the global one (`globalconfig`: `$NPM_CONFIG_GLOBALCONFIG`, else `<prefix>/etc/npmrc`, where npm's prefix is the
//!   `prefix` set above or in npm's builtin config, else `$PREFIX`, else where the `node` on PATH is installed:
//!   `/usr/local`, `~/.nvm/versions/node/vX`; on Windows node's directory);
//! - npm's builtin one (`<npm's directory>/npmrc`: Homebrew's sets `prefix=/opt/homebrew`, Windows'
//!   `prefix=${APPDATA}\npm`);
//! - pnpm's global rc (`rc` in pnpm's config directory: pnpm 10 and older).
//!
//! Files are read as npm's `ini` reads them (quotes, `;`/`#` comments, `key[]` lists, sections ignored), and
//! `${VAR}` / `${VAR?}` expand in keys and values. Credentials are keyed by a registry's URL prefix (`//host/path/:`)
//! and found for a request's URL by walking its path up, as npm-registry-fetch does; unscoped `_authToken`, `_auth`,
//! `username`/`_password` (old Artifactory instructions) go to the registry their file sets, else the default one,
//! as pnpm pins them. Nothing here writes a file or prints a credential.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use base64::Engine;

/// One source's settings.
#[derive(Debug, Clone, Default)]
pub struct Layer {
    /// "environment", "project config /ws/.npmrc", …
    pub source: String,
    /// key → values (more than one only for a `key[]` list)
    values: BTreeMap<String, Vec<String>>,
    /// key → the `${VAR}`s its value names that aren't set (left as written, as npm does)
    pub unresolved: BTreeMap<String, Vec<String>>,
}

impl Layer {
    fn get(&self, key: &str) -> Option<&str> {
        self.values
            .get(key)
            .and_then(|v| v.last())
            .map(String::as_str)
    }
}

/// What the configuration is read with: the process's environment, home and the `node` / `npm` on PATH (a seam for
/// the unit tests).
pub struct Inputs {
    pub env: Vec<(String, String)>,
    pub home: PathBuf,
    pub cwd: PathBuf,
    pub node: Option<PathBuf>,
    pub npm: Option<PathBuf>,
    pub windows: bool,
    pub macos: bool,
}

impl Inputs {
    pub fn current() -> Self {
        Inputs {
            env: std::env::vars().collect(),
            home: crate::platform::home_dir(),
            cwd: std::env::current_dir().unwrap_or_default(),
            node: crate::platform::which("node")
                .map(|p| crate::platform::canonicalize(&p).unwrap_or(p)),
            npm: crate::platform::which("npm")
                .map(|p| crate::platform::canonicalize(&p).unwrap_or(p)),
            windows: cfg!(windows),
            macos: cfg!(target_os = "macos"),
        }
    }

    /// An environment variable (any case on Windows, as there), unset when empty.
    pub fn var(&self, name: &str) -> Option<&str> {
        let exact = self.env.iter().find(|(k, _)| k == name);
        let found = if self.windows {
            exact.or_else(|| self.env.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)))
        } else {
            exact
        };
        found.map(|(_, v)| v.as_str()).filter(|v| !v.is_empty())
    }

    /// The first of `names` set, in any case (npm reads proxy variables case-insensitively).
    pub fn var_any_case(&self, name: &str) -> Option<(&str, &str)> {
        self.env
            .iter()
            .find(|(k, v)| k.eq_ignore_ascii_case(name) && !v.is_empty())
            .map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// `~/x` → under home; a relative path → under the current directory (npm's `path` settings).
    fn path_setting(&self, v: &str) -> PathBuf {
        let home_rel = v.strip_prefix("~/").or_else(|| {
            if self.windows {
                v.strip_prefix("~\\")
            } else {
                None
            }
        });
        match home_rel {
            Some(rest) => self.home.join(rest),
            None => {
                let p = PathBuf::from(v);
                if p.is_absolute() {
                    p
                } else {
                    self.cwd.join(p)
                }
            }
        }
    }

    /// pnpm's config directory (`getConfigDir`).
    fn pnpm_config_dir(&self) -> PathBuf {
        if let Some(x) = self.var("XDG_CONFIG_HOME") {
            return PathBuf::from(x).join("pnpm");
        }
        if self.macos {
            return self.home.join("Library/Preferences/pnpm");
        }
        if self.windows {
            if let Some(l) = self.var("LOCALAPPDATA") {
                return PathBuf::from(l).join("pnpm").join("config");
            }
        }
        self.home.join(".config/pnpm")
    }
}

/// npm's configuration: its sources, highest precedence first.
#[derive(Debug, Clone, Default)]
pub struct NpmConfig {
    pub layers: Vec<Layer>,
    /// the files read (or looked for), for diagnostics: (source, exists)
    pub files: Vec<(String, bool)>,
}

/// A registry request's credentials.
#[derive(Debug, Clone, PartialEq)]
pub enum Credential {
    Bearer(String),
    /// base64 `user:password`
    Basic(String),
}

impl Credential {
    pub fn header(&self) -> String {
        match self {
            Credential::Bearer(t) => format!("Bearer {t}"),
            Credential::Basic(b) => format!("Basic {b}"),
        }
    }
}

const AUTH_KEYS: [&str; 4] = ["_authToken", "_auth", "username", "_password"];

impl NpmConfig {
    /// The configuration around a workspace (its root is npm's localPrefix), from this process's environment.
    pub fn load(workspace_root: &Path) -> Self {
        Self::from_inputs(workspace_root, &Inputs::current())
    }

    pub fn from_inputs(workspace_root: &Path, sys: &Inputs) -> Self {
        let mut cfg = NpmConfig::default();
        let expand_env = |name: &str| sys.var(name).map(String::from);

        // npm's builtin config is read first (it can set the prefix the global config's path comes from)
        let npm_dir = npm_install_dir(sys);
        let builtin = npm_dir.map(|d| d.join("npmrc")).and_then(|p| {
            read_layer(
                &p,
                &format!("npm builtin config {}", p.display()),
                &expand_env,
                &mut cfg.files,
            )
        });

        let pnpm_env = env_layer(
            sys,
            "pnpm_config_",
            "environment (pnpm_config_*)",
            &expand_env,
        );
        let npm_env = env_layer(
            sys,
            "npm_config_",
            "environment (npm_config_*)",
            &expand_env,
        );
        let project_path = workspace_root.join(".npmrc");
        let project = read_layer(
            &project_path,
            &format!("project config {}", project_path.display()),
            &expand_env,
            &mut cfg.files,
        );
        let pnpm_dir = sys.pnpm_config_dir();
        let auth_ini_path = pnpm_dir.join("auth.ini");
        let auth_ini = read_layer(
            &auth_ini_path,
            &format!("pnpm auth file {}", auth_ini_path.display()),
            &expand_env,
            &mut cfg.files,
        );

        let above_user: Vec<&Layer> = [&pnpm_env, &npm_env, &project]
            .into_iter()
            .flatten()
            .collect();
        let first = |layers: &[&Layer], keys: &[&str]| -> Option<String> {
            layers
                .iter()
                .find_map(|l| keys.iter().find_map(|k| l.get(k)))
                .map(String::from)
        };
        let user_path = first(&above_user, &["npmrc-auth-file", "userconfig"])
            .map(|v| sys.path_setting(&v))
            .unwrap_or_else(|| sys.home.join(".npmrc"));
        let user = read_layer(
            &user_path,
            &format!("user config {}", user_path.display()),
            &expand_env,
            &mut cfg.files,
        );

        let mut above_global = above_user.clone();
        above_global.extend(user.iter());
        let global_path = first(&above_global, &["globalconfig"])
            .map(|v| sys.path_setting(&v))
            .or_else(|| {
                let mut with_builtin = above_global.clone();
                with_builtin.extend(builtin.iter());
                let prefix = first(&with_builtin, &["prefix"])
                    .map(|v| sys.path_setting(&v))
                    .or_else(|| global_prefix(sys))?;
                Some(prefix.join("etc").join("npmrc"))
            });
        let global = global_path.and_then(|p| {
            read_layer(
                &p,
                &format!("global config {}", p.display()),
                &expand_env,
                &mut cfg.files,
            )
        });
        let pnpm_rc_path = pnpm_dir.join("rc");
        let pnpm_rc = read_layer(
            &pnpm_rc_path,
            &format!("pnpm global config {}", pnpm_rc_path.display()),
            &expand_env,
            &mut cfg.files,
        );

        cfg.layers = [
            pnpm_env, npm_env, project, auth_ini, user, global, builtin, pnpm_rc,
        ]
        .into_iter()
        .flatten()
        .collect();
        cfg.rescope_unscoped_credentials();
        cfg
    }

    /// The value of `key` from the highest source that sets it, and that source.
    pub fn get_with_source(&self, key: &str) -> Option<(&str, &str)> {
        self.layers
            .iter()
            .find_map(|l| l.get(key).map(|v| (v, l.source.as_str())))
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.get_with_source(key).map(|(v, _)| v)
    }

    /// Every value of a list setting (`ca[]=…`) from the highest source that sets it.
    pub fn get_list(&self, key: &str) -> Vec<String> {
        self.layers
            .iter()
            .find_map(|l| l.values.get(key).cloned())
            .unwrap_or_default()
    }

    /// The default registry (no trailing slash) and where it was set; None: npm's default.
    pub fn registry(&self) -> Option<(String, String)> {
        self.get_with_source("registry")
            .filter(|(v, _)| is_url(v))
            .map(|(v, s)| (v.trim_end_matches('/').to_string(), s.to_string()))
    }

    /// `@scope` → (registry, source), each scope's from its highest source.
    pub fn scoped_registries(&self) -> HashMap<String, (String, String)> {
        let mut out: HashMap<String, (String, String)> = HashMap::new();
        for l in self.layers.iter().rev() {
            for (k, v) in &l.values {
                let Some(scope) = k
                    .strip_suffix(":registry")
                    .filter(|s| s.starts_with('@') && s.len() > 1)
                else {
                    continue;
                };
                let Some(v) = v.last().filter(|v| is_url(v)) else {
                    continue;
                };
                out.insert(
                    scope.to_string(),
                    (v.trim_end_matches('/').to_string(), l.source.clone()),
                );
            }
        }
        out
    }

    /// The credentials npm sends with a request to `url`: those of the longest `//host/path` prefix of it that has
    /// any (npm-registry-fetch's `regKeyFromURI`), else - a request to the host of `registry`, a tarball an
    /// Artifactory serves somewhere else on its host - the registry's.
    /// A URL that could name another host than it seems to (userinfo, a backslash: `https://registry@evil.com/`,
    /// `https://evil.com\@registry/`) gets none, unless its authority is exactly the registry's own (a registry
    /// configured with `user:pass@` in its URL); the registry's own credentials go only to the same scheme, host and
    /// port.
    pub fn credential_for(&self, url: &str, registry: Option<&str>) -> Option<Credential> {
        let own_authority =
            registry.is_some_and(|r| authority(r).is_some() && authority(r) == authority(url));
        if !own_authority && credential_origin(url).is_none() {
            return None;
        }
        if let Some(c) = self.credential_by_prefix(url) {
            return Some(c);
        }
        let registry = registry?;
        // (a registry configured as `https://user:pass@host/`: compared, and its credentials looked up, without them)
        let bare = without_userinfo(registry);
        // (a URL that passed the check above: plain, or with exactly the registry's userinfo)
        let own_origin = same_origin(&bare, &without_userinfo(url));
        if registry != url && own_origin {
            if let Some(c) = self.credential_by_prefix(&format!("{}/", bare.trim_end_matches('/')))
            {
                return Some(c);
            }
        }
        // its `user:pass@` is the registry's Basic credential, for its own scheme, host and port (pnpm's auth header
        // reads it off the URL; a tarball the registry's packument names on its host carries none)
        if own_origin {
            return userinfo_basic(registry).map(Credential::Basic);
        }
        None
    }

    fn credential_by_prefix(&self, url: &str) -> Option<Credential> {
        let (_, host, path) = split_url(url)?;
        let mut key = format!("//{host}{path}");
        while key.len() > 2 {
            if let Some(c) = self.credential_at(&key) {
                return Some(c);
            }
            // walk up: either what's after the last slash, or the slash itself
            if key.ends_with('/') {
                key.pop();
            } else {
                let cut = key.rfind('/').map_or(0, |i| i + 1);
                key.truncate(cut);
            }
        }
        None
    }

    /// The credentials set for exactly `key` (`//host/path/`), when they resolved (a `${VAR}` that isn't set sends
    /// nothing).
    fn credential_at(&self, key: &str) -> Option<Credential> {
        let resolved = |k: &str| {
            self.get(&format!("{key}:{k}"))
                .filter(|v| !v.is_empty() && !self.is_unresolved(&format!("{key}:{k}")))
        };
        if let Some(t) = resolved("_authToken") {
            return Some(Credential::Bearer(t.to_string()));
        }
        if let Some(a) = resolved("_auth") {
            return Some(Credential::Basic(a.to_string()));
        }
        if let (Some(u), Some(p)) = (resolved("username"), resolved("_password")) {
            let p = base64::engine::general_purpose::STANDARD
                .decode(p.trim())
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_else(|| p.to_string());
            return Some(Credential::Basic(
                base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}")),
            ));
        }
        None
    }

    /// Whether the highest source setting `key` left a `${VAR}` in it unresolved.
    pub fn is_unresolved(&self, key: &str) -> bool {
        self.layers
            .iter()
            .find(|l| l.values.contains_key(key))
            .is_some_and(|l| l.unresolved.contains_key(key))
    }

    /// The `${VAR}`s that aren't set in registry and credential settings: (source, key, variables).
    pub fn unresolved_auth(&self) -> Vec<(String, String, Vec<String>)> {
        let mut out = Vec::new();
        for l in &self.layers {
            for (k, vars) in &l.unresolved {
                if k == "registry"
                    || k.ends_with(":registry")
                    || AUTH_KEYS.iter().any(|a| k.ends_with(&format!(":{a}")))
                {
                    out.push((l.source.clone(), k.clone(), vars.clone()));
                }
            }
        }
        out
    }

    /// Unscoped credentials (`_authToken=…`, `_auth=…`, `username`/`_password`) belong to a registry: the one the same
    /// source sets, else the default registry in effect (pnpm pins them so; npm 9+ refuses them).
    fn rescope_unscoped_credentials(&mut self) {
        let default = self
            .registry()
            .map(|(r, _)| r)
            .unwrap_or_else(super::registry::npm_registry);
        for l in &mut self.layers {
            let unscoped: Vec<&str> = AUTH_KEYS
                .iter()
                .copied()
                .filter(|k| l.values.contains_key(*k))
                .collect();
            if unscoped.is_empty() {
                continue;
            }
            let registry = l
                .get("registry")
                .filter(|r| is_url(r))
                .map(|r| r.trim_end_matches('/').to_string())
                .unwrap_or_else(|| default.clone());
            let Some(nerf) = nerf_dart(&format!("{registry}/")) else {
                continue;
            };
            for k in unscoped {
                let scoped = format!("{nerf}:{k}");
                if !l.values.contains_key(&scoped) {
                    let v = l.values[k].clone();
                    l.values.insert(scoped.clone(), v);
                    if let Some(u) = l.unresolved.get(k).cloned() {
                        l.unresolved.insert(scoped, u);
                    }
                }
            }
        }
    }
}

fn is_url(v: &str) -> bool {
    v.starts_with("http://") || v.starts_with("https://")
}

/// `scheme`, `host[:port]` (lowercase, without a default port or credentials) and the path (`/` at least) of a URL.
pub fn split_url(url: &str) -> Option<(&str, String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let mut host = authority.to_ascii_lowercase();
    for (s, port) in [("https", ":443"), ("http", ":80")] {
        if scheme.eq_ignore_ascii_case(s) && host.ends_with(port) {
            host.truncate(host.len() - port.len());
        }
    }
    let after = &rest[end..];
    let path = after.split(['?', '#']).next().unwrap_or("");
    let path = if path.is_empty() {
        "/".to_string()
    } else {
        path.to_string()
    };
    (!host.is_empty()).then_some((scheme, host, path))
}

/// `url` without the `user:pass@` of its authority.
pub fn without_userinfo(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..end].rsplit_once('@') {
        Some((_, host)) => format!("{scheme}://{host}{}", &rest[end..]),
        None => url.to_string(),
    }
}

/// The base64 `user:password` of a URL's userinfo (percent-decoded, as a URL parser gives them), when it has one.
fn userinfo_basic(url: &str) -> Option<String> {
    let a = authority(url)?;
    let (info, _) = a.rsplit_once('@')?;
    let (user, pass) = info.split_once(':').unwrap_or((info, ""));
    let decode = |v: &str| -> String {
        let b = v.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                if let Ok(x) = u8::from_str_radix(&v[i + 1..i + 3], 16) {
                    out.push(x);
                    i += 3;
                    continue;
                }
            }
            out.push(b[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    (!user.is_empty() || !pass.is_empty()).then(|| {
        base64::engine::general_purpose::STANDARD.encode(format!(
            "{}:{}",
            decode(user),
            decode(pass)
        ))
    })
}

/// A URL's raw authority (`user:pass@host:port` as written), when it has one.
fn authority(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Some(&rest[..end]).filter(|a| !a.is_empty())
}

/// A URL's scheme (lowercase) and `host[:port]` (as [`split_url`]), for deciding where credentials may go: None for
/// anything but plain `http(s)://host[:port]` - userinfo (`https://registry@evil.com/` is evil.com's), a backslash
/// (`https://evil.com\@registry/`: a URL parser that reads it as `/` asks evil.com), whitespace or control
/// characters anywhere, or an empty host.
pub fn credential_origin(url: &str) -> Option<(String, String)> {
    if url
        .chars()
        .any(|c| c == '\\' || c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let (scheme, _) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let a = authority(url)?;
    if a.contains('@') || a.starts_with(':') || a.ends_with(':') {
        return None;
    }
    let (_, host, _) = split_url(url)?;
    Some((scheme, host))
}

/// Same scheme, host and port (default ports as their scheme's), each a plain URL ([`credential_origin`]).
pub fn same_origin(a: &str, b: &str) -> bool {
    matches!((credential_origin(a), credential_origin(b)), (Some(x), Some(y)) if x == y)
}

/// `url` is at or under `base` (a registry, a server's URL): the same origin ([`same_origin`]), and its path `base`'s
/// path or below it at a `/` boundary (`/npm` holds `/npm` and `/npm/x`, not `/npm-evil`).
pub fn under(url: &str, base: &str) -> bool {
    if !same_origin(url, base) {
        return false;
    }
    let path = |u: &str| split_url(u).map(|(_, _, p)| p).unwrap_or_default();
    let (p, b) = (path(url), path(base));
    let b = b.trim_end_matches('/');
    b.is_empty() || p == b || p.starts_with(&format!("{b}/"))
}

/// A URL's `host[:port]` (as [`split_url`]).
pub fn host_of(url: &str) -> Option<String> {
    split_url(url).map(|(_, h, _)| h)
}

/// npm's `nerf-dart`: `//host/directory/` of a URL (its path up to the last slash).
pub fn nerf_dart(url: &str) -> Option<String> {
    let (_, host, path) = split_url(url)?;
    let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
    Some(format!(
        "//{host}{}",
        if dir.is_empty() { "/" } else { dir }
    ))
}

/// A URL with any `user:password@` replaced, for messages.
pub fn redact(url: &str) -> String {
    crate::diag::redact::url_credentials(url)
}

/// npm's directory (its builtin config is `npmrc` there): from the `npm` on PATH (`…/lib/node_modules/npm/bin/npm-cli.js`
/// once resolved; Windows' `npm.cmd` next to node), else next to the `node` on PATH.
fn npm_install_dir(sys: &Inputs) -> Option<PathBuf> {
    if let Some(npm) = &sys.npm {
        if npm.file_name().is_some_and(|f| f == "npm-cli.js") {
            if let Some(dir) = npm.parent().and_then(|bin| bin.parent()) {
                return Some(dir.to_path_buf());
            }
        }
        if sys.windows {
            if let Some(dir) = npm
                .parent()
                .map(|d| d.join("node_modules").join("npm"))
                .filter(|d| d.is_dir())
            {
                return Some(dir);
            }
        }
    }
    let node = sys.node.as_ref()?;
    let dir = if sys.windows {
        node.parent()?.join("node_modules").join("npm")
    } else {
        node.parent()?
            .parent()?
            .join("lib")
            .join("node_modules")
            .join("npm")
    };
    Some(dir)
}

/// npm's global prefix when no config sets one: `$PREFIX`, else node's (`dirname(dirname(node))`, under `$DESTDIR`
/// when set; on Windows `dirname(node)`, else `%APPDATA%\npm`).
fn global_prefix(sys: &Inputs) -> Option<PathBuf> {
    if let Some(p) = sys.var("PREFIX") {
        return Some(PathBuf::from(p));
    }
    if sys.windows {
        return sys
            .node
            .as_ref()
            .and_then(|n| n.parent().map(Path::to_path_buf))
            .or_else(|| sys.var("APPDATA").map(|a| PathBuf::from(a).join("npm")));
    }
    let prefix = sys.node.as_ref()?.parent()?.parent()?.to_path_buf();
    match sys.var("DESTDIR") {
        Some(d) => Some(PathBuf::from(d).join(prefix.strip_prefix("/").unwrap_or(&prefix))),
        None => Some(prefix),
    }
}

/// `<prefix>…` variables as one source (npm's `loadEnv`): empty values skipped; past the first character `_` reads as
/// `-` and the key is lowercased, unless it's a `//host/…` key.
fn env_layer(
    sys: &Inputs,
    prefix: &str,
    source: &str,
    expand: &dyn Fn(&str) -> Option<String>,
) -> Option<Layer> {
    let mut layer = Layer {
        source: source.to_string(),
        ..Default::default()
    };
    let mut vars: Vec<&(String, String)> = sys
        .env
        .iter()
        .filter(|(k, v)| {
            !v.is_empty()
                && k.len() > prefix.len()
                && k[..prefix.len()].eq_ignore_ascii_case(prefix)
        })
        .collect();
    // (the same key set twice in different cases: the lowercase one, as on a case-sensitive system it comes last)
    vars.sort_by(|a, b| a.0.cmp(&b.0));
    for (k, v) in vars {
        let raw = &k[prefix.len()..];
        let key = if raw.starts_with("//") {
            raw.to_string()
        } else {
            raw.char_indices()
                .map(|(i, c)| if i > 0 && c == '_' { '-' } else { c })
                .collect::<String>()
                .to_lowercase()
        };
        insert(&mut layer, &key, v, false, expand);
    }
    (!layer.values.is_empty()).then_some(layer)
}

/// An .npmrc-format file as one source; None when it isn't there.
fn read_layer(
    path: &Path,
    source: &str,
    expand: &dyn Fn(&str) -> Option<String>,
    files: &mut Vec<(String, bool)>,
) -> Option<Layer> {
    let src = std::fs::read_to_string(path).ok();
    files.push((source.to_string(), src.is_some()));
    let mut layer = Layer {
        source: source.to_string(),
        ..Default::default()
    };
    for (key, value, list) in parse_ini(&src?) {
        insert(&mut layer, &key, &value, list, expand);
    }
    Some(layer)
}

fn insert(
    layer: &mut Layer,
    key: &str,
    value: &str,
    list: bool,
    expand: &dyn Fn(&str) -> Option<String>,
) {
    let mut missing = Vec::new();
    let key = env_replace(key, expand, &mut missing);
    let value = env_replace(value, expand, &mut missing);
    if key == "__proto__" || key.is_empty() {
        return;
    }
    if !missing.is_empty() {
        layer.unresolved.insert(key.clone(), missing);
    }
    let entry = layer.values.entry(key).or_default();
    if !list {
        entry.clear();
    }
    entry.push(value);
}

/// npm's `ini` parse: `[section]` headers (their keys are not top-level settings: skipped), `;`/`#` comment lines,
/// `key = value` split at the first `=`, a key alone is `true`, `key[]` appends to a list. Each item: (key, value, list).
pub fn parse_ini(src: &str) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    let mut in_section = false;
    for line in src.split(['\r', '\n']) {
        let t = line.trim();
        if t.is_empty() || t.starts_with(';') || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            in_section = true;
            continue;
        }
        if in_section {
            continue;
        }
        let (k, v) = match line.split_once('=') {
            Some((k, v)) => (unsafe_value(k), unsafe_value(v)),
            None => (unsafe_value(line), "true".to_string()),
        };
        let (k, list) = match k.strip_suffix("[]") {
            Some(k) => (k.to_string(), true),
            None => (k, false),
        };
        out.push((k, v, list));
    }
    out
}

/// npm's `ini` `unsafe`: a quoted value unquoted (a double-quoted one as JSON), else cut at the first `;` or `#` not
/// escaped with a backslash, and trimmed.
fn unsafe_value(v: &str) -> String {
    let v = v.trim();
    let quoted = v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')));
    if quoted {
        let inner = if v.starts_with('\'') {
            &v[1..v.len() - 1]
        } else {
            v
        };
        return match serde_json::from_str::<serde_json::Value>(inner) {
            Ok(serde_json::Value::String(s)) => s,
            Ok(other) => other.to_string(),
            Err(_) => inner.to_string(),
        };
    }
    let mut out = String::new();
    let mut esc = false;
    for c in v.chars() {
        if esc {
            if matches!(c, '\\' | ';' | '#') {
                out.push(c);
            } else {
                out.push('\\');
                out.push(c);
            }
            esc = false;
        } else if c == ';' || c == '#' {
            break;
        } else if c == '\\' {
            esc = true;
        } else {
            out.push(c);
        }
    }
    if esc {
        out.push('\\');
    }
    out.trim().to_string()
}

/// npm's `env-replace`: `${NAME}` becomes the variable's value (left as written when it isn't set - recorded in
/// `missing`), `${NAME?}` its value or nothing; an odd run of backslashes before it escapes it.
pub fn env_replace(
    s: &str,
    env: &dyn Fn(&str) -> Option<String>,
    missing: &mut Vec<String>,
) -> String {
    let b = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    let mut copied = 0;
    while i < b.len() {
        // a run of backslashes (not itself preceded by one), then `${`
        let start = i;
        let mut j = i;
        while j < b.len() && b[j] == b'\\' {
            j += 1;
        }
        if j + 1 < b.len()
            && b[j] == b'$'
            && b[j + 1] == b'{'
            && (start == 0 || b[start - 1] != b'\\')
        {
            if let Some(close) = s[j + 2..].find('}') {
                let inner = &s[j + 2..j + 2 + close];
                let (name, optional) = match inner.strip_suffix('?') {
                    Some(n) => (n, true),
                    None => (inner, false),
                };
                if !name.is_empty() && !name.contains(['$', '{', '}', '?']) {
                    let end = j + 2 + close + 1;
                    let esc = j - start;
                    out.push_str(&s[copied..start]);
                    if esc % 2 == 1 {
                        // escaped: half the backslashes go, the expression stays as written
                        out.push_str(&s[start + esc.div_ceil(2)..end]);
                    } else {
                        out.push_str(&s[start..start + esc / 2]);
                        match env(name) {
                            Some(v) => out.push_str(&v),
                            None if optional => {}
                            None => {
                                missing.push(name.to_string());
                                out.push_str(&format!("${{{name}}}"));
                            }
                        }
                    }
                    copied = end;
                    i = end;
                    continue;
                }
            }
        }
        i = if j > i { j } else { i + 1 };
    }
    out.push_str(&s[copied..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        let d = std::env::temp_dir().join(format!("bitx-npmrc-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn inputs(root: &Path, env: &[(&str, &str)]) -> Inputs {
        Inputs {
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            home: root.join("home"),
            cwd: root.to_path_buf(),
            node: Some(root.join("node/bin/node")),
            npm: Some(root.join("node/lib/node_modules/npm/bin/npm-cli.js")),
            windows: false,
            macos: false,
        }
    }

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    #[test]
    fn ini_values_as_npm_reads_them() {
        let got = parse_ini("; comment\n# also\nregistry = https://a.example/ ; trailing\nquoted=\"x;y\"\nsingle='a#b'\nbare\nca[]=one\nca[]=two\n[section]\nregistry=https://ignored\n");
        assert_eq!(
            got,
            vec![
                ("registry".into(), "https://a.example/".into(), false),
                ("quoted".into(), "x;y".into(), false),
                ("single".into(), "a#b".into(), false),
                ("bare".into(), "true".into(), false),
                ("ca".into(), "one".into(), true),
                ("ca".into(), "two".into(), true),
            ]
        );
        // base64 padding survives (the key ends at the first `=`)
        assert_eq!(parse_ini("_auth=dXNlcjpwYXNz==")[0].1, "dXNlcjpwYXNz==");
    }

    #[test]
    fn variables_expand_as_npm_expands_them() {
        let env = |n: &str| (n == "TOKEN").then(|| "s3cret".to_string());
        let mut missing = Vec::new();
        assert_eq!(env_replace("${TOKEN}", &env, &mut missing), "s3cret");
        assert_eq!(env_replace("a${NOPE?}b", &env, &mut missing), "ab");
        assert!(missing.is_empty());
        assert_eq!(env_replace("${NOPE}", &env, &mut missing), "${NOPE}");
        assert_eq!(missing, vec!["NOPE".to_string()]);
        assert_eq!(env_replace("\\${TOKEN}", &env, &mut Vec::new()), "${TOKEN}");
        assert_eq!(
            env_replace("\\\\${TOKEN}", &env, &mut Vec::new()),
            "\\s3cret"
        );
        assert_eq!(
            env_replace("//host/:_authToken", &env, &mut Vec::new()),
            "//host/:_authToken"
        );
    }

    #[test]
    fn nerf_darts_and_urls() {
        assert_eq!(
            nerf_dart("https://art.example.com/artifactory/api/npm/npm/").as_deref(),
            Some("//art.example.com/artifactory/api/npm/npm/")
        );
        assert_eq!(
            nerf_dart("https://art.example.com/artifactory/api/npm/npm").as_deref(),
            Some("//art.example.com/artifactory/api/npm/")
        );
        assert_eq!(
            nerf_dart("https://registry.npmjs.org:443/").as_deref(),
            Some("//registry.npmjs.org/")
        );
        assert_eq!(
            nerf_dart("http://127.0.0.1:4873").as_deref(),
            Some("//127.0.0.1:4873/")
        );
        assert_eq!(redact("http://u:p@proxy:8080/"), "http://***@proxy:8080/");
    }

    /// Each source in npm's precedence: environment > project > user > global > builtin, scope by scope.
    #[test]
    fn sources_in_npms_precedence() {
        let root = scratch();
        let ws = root.join("ws");
        write(
            &root.join("node/lib/node_modules/npm/npmrc"),
            "registry=https://builtin.example/\n@b:registry=https://builtin-b.example\n",
        );
        write(&root.join("node/etc/npmrc"), "registry=https://global.example/\n@g:registry=https://global-g.example\n@b:registry=https://global-b.example\n");
        write(
            &root.join("home/.npmrc"),
            "registry=https://user.example/\n@u:registry=https://user-u.example\n",
        );
        write(
            &ws.join(".npmrc"),
            "registry=https://project.example/\n@p:registry=https://project-p.example\n",
        );
        let reg = |env: &[(&str, &str)]| {
            NpmConfig::from_inputs(&ws, &inputs(&root, env))
                .registry()
                .unwrap()
                .0
        };
        assert_eq!(
            reg(&[("NPM_CONFIG_REGISTRY", "https://env.example/")]),
            "https://env.example"
        );
        assert_eq!(
            reg(&[("npm_config_registry", "https://env.example/")]),
            "https://env.example"
        );
        assert_eq!(reg(&[]), "https://project.example");
        std::fs::remove_file(ws.join(".npmrc")).unwrap();
        assert_eq!(reg(&[]), "https://user.example");
        std::fs::remove_file(root.join("home/.npmrc")).unwrap();
        assert_eq!(reg(&[]), "https://global.example");
        std::fs::remove_file(root.join("node/etc/npmrc")).unwrap();
        assert_eq!(reg(&[]), "https://builtin.example");
        // the user config's path from the environment; the global one's from the prefix the builtin config sets
        write(
            &root.join("elsewhere/npmrc"),
            "registry=https://userconfig.example\n",
        );
        assert_eq!(
            reg(&[(
                "NPM_CONFIG_USERCONFIG",
                &root.join("elsewhere/npmrc").display().to_string()
            )]),
            "https://userconfig.example"
        );
        write(
            &root.join("node/lib/node_modules/npm/npmrc"),
            &format!("prefix={}\n", root.join("brew").display()),
        );
        write(
            &root.join("brew/etc/npmrc"),
            "registry=https://brew-global.example\n",
        );
        assert_eq!(reg(&[]), "https://brew-global.example");
        assert_eq!(
            reg(&[(
                "NPM_CONFIG_GLOBALCONFIG",
                &root.join("elsewhere/npmrc").display().to_string()
            )]),
            "https://userconfig.example"
        );
        // scoped registries: each scope from its highest source
        write(
            &root.join("node/etc/npmrc"),
            "@g:registry=https://global-g.example\n@b:registry=https://global-b.example\n",
        );
        write(
            &root.join("node/lib/node_modules/npm/npmrc"),
            "@b:registry=https://builtin-b.example\n",
        );
        let c = NpmConfig::from_inputs(
            &ws,
            &inputs(
                &root,
                &[("npm_config_@e:registry", "https://env-e.example")],
            ),
        );
        let s = c.scoped_registries();
        assert_eq!(s["@g"].0, "https://global-g.example");
        assert_eq!(s["@b"].0, "https://global-b.example");
        assert_eq!(s["@e"].0, "https://env-e.example");
        assert!(s["@e"].1.contains("environment"), "{:?}", s["@e"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn credentials_by_url_prefix() {
        let root = scratch();
        let ws = root.join("ws");
        write(
            &ws.join(".npmrc"),
            "registry=https://art.example.com/artifactory/api/npm/npm-virtual/\n\
             //art.example.com/artifactory/api/npm/npm-virtual/:_authToken=${ART_TOKEN}\n\
             @basic:registry=https://basic.example/npm/\n\
             //basic.example/npm/:_auth=dXNlcjpwYXNz\n\
             @pw:registry=https://pw.example/\n\
             //pw.example/:username=me\n\
             //pw.example/:_password=c2VjcmV0\n\
             //unset.example/:_authToken=${NOT_SET}\n",
        );
        let c = NpmConfig::from_inputs(&ws, &inputs(&root, &[("ART_TOKEN", "tok")]));
        let art = "https://art.example.com/artifactory/api/npm/npm-virtual";
        assert_eq!(
            c.credential_for(&format!("{art}/react"), Some(art)),
            Some(Credential::Bearer("tok".into()))
        );
        assert_eq!(
            c.credential_for(&format!("{art}/react/-/react-18.3.1.tgz"), Some(art)),
            Some(Credential::Bearer("tok".into()))
        );
        // a tarball elsewhere on the registry's host gets the registry's credentials; another host doesn't
        assert_eq!(
            c.credential_for("https://art.example.com/artifactory/other/x.tgz", Some(art)),
            Some(Credential::Bearer("tok".into()))
        );
        assert_eq!(
            c.credential_for("https://cdn.example.com/x.tgz", Some(art)),
            None
        );
        assert_eq!(
            c.credential_for("https://basic.example/npm/@basic%2fx", None),
            Some(Credential::Basic("dXNlcjpwYXNz".into()))
        );
        let b64 = base64::engine::general_purpose::STANDARD.encode("me:secret");
        assert_eq!(
            c.credential_for("https://pw.example/@pw/x/-/x-1.0.0.tgz", None),
            Some(Credential::Basic(b64))
        );
        assert_eq!(c.credential_for("https://unset.example/x", None), None);
        assert_eq!(c.unresolved_auth().len(), 1);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Old Artifactory instructions: `_auth` and `always-auth` unscoped, next to the registry - pinned to it.
    #[test]
    fn unscoped_credentials_go_to_their_files_registry() {
        let root = scratch();
        let ws = root.join("ws");
        write(
            &root.join("home/.npmrc"),
            "registry=https://art.example.com/api/npm/npm/\n_auth=dXNlcjpwYXNz\nalways-auth=true\n",
        );
        write(&ws.join(".npmrc"), "_authToken=${TOKEN}\n");
        let c = NpmConfig::from_inputs(&ws, &inputs(&root, &[("TOKEN", "t")]));
        let reg = "https://art.example.com/api/npm/npm";
        // the project's unscoped token goes to the registry in effect (the user's), and wins over the user's `_auth`
        assert_eq!(
            c.credential_for(&format!("{reg}/x"), Some(reg)),
            Some(Credential::Bearer("t".into()))
        );
        std::fs::remove_file(ws.join(".npmrc")).unwrap();
        let c = NpmConfig::from_inputs(&ws, &inputs(&root, &[]));
        assert_eq!(
            c.credential_for(&format!("{reg}/x"), Some(reg)),
            Some(Credential::Basic("dXNlcjpwYXNz".into()))
        );
        assert_eq!(c.credential_for("https://registry.npmjs.org/x", None), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn env_keys_as_npm_normalizes_them() {
        let root = scratch();
        let c = NpmConfig::from_inputs(
            &root,
            &inputs(
                &root,
                &[
                    ("NPM_CONFIG_HTTPS_PROXY", "http://p:1"),
                    ("npm_config_strict_ssl", "false"),
                    ("npm_config_//h.example/:_authToken", "T"),
                    ("npm_config_registry", ""),
                ],
            ),
        );
        assert_eq!(c.get("https-proxy"), Some("http://p:1"));
        assert_eq!(c.get("strict-ssl"), Some("false"));
        assert_eq!(
            c.credential_for("https://h.example/x", None),
            Some(Credential::Bearer("T".into()))
        );
        assert!(c.registry().is_none(), "an empty variable is not set");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn pnpm_config_files() {
        let root = scratch();
        let mut sys = inputs(&root, &[]);
        sys.env.push((
            "XDG_CONFIG_HOME".into(),
            root.join("xdg").display().to_string(),
        ));
        write(
            &root.join("xdg/pnpm/rc"),
            "registry=https://pnpm-rc.example\n",
        );
        assert_eq!(
            NpmConfig::from_inputs(&root, &sys).registry().unwrap().0,
            "https://pnpm-rc.example"
        );
        write(
            &root.join("xdg/pnpm/auth.ini"),
            "//pnpm-rc.example/:_authToken=from-pnpm-login\n",
        );
        let c = NpmConfig::from_inputs(&root, &sys);
        assert_eq!(
            c.credential_for("https://pnpm-rc.example/x", None),
            Some(Credential::Bearer("from-pnpm-login".into()))
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
