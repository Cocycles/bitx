//! `cocycles.scope`: where bitx runs (host), the object store, and remote scopes (transport and credentials).

use bit_core::repo::Repository;
use harmony::{Api, Capability, Progress, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// What only the host knows. Always provided by the host ([`harmony::AppBuilder::provide`]), never built.
pub struct Host {
    /// the directory the command runs in (the workspace is found from here)
    pub cwd: PathBuf,
}

impl Capability for Host {
    const ID: &'static str = "cocycles.scope/host";
    type Deps = ();
    type Config = ();
    fn new(_: (), _: ()) -> Result<Self> {
        Err(harmony::Error::internal("the host provides cocycles.scope/host"))
    }
}

/// Object stores, opened once per path. A store isn't tied to a workspace: a workspace's local scope, a bare
/// scope served over HTTP and the global caches are all stores. Store-level locks (shared across worktrees) go here.
pub struct Store {
    open: Mutex<HashMap<PathBuf, Arc<Repository>>>,
}

impl Store {
    /// The store at `path`, opened (and recovered from an interrupted write) on first use.
    pub fn open(&self, path: &Path) -> anyhow::Result<Arc<Repository>> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(repo) = open.get(path) {
            return Ok(repo.clone());
        }
        let repo = Arc::new(Repository::open(path)?);
        open.insert(path.to_path_buf(), repo.clone());
        Ok(repo)
    }
}

impl Capability for Store {
    const ID: &'static str = "cocycles.scope/store";
    const ALIASES: &'static [&'static str] = &["teambit.scope/scope"];
    type Deps = ();
    type Config = serde_json::Value;
    fn new(_: (), _: serde_json::Value) -> Result<Self> {
        Ok(Store { open: Mutex::new(HashMap::new()) })
    }
}

/// Remote scopes: where components are imported from and exported to (a scope directory, a scope server, bit.cloud),
/// and the credentials bit.cloud's requests carry. Transport and credentials live here; the `cocycles.cloud`
/// capabilities depend on it. Works outside a workspace (the global remotes and the account are per user).
pub struct Remote {
    host: Arc<Host>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct RemoteListInput {
    /// only the global remotes (every workspace's), not the workspace's over them
    pub global: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct RemoteList {
    /// the workspace's remotes over the global ones, in their stored order
    pub remotes: Vec<RemoteEntry>,
}

#[derive(Serialize, JsonSchema)]
pub struct RemoteEntry {
    /// the scope's name
    pub name: String,
    /// `file://<dir>` or a scope server's `http(s)://` URL (any credentials in it masked over the exposed API)
    pub url: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteAddInput {
    /// a scope directory (`file://<dir>` or a path) or a scope server (`http(s)://…`); named by its scope
    pub url: String,
    /// add it for every workspace (the global remotes)
    #[serde(default)]
    pub global: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteRemoveInput {
    pub name: String,
    /// remove it from the global remotes
    #[serde(default)]
    pub global: bool,
}

impl Remote {
    /// The file holding the remotes: the global remotes file, else the workspace's local scope.json.
    fn remotes_path(&self, global: bool) -> anyhow::Result<PathBuf> {
        Ok(if global {
            bit_core::file_remote::global_remotes_path()
        } else {
            bit_core::workspace::Workspace::find(&self.host.cwd)?.scope_path.join("scope.json")
        })
    }

    /// The remotes stored in `path`: the global file is `{ name: url }`, a scope.json keeps them under `remotes`.
    fn read(path: &Path, global: bool) -> Value {
        let v: Value = std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        if global {
            v
        } else {
            v["remotes"].clone()
        }
    }

    fn write(path: &Path, global: bool, f: &dyn Fn(&mut serde_json::Map<String, Value>)) -> anyhow::Result<()> {
        if global {
            let mut v = Self::read(path, global);
            if !v.is_object() {
                v = Value::Object(Default::default());
            }
            f(v.as_object_mut().expect("object"));
            // (beside the config that holds the token, and a URL can carry credentials: owner-only)
            bit_core::platform::write_private(path, bit_core::json::stringify_indent(&v, 2)?.as_bytes())
        } else {
            bit_core::file_remote::edit_scope_remotes(path, |m| f(m))
        }
    }

    pub fn list(&self, input: RemoteListInput, _: &Progress) -> anyhow::Result<RemoteList> {
        let path = self.remotes_path(input.global)?;
        // the workspace's remotes over the global ones, as legacy's getScopeRemotes merges them
        let mut m = if input.global {
            serde_json::Map::new()
        } else {
            bit_core::file_remote::global_remotes().as_object().cloned().unwrap_or_default()
        };
        m.extend(Self::read(&path, input.global).as_object().cloned().unwrap_or_default());
        let remotes = m.into_iter().map(|(name, u)| RemoteEntry { name, url: u.as_str().unwrap_or_default().to_string() }).collect();
        Ok(RemoteList { remotes })
    }

    /// Adds (or replaces) a remote, named by its scope.
    pub fn add(&self, input: RemoteAddInput, p: &Progress) -> anyhow::Result<RemoteEntry> {
        let path = self.remotes_path(input.global)?;
        p.step("adding remote")?;
        let (name, url) = bit_core::file_remote::resolve_url(&input.url)?;
        Self::write(&path, input.global, &|m| {
            m.insert(name.clone(), Value::String(url.clone()));
        })?;
        Ok(RemoteEntry { name, url })
    }

    pub fn remove(&self, input: RemoteRemoveInput, p: &Progress) -> anyhow::Result<()> {
        let path = self.remotes_path(input.global)?;
        let name = &input.name;
        if Self::read(&path, input.global).get(name).is_none() {
            let msg = format!("remote \"{name}\" not found{}", if input.global { " in the global remotes" } else { "" });
            return Err(harmony::Error::not_found(msg).hint("remote.list shows the remotes").into());
        }
        p.step("removing remote")?;
        Self::write(&path, input.global, &|m| {
            m.remove(name);
        })
    }

    // Credentials: bit.cloud's token, wherever it's stored (the OS credential store, the config file, the
    // environment). Internal: never exposed, and no method returns a token over the exposed API.

    /// Whether there's a bit.cloud token to send.
    pub fn logged_in(&self) -> bool {
        bit_core::remote::GlobalConfig::load().token().is_some()
    }

    /// Starts a login: the local callback and the URL to open in a browser (`PendingLogin::finish` saves the token).
    pub fn start_login(&self, opts: &bit_core::account::LoginOptions) -> anyhow::Result<bit_core::account::PendingLogin> {
        bit_core::account::start_login(opts)
    }

    /// `~/.npmrc` has another token for bit.cloud's registry than the saved one.
    pub fn npmrc_token_differs(&self) -> bool {
        bit_core::account::npmrc_token_differs()
    }

    /// Removes the token, this machine's signing key and the saved username.
    pub fn logout(&self) -> anyhow::Result<()> {
        bit_core::account::logout()
    }

    // Config: Bit's key-value config (the bit.cloud token among it), global or in the workspace (workspace.jsonc,
    // the local scope's scope.json). Values of secret keys are masked over the exposed API.

    /// The workspace around the host's directory, if any: its workspace.jsonc and local scope hold the local configs.
    fn config_workspace(&self) -> Option<bit_core::workspace::Workspace> {
        bit_core::workspace::Workspace::find(&self.host.cwd).ok().map(|ws| ws.for_caller_in(&self.host.cwd))
    }

    /// Every config, the local ones over the global (`origin`: that origin's only, as stored), sorted by key, secret
    /// values masked.
    pub fn config_list(&self, input: ConfigListInput, _: &Progress) -> anyhow::Result<ConfigList> {
        let ws = self.config_workspace();
        let all = match input.origin.as_deref() {
            Some(o) => bit_core::account::config_store_list(bit_core::account::ConfigOrigin::parse(o)?, ws.as_ref())?,
            None => bit_core::account::config_list_layered(ws.as_ref())?,
        };
        let entries = bit_core::account::config_for_display(all).into_iter().map(|(key, value)| ConfigEntry { key, value }).collect();
        Ok(ConfigList { entries })
    }

    /// A config's value: the environment's, else the scope's, the workspace's or the global one. `user.token` is the
    /// token bitx authenticates with wherever it lives - unmasked: only the CLI calls this (the exposed
    /// `config.get` masks secrets).
    pub fn config_get(&self, input: ConfigGetInput, _: &Progress) -> anyhow::Result<Option<String>> {
        if let Some(v) = bit_core::account::config_get_layered(&input.key, self.config_workspace().as_ref())? {
            return Ok(Some(v));
        }
        Ok(if input.key == "user.token" { bit_core::remote::GlobalConfig::load().token() } else { None })
    }

    /// Saves a config globally, or in the local scope's scope.json (`local`), or in workspace.jsonc (`local_track`).
    pub fn config_set(&self, input: ConfigSetInput, p: &Progress) -> anyhow::Result<()> {
        use bit_core::account::ConfigOrigin;
        let origin = if input.local {
            ConfigOrigin::Scope
        } else if input.local_track {
            ConfigOrigin::Workspace
        } else {
            ConfigOrigin::Global
        };
        p.step("saving config")?;
        bit_core::account::config_set_in(origin, &input.key, &input.value, self.config_workspace().as_ref())
    }

    /// Deletes a config from `origin`, else from the first origin that has it (none having it isn't an error).
    pub fn config_del(&self, input: ConfigDelInput, p: &Progress) -> anyhow::Result<()> {
        let origin = input.origin.as_deref().map(bit_core::account::ConfigOrigin::parse).transpose()?;
        p.step("deleting config")?;
        bit_core::account::config_del_in(&input.key, origin, self.config_workspace().as_ref())
    }

    fn config_list_api(&self, input: ConfigListInput, p: &Progress) -> Result<ConfigList> {
        self.config_list(input, p).map_err(classify)
    }

    fn config_get_api(&self, input: ConfigGetInput, p: &Progress) -> Result<ConfigValue> {
        let key = input.key.clone();
        let value = self.config_get(input, p).map_err(classify)?;
        // masked as the listing masks it (`user.token` and other secret-looking keys)
        let value = value.map(|v| bit_core::account::config_for_display(vec![(key.clone(), v)]).remove(0).1);
        Ok(ConfigValue { key, value })
    }

    fn config_set_api(&self, input: ConfigSetInput, p: &Progress) -> Result<()> {
        self.config_set(input, p).map_err(classify)
    }

    fn config_del_api(&self, input: ConfigDelInput, p: &Progress) -> Result<()> {
        self.config_del(input, p).map_err(classify)
    }

    // The exposed API: URLs can carry credentials (`https://user:pass@host`), masked here.

    fn list_api(&self, input: RemoteListInput, p: &Progress) -> Result<RemoteList> {
        let mut out = self.list(input, p).map_err(classify)?;
        out.remotes.iter_mut().for_each(|r| r.url = mask_url_credentials(&r.url));
        Ok(out)
    }

    fn add_api(&self, input: RemoteAddInput, p: &Progress) -> Result<RemoteEntry> {
        let mut out = self.add(input, p).map_err(classify)?;
        out.url = mask_url_credentials(&out.url);
        Ok(out)
    }

    fn remove_api(&self, input: RemoteRemoveInput, p: &Progress) -> Result<()> {
        self.remove(input, p).map_err(classify)
    }
}

impl Capability for Remote {
    const ID: &'static str = "cocycles.scope/remote";
    type Deps = (Host, Store);
    type Config = serde_json::Value;
    fn new((host, _store): (Arc<Host>, Arc<Store>), _: serde_json::Value) -> Result<Self> {
        Ok(Remote { host })
    }
    fn api(api: &mut Api<Self>) {
        api.read("remote.list", Self::list_api);
        api.write("remote.add", Self::add_api);
        api.write("remote.remove", Self::remove_api);
        api.read("config.list", Self::config_list_api);
        api.read("config.get", Self::config_get_api);
        // the config holds the token and where bitx sends requests (the hub, the registry): changing it changes credentials
        api.sensitive_write("config.set", Self::config_set_api);
        api.sensitive_write("config.del", Self::config_del_api);
    }
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ConfigListInput {
    /// one origin's configs only, as stored: `global`, `workspace` or `scope`
    pub origin: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct ConfigList {
    /// sorted by key; secret values masked
    pub entries: Vec<ConfigEntry>,
}

#[derive(Serialize, JsonSchema)]
pub struct ConfigEntry {
    pub key: String,
    pub value: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigGetInput {
    pub key: String,
}

#[derive(Serialize, JsonSchema)]
pub struct ConfigValue {
    pub key: String,
    /// absent when not set; masked for secret keys
    pub value: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigSetInput {
    pub key: String,
    pub value: String,
    /// in the local scope's scope.json
    #[serde(default)]
    pub local: bool,
    /// in workspace.jsonc
    #[serde(default)]
    pub local_track: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigDelInput {
    pub key: String,
    /// `global`, `workspace` or `scope` (default: the first origin that has it)
    #[serde(default)]
    pub origin: Option<String>,
}

/// `scheme://user:secret@host/…` → `scheme://***@host/…`; anything else unchanged.
pub(crate) fn mask_url_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_string() };
    let authority_end = rest.find('/').unwrap_or(rest.len());
    match rest[..authority_end].rfind('@') {
        Some(at) => format!("{scheme}://***{}", &rest[at..]),
        None => url.to_string(),
    }
}

/// An error from bit-core as the exposed API reports it: a [`harmony::Error`] in the chain keeps its code, a bit-core
/// coded error gets its code ([`crate::code_of`]); else not logged in or refused by bit.cloud is `permission_denied`;
/// no answer from the network or bit.cloud turned off is `unavailable`; anything else `internal`. The message is
/// always the original text. (Exposed methods only: a CLI command calling the typed method gets bit-core's error
/// itself.)
pub(crate) fn classify(e: anyhow::Error) -> harmony::Error {
    if e.chain().any(|c| c.is::<harmony::Error>() || crate::code_of(c).is_some()) {
        return harmony::Error::from_anyhow(e, Some(crate::code_of));
    }
    let msg = format!("{e:#}");
    let lower = msg.to_ascii_lowercase();
    let unreachable = e.chain().any(|c| c.is::<bit_core::remote::Unreachable>() || c.is::<bit_core::remote::HostUnreachable>());
    let code = if lower.contains("not logged in") || lower.contains("returned http 401") || lower.contains("returned http 403") {
        harmony::Code::PermissionDenied
    } else if unreachable || lower.contains("api request failed") || lower.contains("bit.cloud is off") || lower.contains("connecting to") {
        harmony::Code::Unavailable
    } else {
        harmony::Code::Internal
    };
    harmony::Error::new(code, msg)
}
