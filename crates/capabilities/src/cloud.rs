//! `cocycles.cloud`: everything through bit.cloud: the account, remote scopes (and the workspace's scope names),
//! Ripple CI and change requests. Transport and credentials come from `cocycles.scope/remote`.
//!
//! These capabilities work outside a workspace (a user's account and bit.cloud's jobs aren't a workspace's), so
//! none depends on `units/workspace`: the methods that need one find it from the host's directory, as the CLI did.
//!
//! Every exposed method reports bit-core's errors through [`classify`]: not logged in is `permission_denied`, no
//! answer from bit.cloud `unavailable`, with the original message. The CLI calls the typed methods and gets bit-core's
//! errors untouched. No method returns a token.

use crate::scope::{classify, Host, Remote};
use bit_core::change_request::{ChangeRequest, ChangeRequests};
use bit_core::ripple::{CiGraphNode, Client, ComponentBuildSummary, JobBuildReport, JobFilters, JobSource, LastExport, RippleJob, WorkspaceContext};
use harmony::{Api, Capability, Progress, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

/// The workspace around `cwd` (bit-core's error when there's none), served for a caller in `cwd`.
fn workspace_at(cwd: &Path) -> anyhow::Result<bit_core::workspace::Workspace> {
    Ok(bit_core::workspace::Workspace::find(cwd)?.for_caller_in(cwd))
}

// ---------------------------------------------------------------------------------------------------------------
// account

/// The bit.cloud account bitx acts as.
pub struct Account {
    remote: Arc<Remote>,
}

#[derive(Serialize, JsonSchema)]
pub struct WhoAmI {
    /// bit.cloud's username (else the one saved at login); absent when not logged in
    pub username: Option<String>,
    /// there's a token to send (`bitx login`, BIT_CLOUD_TOKEN, BIT_CONFIG_USER_TOKEN)
    pub logged_in: bool,
}

impl Account {
    /// The logged-in user. Asks bit.cloud, falling back to the username saved at login.
    pub fn whoami(&self, _: (), _: &Progress) -> anyhow::Result<WhoAmI> {
        let username = bit_core::account::whoami()?;
        Ok(WhoAmI { logged_in: username.is_some() || self.remote.logged_in(), username })
    }

    fn whoami_api(&self, input: (), p: &Progress) -> Result<WhoAmI> {
        self.whoami(input, p).map_err(classify)
    }
}

impl Capability for Account {
    const ID: &'static str = "cocycles.cloud/account";
    const ALIASES: &'static [&'static str] = &["teambit.cloud/cloud"];
    type Deps = (Remote,);
    type Config = serde_json::Value;
    fn new((remote,): (Arc<Remote>,), _: serde_json::Value) -> Result<Self> {
        Ok(Account { remote })
    }
    fn api(api: &mut Api<Self>) {
        api.read("account.whoami", Self::whoami_api);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// remote scopes: the workspace's scope names (default scope, renames, forks) and searching bit.cloud's scopes

/// Scopes as the workspace names them, and finding components across the workspace and bit.cloud's scopes.
pub struct RemoteScopes {
    host: Arc<Host>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeSetInput {
    /// the scope, e.g. `acme.web`
    pub scope: String,
    /// set it for the components matching this pattern only; absent: the workspace's default scope
    #[serde(default)]
    pub pattern: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct ScopeSet {
    /// the components whose scope was set (with a pattern)
    pub components: Option<Vec<String>>,
    /// the workspace's default scope before (without a pattern)
    pub previous_default_scope: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeRenameInput {
    pub from: String,
    pub to: String,
    /// replace the old package names in every workspace component's code
    #[serde(default)]
    pub refactor: bool,
    /// keep file names and identifiers as they are
    #[serde(default)]
    pub preserve: bool,
    /// exported components: deprecate the originals (pointing at the new ones) instead of deleting them
    #[serde(default)]
    pub deprecate: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OwnerRenameInput {
    pub from: String,
    pub to: String,
    /// replace the old package names in every workspace component's code
    #[serde(default)]
    pub refactor: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Renamed {
    pub source: String,
    pub target: String,
    /// it was exported: a new component was created, the original deleted or deprecated
    pub exported: bool,
    /// the components whose code was refactored to the new name
    pub refactored: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeForkInput {
    /// the scope whose components are forked
    pub original: String,
    /// the scope the forks go to (default: the workspace's default scope)
    #[serde(default)]
    pub new_scope: Option<String>,
    /// only the components matching this pattern
    #[serde(default)]
    pub pattern: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Forked {
    pub source: String,
    pub target: String,
    pub target_scope: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchInput {
    /// substrings of component ids; each one searched locally and on bit.cloud
    pub queries: Vec<String>,
    #[serde(default)]
    pub local_only: bool,
    #[serde(default)]
    pub remote_only: bool,
    /// comma-separated owners to search on bit.cloud (default: the default scope's owner)
    #[serde(default)]
    pub owners: Option<String>,
    /// don't default the owners to the default scope's
    #[serde(default)]
    pub skip_auto_owner: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct SearchResult {
    /// matches on bit.cloud, sorted
    pub remote: Vec<String>,
    /// matches in the workspace, sorted
    pub local: Vec<String>,
    pub per_query: Vec<QueryResult>,
    pub has_workspace: bool,
    /// the owners bit.cloud's search was filtered by
    pub owners_used: Option<Vec<String>>,
    /// bit.cloud could be searched (not with local_only, nor with BITX_BIT_CLOUD=off)
    pub remote_available: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeCreateInput {
    /// the scope, `owner.name`
    pub scope: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    /// public (default: private)
    #[serde(default)]
    pub public: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct ScopeCreated {
    pub scope: String,
    /// bit.cloud created it now
    pub created: bool,
    /// it was there already (not an error)
    pub already_exists: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeUpdateInput {
    /// the scope, `owner.name`
    pub scope: String,
    /// absent: left as it is
    #[serde(default)]
    pub display_name: Option<String>,
    /// absent: left as it is
    #[serde(default)]
    pub description: Option<String>,
    /// true: public, false: private; absent: left as it is
    #[serde(default)]
    pub public: Option<bool>,
}

#[derive(Serialize, JsonSchema)]
pub struct ScopeUpdated {
    pub scope: String,
    /// false: the scope already had those settings, and nothing was sent
    pub changed: bool,
    /// the settings before: displayName, description, visibility
    pub before: Value,
    /// the settings after
    pub after: Value,
    /// bit-core's outcome, the CLI prints from
    #[serde(skip)]
    #[schemars(skip)]
    pub core: bit_core::scope_update::Outcome,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteLanesRemoveInput {
    /// the lanes, by full id: `scope/name`
    pub lanes: Vec<String>,
    /// delete even when the remote lane has changes main doesn't have
    #[serde(default)]
    pub force: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct RemoteLanesRemoved {
    /// the lanes their remote deleted (archived), `scope/name`; a lane it doesn't have isn't here
    pub removed: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct QueryResult {
    pub query: String,
    pub remote_count: usize,
    pub local_count: usize,
    /// bit.cloud's search failed for this query
    pub error: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteLogInput {
    /// a unit id with its scope (`scope/name`); in a workspace, also a unit's name alone
    pub id: String,
    /// at most this many versions, the newest
    #[serde(default)]
    pub limit: Option<usize>,
}

/// A unit's versions as its scope has them, oldest first (legacy's `bit log --remote --json`): message, username,
/// email, date (epoch ms, a string), hash and tag.
#[derive(Serialize, JsonSchema)]
#[serde(transparent)]
pub struct RemoteLog(#[schemars(with = "Vec<Value>")] pub Vec<Value>);

/// A component's log as its scope has it, oldest first: { message, username, email, date (epoch ms), hash, tag }.
/// A scope directory is read directly; else its `scope { getLogs(id) }`.
fn remote_logs(remote: &bit_core::remote::Remote, cid: &bit_core::models::ComponentId) -> anyhow::Result<Vec<Value>> {
    use bit_core::models::{ModelComponent, Version};
    if let Some(dir) = remote.file_remote_dir(&cid.scope) {
        let repo = bit_core::repo::Repository::open(&dir)?;
        let Some(model) = ModelComponent::load(&repo, cid)? else { return Ok(Vec::new()) };
        let mut versions = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut frontier: Vec<String> = model.head().into_iter().collect();
        while let Some(h) = frontier.pop() {
            if !seen.insert(h.clone()) {
                continue;
            }
            let Some(v) = Version::load(&repo, &h)? else { continue };
            frontier.extend(v.parents());
            versions.push(v);
        }
        versions.sort_by_key(|v| v.date_ms().unwrap_or(0));
        return Ok(versions
            .iter()
            .map(|v| {
                let log = &v.value["log"];
                json!({
                    "message": v.message(),
                    "username": log["username"].as_str(),
                    "email": log["email"].as_str(),
                    "date": v.date_ms().map(|d| d.to_string()),
                    "hash": v.hash,
                    "tag": model.tag_of(&v.hash),
                })
            })
            .collect());
    }
    let data = remote.graphql(&cid.scope, "query getLogs($id: String!) { scope { getLogs(id: $id) { message username email date hash tag } } }", json!({ "id": cid.to_string() }), "read")?;
    Ok(data["scope"]["getLogs"].as_array().cloned().unwrap_or_default())
}

impl RemoteScopes {
    /// `units.remote-log` (`bitx log --remote`): a unit's history asked of its scope, not the local one. Works
    /// outside a workspace; in one, a unit's name alone is its workspace id. Writes nothing.
    pub fn log(&self, input: RemoteLogInput, _: &Progress) -> anyhow::Result<RemoteLog> {
        let id = input.id.as_str();
        let ws = workspace_at(&self.host.cwd).ok();
        let cid = ws.as_ref().and_then(|w| w.bitmap().ok()).and_then(|b| b.find(id).map(|e| e.id())).filter(|c| !c.scope.is_empty()).unwrap_or_else(|| bit_core::models::ComponentId::parse_scoped(id).0);
        if cid.scope.is_empty() {
            return Err(harmony::Error::invalid_input(format!("{id}: log --remote needs the component's scope (scope/name)")).into());
        }
        let mut logs = remote_logs(&bit_core::remote::Remote::new_at(&self.host.cwd), &cid)?;
        if logs.is_empty() {
            return Err(harmony::Error::not_found(format!("no history on {} for {cid}", cid.scope)).into());
        }
        if let Some(n) = input.limit {
            // (the newest n)
            logs.drain(..logs.len().saturating_sub(n));
        }
        Ok(RemoteLog(logs))
    }

    fn log_api(&self, input: RemoteLogInput, p: &Progress) -> Result<RemoteLog> {
        self.log(input, p).map_err(classify)
    }

    pub fn set(&self, input: ScopeSetInput, p: &Progress) -> anyhow::Result<ScopeSet> {
        let ws = workspace_at(&self.host.cwd)?;
        p.step("setting the scope")?;
        Ok(match input.pattern {
            Some(pattern) => {
                let ids = bit_core::scope_set::set_components_scope(&ws, &input.scope, &pattern)?;
                ScopeSet { components: Some(ids.iter().map(|id| id.to_string()).collect()), previous_default_scope: None }
            }
            None => ScopeSet { components: None, previous_default_scope: Some(bit_core::scope_set::set_default_scope(&ws, &input.scope)?) },
        })
    }

    /// Renames every workspace component of a scope (and the default scope, when it's that scope). Installing and
    /// compiling afterwards are the caller's.
    pub fn rename(&self, input: ScopeRenameInput, p: &Progress) -> anyhow::Result<Vec<Renamed>> {
        let ws = workspace_at(&self.host.cwd)?;
        p.step("renaming the scope")?;
        let opts = bit_core::rename::RenameOptions { scope: None, refactor: input.refactor, preserve: input.preserve, deprecate: input.deprecate, path: None, dry_run: false };
        Ok(renamed(bit_core::rename::rename_scope(&ws, &input.from, &input.to, &opts)?))
    }

    /// Renames the owner of every workspace component's scope (`old.x` → `new.x`).
    pub fn rename_owner(&self, input: OwnerRenameInput, p: &Progress) -> anyhow::Result<Vec<Renamed>> {
        let ws = workspace_at(&self.host.cwd)?;
        p.step("renaming the owner")?;
        Ok(renamed(bit_core::rename::rename_owner(&ws, &input.from, &input.to, input.refactor)?))
    }

    /// Forks a scope's components into the workspace (from its remote when they aren't local). Linking and installing
    /// afterwards are the caller's.
    pub fn fork(&self, input: ScopeForkInput, p: &Progress) -> anyhow::Result<Vec<Forked>> {
        let ws = workspace_at(&self.host.cwd)?;
        p.step("forking the scope")?;
        let reports = bit_core::fork::fork_scope(&ws, &bit_core::remote::Remote::new_at(&self.host.cwd), &input.original, input.new_scope.as_deref(), input.pattern.as_deref())?;
        Ok(reports.into_iter().map(|r| Forked { source: r.source, target: r.target.to_string(), target_scope: r.target.scope.clone() }).collect())
    }

    /// Components whose ids contain the queries: the workspace's and bit.cloud's (each query's remote search at once).
    pub fn search(&self, input: SearchInput, _: &Progress) -> anyhow::Result<SearchResult> {
        let SearchInput { queries, local_only, remote_only, owners, skip_auto_owner } = input;
        if queries.is_empty() {
            anyhow::bail!("search requires at least one query");
        }
        if local_only && remote_only {
            anyhow::bail!("--local-only and --remote-only cannot be used together");
        }
        let ws = workspace_at(&self.host.cwd).ok();
        if local_only && ws.is_none() {
            anyhow::bail!("--local-only requires a workspace. Run without --local-only to search remote only.");
        }
        let mut unique: Vec<&String> = Vec::new();
        for q in &queries {
            if !unique.contains(&q) {
                unique.push(q);
            }
        }
        let owners_used: Option<Vec<String>> = match owners.map(|o| o.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>()) {
            Some(list) if !list.is_empty() => Some(list),
            _ if skip_auto_owner => None,
            _ => ws.as_ref().and_then(|w| w.default_scope().ok().flatten()).map(|s| vec![bit_core::search::scope_owner(&s)]),
        };
        let ids: Vec<String> = match (&ws, remote_only) {
            (Some(w), false) => w.bitmap()?.entries.iter().map(|e| e.id().to_string()).collect(),
            _ => Vec::new(),
        };
        let remote_available = !local_only && bit_core::search::bit_cloud_allowed();
        let owner_list = owners_used.clone().unwrap_or_default();
        // the queries' remote searches at once, as legacy runs them in parallel
        let remote: Vec<Option<anyhow::Result<Vec<String>>>> = std::thread::scope(|sc| {
            let handles: Vec<_> = unique.iter().map(|q| remote_available.then(|| sc.spawn(|| bit_core::search::remote(q, &owner_list)))).collect();
            handles.into_iter().map(|h| h.map(|h| h.join().unwrap_or_else(|_| Err(anyhow::anyhow!("search failed"))))).collect()
        });
        let mut local: BTreeSet<&String> = BTreeSet::new();
        let mut remote_ids: BTreeSet<String> = BTreeSet::new();
        let mut per_query = Vec::new();
        for (q, r) in unique.iter().zip(remote) {
            let lower = q.to_lowercase();
            let matches: Vec<&String> = ids.iter().filter(|id| id.to_lowercase().contains(&lower)).collect();
            let mut entry = QueryResult { query: q.to_string(), remote_count: 0, local_count: matches.len(), error: None };
            match r {
                Some(Ok(found)) => {
                    entry.remote_count = found.len();
                    remote_ids.extend(found);
                }
                Some(Err(e)) => entry.error = Some(format!("{e:#}")),
                None => {}
            }
            per_query.push(entry);
            local.extend(matches);
        }
        Ok(SearchResult {
            remote: remote_ids.into_iter().collect(),
            local: local.into_iter().cloned().collect(),
            per_query,
            has_workspace: ws.is_some(),
            owners_used,
            remote_available,
        })
    }

    /// Creates a scope on bit.cloud (only an admin of its owner may); one that's there already isn't an error. In a
    /// workspace, bit.cloud describes the scope from the packages of the workspace's components on it.
    pub fn create(&self, input: ScopeCreateInput, p: &Progress) -> anyhow::Result<ScopeCreated> {
        use bit_core::scope_create::{create_one, NewScope, Outcome};
        let ScopeCreateInput { scope, description, display_name, public } = input;
        let remote = bit_core::remote::Remote::new_at(&self.host.cwd);
        if !remote.cloud_api_allowed() {
            anyhow::bail!("bit.cloud is off (BITX_BIT_CLOUD=off): not creating scope {scope}");
        }
        // the workspace's components on that scope, if run in one (bit.cloud describes the scope from them)
        let packages = workspace_at(&self.host.cwd)
            .ok()
            .and_then(|ws| Some(bit_core::package_naming::package_hints(&ws.root, &ws.bitmap().ok()?.entries, |id| id.scope == scope).remove(&scope).unwrap_or_default()))
            .unwrap_or_default();
        p.step("creating the scope")?;
        let outcome = create_one(&remote, &scope, &NewScope { description, display_name, public, packages })?;
        Ok(ScopeCreated { created: outcome == Outcome::Created, already_exists: outcome == Outcome::AlreadyExists, scope })
    }

    /// Changes a bit.cloud scope's display name, description or visibility (a scope admin's).
    pub fn update(&self, input: ScopeUpdateInput, p: &Progress) -> anyhow::Result<ScopeUpdated> {
        use bit_core::scope_update::{update_one, Changes};
        let ScopeUpdateInput { scope, display_name, description, public } = input;
        let remote = bit_core::remote::Remote::new_at(&self.host.cwd);
        if !remote.cloud_api_allowed() {
            anyhow::bail!("bit.cloud is off (BITX_BIT_CLOUD=off): not updating scope {scope}");
        }
        if !remote.is_logged_in() {
            anyhow::bail!("not logged in: run `{} login`", bit_core::program::BIT);
        }
        p.step("updating the scope")?;
        let out = update_one(&remote, &scope, &Changes { display_name, description, public })?;
        Ok(ScopeUpdated { scope, changed: out.changed, before: out.before.to_json(), after: out.after.to_json(), core: out })
    }

    /// Deletes (archives) lanes on their remote: bit.cloud's, or a file remote's. Works outside a workspace.
    pub fn remove_lanes(&self, input: RemoteLanesRemoveInput, p: &Progress) -> anyhow::Result<RemoteLanesRemoved> {
        let ids = input
            .lanes
            .iter()
            .map(|n| bit_core::heads::LaneId::parse(n).filter(|l| !l.scope.is_empty()).ok_or_else(|| anyhow::anyhow!("\"{n}\": a remote lane is named by its full id, scope/name")))
            .collect::<anyhow::Result<Vec<_>>>()?;
        p.step("deleting remote lanes")?;
        Ok(RemoteLanesRemoved { removed: bit_core::remote::Remote::new_at(&self.host.cwd).delete_lanes(&ids, input.force)? })
    }

    fn remove_lanes_api(&self, input: RemoteLanesRemoveInput, p: &Progress) -> Result<RemoteLanesRemoved> {
        self.remove_lanes(input, p).map_err(classify)
    }

    fn create_api(&self, input: ScopeCreateInput, p: &Progress) -> Result<ScopeCreated> {
        self.create(input, p).map_err(classify)
    }
    fn update_api(&self, input: ScopeUpdateInput, p: &Progress) -> Result<ScopeUpdated> {
        self.update(input, p).map_err(classify)
    }

    fn set_api(&self, input: ScopeSetInput, p: &Progress) -> Result<ScopeSet> {
        self.set(input, p).map_err(classify)
    }
    fn rename_api(&self, input: ScopeRenameInput, p: &Progress) -> Result<Vec<Renamed>> {
        self.rename(input, p).map_err(classify)
    }
    fn rename_owner_api(&self, input: OwnerRenameInput, p: &Progress) -> Result<Vec<Renamed>> {
        self.rename_owner(input, p).map_err(classify)
    }
    fn fork_api(&self, input: ScopeForkInput, p: &Progress) -> Result<Vec<Forked>> {
        self.fork(input, p).map_err(classify)
    }
    fn search_api(&self, input: SearchInput, p: &Progress) -> Result<SearchResult> {
        self.search(input, p).map_err(classify)
    }
}

fn renamed(reports: Vec<bit_core::rename::RenameReport>) -> Vec<Renamed> {
    reports
        .into_iter()
        .map(|r| Renamed { source: r.source.to_string(), target: r.target.to_string(), exported: r.exported, refactored: r.refactored.iter().map(|i| i.to_string()).collect() })
        .collect()
}

impl Capability for RemoteScopes {
    const ID: &'static str = "cocycles.cloud/remote-scopes";
    type Deps = (Host, Remote);
    type Config = serde_json::Value;
    fn new((host, _remote): (Arc<Host>, Arc<Remote>), _: serde_json::Value) -> Result<Self> {
        Ok(RemoteScopes { host })
    }
    fn api(api: &mut Api<Self>) {
        api.write("scope.set", Self::set_api);
        api.write("scope.rename", Self::rename_api);
        api.write("scope.rename-owner", Self::rename_owner_api);
        api.write("scope.fork", Self::fork_api);
        api.sensitive_write("scope.create", Self::create_api);
        api.sensitive_write("scope.update", Self::update_api);
        api.sensitive_write("lanes.remove-remote", Self::remove_lanes_api);
        api.read("units.search", Self::search_api);
        api.read("units.remote-log", Self::log_api);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// ripple

/// Ripple CI: bit.cloud's builds of exported components: reading jobs, and retrying, stopping and simulating them.
pub struct Ripple {
    host: Arc<Host>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct JobListInput {
    /// every owner's jobs (default: the workspace's owner, unless lane or scope is given)
    pub all: bool,
    pub owner: Option<String>,
    pub scope: Option<String>,
    /// `scope/name`
    pub lane: Option<String>,
    /// jobs whose user's name contains this
    pub user: Option<String>,
    /// a phase: SUCCESS, FAILURE, RUNNING…
    pub status: Option<String>,
    /// how many (default 20); a string, as the CLI flag takes it
    pub limit: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct JobList {
    /// the jobs as bit.cloud returned them, newest first
    #[schemars(with = "Vec<Value>")]
    pub jobs: Vec<RippleJob>,
    /// the owner the list was filtered by
    pub owner: Option<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct JobStatusInput {
    /// the job's ID, slug or bit.cloud URL; absent: the current lane's latest job, else the last export's
    pub job: Option<String>,
    /// the lane whose latest job to show, `scope/name`
    pub lane: Option<String>,
    /// also this component's build tasks in the job
    pub component: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct JobDetails {
    /// the job as bit.cloud returned it; absent when none was found
    #[schemars(with = "Option<Value>")]
    pub job: Option<RippleJob>,
    /// the job's page on bit.cloud
    pub url: Option<String>,
    /// the component's build tasks (when asked for and the job was found; absent from bit.cloud's answer: null)
    #[schemars(with = "Option<Value>")]
    pub component_build: Option<Option<ComponentBuildSummary>>,
    /// how the job was found
    #[schemars(with = "Option<String>")]
    pub source: Option<JobSource>,
    /// the workspace's last export, when the job was found from it
    #[schemars(with = "Option<Value>")]
    pub last_export: Option<LastExport>,
    /// why no job was found
    pub error: Option<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct JobErrorsInput {
    /// the job's ID, slug or bit.cloud URL; absent: the current lane's latest job, else the last export's
    pub job: Option<String>,
    /// the lane whose latest job to report on, `scope/name`
    pub lane: Option<String>,
    /// the failed containers' whole logs, not only their error sections
    pub full_log: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct JobErrors {
    #[schemars(with = "Option<Value>")]
    pub job: Option<RippleJob>,
    pub url: Option<String>,
    /// the job's containers: the components each built and its phase
    #[schemars(with = "Vec<Value>")]
    pub ci_nodes: Vec<CiGraphNode>,
    /// per failed container, its log's error lines (or the whole log)
    pub container_logs: Map<String, Value>,
    #[schemars(with = "Option<String>")]
    pub source: Option<JobSource>,
    #[schemars(with = "Option<Value>")]
    pub last_export: Option<LastExport>,
    pub error: Option<String>,
    /// the workspace's checked-out lane, `scope/name`
    pub current_lane: Option<String>,
    /// the build report the CLI prints from
    #[serde(skip)]
    #[schemars(skip)]
    pub report: Option<JobBuildReport>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct JobActionInput {
    /// the job's ID, slug or bit.cloud URL; absent: the current lane's latest job, else the last export's
    pub job: Option<String>,
    /// the lane whose latest job to act on, `scope/name`
    pub lane: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct JobAction {
    /// the job's ID acted on; absent when none was found
    pub job_id: Option<String>,
    /// bit.cloud's answer (retry: the new job); absent when it refused, or no job was found
    #[schemars(with = "Option<Value>")]
    pub job: Option<RippleJob>,
    /// the answered job's page on bit.cloud
    pub url: Option<String>,
    /// why no job was found (or why it can't be acted on): nothing was sent
    pub error: Option<String>,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SimulateInput {
    /// the lane, `scope/name` (default: the current lane, which must have been exported)
    pub lane: Option<String>,
    /// comma-separated scopes to search for the lane's dependents (default: the lane's scope)
    pub scopes: Option<String>,
    /// comma-separated owners to search for the lane's dependents
    pub owners: Option<String>,
    /// comma-separated scopes to leave out
    pub exclude_scopes: Option<String>,
    /// bit.cloud isn't asked again past this instant (the caller's `--wait-timeout`; in-process callers only)
    #[serde(skip)]
    pub deadline: Option<std::time::Instant>,
    /// the caller has just exported the lane: it isn't checked for never having been (in-process callers only)
    #[serde(skip)]
    pub exported: bool,
}

/// Ripple answered a simulation request without a job (bit-core's answer `None`), its message as before: a caller
/// that reports this apart from a failure can tell it by downcast.
#[derive(Debug)]
pub struct NoSimulationStarted(pub String);

impl std::fmt::Display for NoSimulationStarted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "failed to start a simulation for lane \"{}\"", self.0)
    }
}

impl std::error::Error for NoSimulationStarted {}

#[derive(Serialize, JsonSchema)]
pub struct Simulation {
    /// the simulated lane, `scope/name`
    pub lane_id: String,
    /// the started job, as bit.cloud returned it
    #[schemars(with = "Value")]
    pub job: RippleJob,
    /// where Ripple searches for the lane's dependents
    #[schemars(with = "Value")]
    pub network: bit_core::ripple::SimulateNetwork,
    /// the job's page on bit.cloud
    pub url: String,
    /// no scopes or owners given: the search is the lane's own scope
    pub defaulted_to_lane_scope: bool,
}

impl Ripple {
    /// Asks Ripple to run a failed job again.
    pub fn retry(&self, input: JobActionInput, _: &Progress) -> anyhow::Result<JobAction> {
        self.act(input, bit_core::ripple::RETRYABLE, |c, id| c.retry_job(id))
    }

    /// Stops a running job.
    pub fn stop(&self, input: JobActionInput, _: &Progress) -> anyhow::Result<JobAction> {
        self.act(input, bit_core::ripple::STOPPABLE, |c, id| c.stop_job(id))
    }

    fn act(&self, input: JobActionInput, check: bit_core::ripple::PhaseCheck, send: impl Fn(&Client, &str) -> anyhow::Result<Option<RippleJob>>) -> anyhow::Result<JobAction> {
        let client = Client::new()?;
        let resolved = match client.resolve_job_id(&self.context(), input.job.as_deref(), input.lane.as_deref(), Some(check))? {
            Ok(r) => r,
            Err(e) => return Ok(JobAction { job_id: None, job: None, url: None, error: Some(e) }),
        };
        let job = send(&client, &resolved.id)?;
        Ok(JobAction { url: job.as_ref().map(|j| client.job_url(j)), job, job_id: Some(resolved.id), error: None })
    }

    /// Starts a simulation of a lane: Ripple builds the lane components' dependents against the lane, publishing
    /// nothing.
    pub fn simulate(&self, input: SimulateInput, _: &Progress) -> anyhow::Result<Simulation> {
        let SimulateInput { lane, scopes, owners, exclude_scopes, deadline, exported } = input;
        let mut ctx = self.context();
        if exported {
            ctx.lane_never_exported = false;
        }
        let plan = bit_core::ripple::plan_simulation(&ctx, &bit_core::ripple::SimulateFlags { lane, scopes, owners, exclude_scopes })?;
        let client = Client::new()?;
        let client = match deadline {
            Some(at) => client.with_deadline(at),
            None => client,
        };
        let Some(job) = client.simulate_lane(&plan.lane_id, &plan.network)? else {
            return Err(NoSimulationStarted(plan.lane_id).into());
        };
        Ok(Simulation { url: client.job_url(&job), job, lane_id: plan.lane_id, network: plan.network, defaulted_to_lane_scope: plan.defaulted_to_lane_scope })
    }

    fn retry_api(&self, input: JobActionInput, p: &Progress) -> Result<JobAction> {
        self.retry(input, p).map_err(classify)
    }
    fn stop_api(&self, input: JobActionInput, p: &Progress) -> Result<JobAction> {
        self.stop(input, p).map_err(classify)
    }
    fn simulate_api(&self, input: SimulateInput, p: &Progress) -> Result<Simulation> {
        self.simulate(input, p).map_err(classify)
    }

    fn context(&self) -> WorkspaceContext {
        WorkspaceContext::detect(&self.host.cwd)
    }

    pub fn list(&self, input: JobListInput, _: &Progress) -> anyhow::Result<JobList> {
        let client = Client::new()?;
        let ctx = self.context();
        let limit = match &input.limit {
            None => 20,
            Some(l) => match leading_int(l) {
                Some(n) if n >= 1 => n as usize,
                _ => anyhow::bail!("Invalid --limit value \"{l}\". Expected a positive integer."),
            },
        };
        let owner = if !input.all && input.lane.is_none() && input.scope.is_none() { input.owner.clone().or_else(|| ctx.default_owner()) } else { input.owner.clone() };
        let filters = JobFilters { lanes: input.lane.clone().map(|l| vec![l]), owners: owner.clone().map(|o| vec![o]), scopes: input.scope.clone().map(|s| vec![s]), status: input.status.as_ref().map(|s| s.to_uppercase()) };
        // the user filter isn't server-side: overfetch, then filter
        let fetch = if input.user.is_some() { (limit * 5).max(100) } else { limit };
        let mut jobs = client.list_jobs(&filters, fetch, None)?;
        if let Some(user) = &input.user {
            let user = user.to_lowercase();
            jobs.retain(|j| j.user.as_ref().and_then(|u| u.username.as_ref()).is_some_and(|u| u.to_lowercase().contains(&user)));
        }
        jobs.truncate(limit);
        Ok(JobList { jobs, owner })
    }

    /// A job's details (legacy `ripple log`).
    pub fn status(&self, input: JobStatusInput, _: &Progress) -> anyhow::Result<JobDetails> {
        let client = Client::new()?;
        let ctx = self.context();
        let found = client.resolve_full_job(&ctx, input.job.as_deref(), input.lane.as_deref())?;
        let component_build = match (&input.component, &found.job) {
            (Some(c), Some(job)) => Some(client.component_build_summary(job, c)?),
            _ => None,
        };
        Ok(JobDetails {
            url: found.job.as_ref().map(|j| client.job_url(j)),
            job: found.job,
            component_build,
            source: found.source,
            last_export: found.last_export,
            error: found.error,
        })
    }

    /// A job's build failures, with the failed containers' logs.
    pub fn errors(&self, input: JobErrorsInput, _: &Progress) -> anyhow::Result<JobErrors> {
        let client = Client::new()?;
        let ctx = self.context();
        let found = client.errors_job(&ctx, input.job.as_deref(), input.lane.as_deref())?;
        let report = found.job.as_ref().map(|j| client.build_report(j));
        let container_logs: Map<String, Value> = report
            .iter()
            .flat_map(|r| &r.failed)
            .map(|f| {
                let log = f.log.clone().unwrap_or_default();
                let lines = if input.full_log { log } else { bit_core::ripple::extract_errors_from_log(&log) };
                (f.container_name.clone(), json!(lines))
            })
            .collect();
        Ok(JobErrors {
            url: found.job.as_ref().map(|j| client.job_url(j)),
            job: found.job,
            ci_nodes: report.as_ref().map(|r| r.nodes.clone()).unwrap_or_default(),
            container_logs,
            source: found.source,
            last_export: found.last_export,
            error: found.error,
            current_lane: ctx.current_lane,
            report,
        })
    }

    fn list_api(&self, input: JobListInput, p: &Progress) -> Result<JobList> {
        self.list(input, p).map_err(classify)
    }
    fn status_api(&self, input: JobStatusInput, p: &Progress) -> Result<JobDetails> {
        self.status(input, p).map_err(classify)
    }
    fn errors_api(&self, input: JobErrorsInput, p: &Progress) -> Result<JobErrors> {
        self.errors(input, p).map_err(classify)
    }
}

/// JS parseInt: the leading integer of a string
fn leading_int(s: &str) -> Option<i64> {
    let t = s.trim_start();
    let end = t.char_indices().find(|(i, c)| !(c.is_ascii_digit() || (*i == 0 && (*c == '-' || *c == '+')))).map_or(t.len(), |(i, _)| i);
    t[..end].parse().ok()
}

impl Capability for Ripple {
    const ID: &'static str = "cocycles.cloud/ripple";
    type Deps = (Host, Account);
    type Config = serde_json::Value;
    fn new((host, _account): (Arc<Host>, Arc<Account>), _: serde_json::Value) -> Result<Self> {
        Ok(Ripple { host })
    }
    fn api(api: &mut Api<Self>) {
        api.read("ripple.list", Self::list_api);
        api.read("ripple.status", Self::status_api);
        api.read("ripple.errors", Self::errors_api);
        api.sensitive_write("ripple.retry", Self::retry_api);
        api.sensitive_write("ripple.stop", Self::stop_api);
        api.sensitive_write("ripple.simulate", Self::simulate_api);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// change requests

/// Change requests: a lane proposed for merging on bit.cloud. Reading a lane's, and creating, editing, closing and
/// reopening them (`ci`'s flows keep them in step with pull requests through these).
pub struct ChangeRequestsCap {
    _account: Arc<Account>,
    /// bit.cloud's change request API, made on first use and kept: a flow's calls share one client (one config
    /// read, one token lookup, one connection pool), as when the flow held the client itself
    client: std::sync::Mutex<Option<Arc<ChangeRequests>>>,
}

/// A change request, by its lane and per-scope number.
#[derive(Deserialize, JsonSchema, Clone)]
#[serde(deny_unknown_fields)]
pub struct CrRef {
    /// its lane, `scope/name` (the change request's scope is the lane's)
    pub lane: String,
    /// its per-scope number
    pub number: u64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CrCreateInput {
    /// the lane, `scope/name`: it must be on bit.cloud
    pub lane: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// the git pull request it mirrors (sent only with BITX_CR_GIT_SOURCE=1)
    #[serde(default)]
    pub git: Option<CrGitSource>,
}

#[derive(Deserialize, JsonSchema, Clone)]
#[serde(deny_unknown_fields)]
pub struct CrGitSource {
    /// github, gitlab, azure-devops, bitbucket…
    pub provider: String,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub pr_number: Option<u64>,
    #[serde(default)]
    pub pr_url: Option<String>,
    pub branch: String,
    #[serde(default)]
    pub base_branch: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CrEditInput {
    /// its lane, `scope/name`
    pub lane: String,
    /// its per-scope number
    pub number: u64,
    pub title: String,
    pub description: String,
}

#[derive(Serialize, JsonSchema)]
pub struct CrChanged {
    /// the change request as bit.cloud returned it after the change
    #[schemars(with = "Value")]
    pub change_request: ChangeRequest,
    /// its page on bit.cloud
    pub url: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CrStatusInput {
    /// the lane, `scope/name`
    pub lane: String,
}

#[derive(Serialize, JsonSchema)]
pub struct CrStatus {
    /// the lane's open change request, else its latest; absent when it never had one
    #[schemars(with = "Option<Value>")]
    pub change_request: Option<ChangeRequest>,
    /// its page on bit.cloud
    pub url: Option<String>,
}

impl ChangeRequestsCap {
    /// bit.cloud's change request API (bit-core's error when it can't be made: bit.cloud off).
    fn client(&self) -> anyhow::Result<Arc<ChangeRequests>> {
        let mut slot = self.client.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = slot.as_ref() {
            return Ok(c.clone());
        }
        let c = Arc::new(ChangeRequests::new()?);
        *slot = Some(c.clone());
        Ok(c)
    }

    /// There's a token to send.
    pub fn logged_in(&self) -> anyhow::Result<bool> {
        Ok(self.client()?.logged_in())
    }

    /// The bit.cloud domain change request pages are on.
    pub fn cloud_domain(&self) -> anyhow::Result<String> {
        Ok(self.client()?.cloud_domain().to_string())
    }

    pub fn status(&self, input: CrStatusInput, _: &Progress) -> anyhow::Result<CrStatus> {
        let crs = self.client()?;
        let change_request = crs.find_by_lane(&input.lane)?;
        Ok(CrStatus { url: change_request.as_ref().map(|c| c.url(crs.cloud_domain())), change_request })
    }

    /// Opens a change request of a lane on bit.cloud.
    pub fn create(&self, input: CrCreateInput, _: &Progress) -> anyhow::Result<CrChanged> {
        let crs = self.client()?;
        let git = input.git.map(|g| bit_core::change_request::GitSource { provider: g.provider, repo: g.repo, pr_number: g.pr_number, pr_url: g.pr_url, branch: g.branch, base_branch: g.base_branch });
        let cr = crs.create(&input.lane, &input.title, &input.description, git.as_ref())?;
        Ok(changed(&crs, cr))
    }

    /// Changes a change request's title and description.
    pub fn edit(&self, input: CrEditInput, _: &Progress) -> anyhow::Result<CrChanged> {
        let crs = self.client()?;
        let cr = crs.edit(&by_ref(&CrRef { lane: input.lane, number: input.number }), &input.title, &input.description)?;
        Ok(changed(&crs, cr))
    }

    /// Closes a change request.
    pub fn close(&self, input: CrRef, _: &Progress) -> anyhow::Result<CrChanged> {
        let crs = self.client()?;
        let cr = crs.close(&by_ref(&input))?;
        Ok(changed(&crs, cr))
    }

    /// Opens a closed change request again.
    pub fn reopen(&self, input: CrRef, _: &Progress) -> anyhow::Result<CrChanged> {
        let crs = self.client()?;
        let cr = crs.reopen(&by_ref(&input))?;
        Ok(changed(&crs, cr))
    }

    fn status_api(&self, input: CrStatusInput, p: &Progress) -> Result<CrStatus> {
        self.status(input, p).map_err(classify)
    }
    fn create_api(&self, input: CrCreateInput, p: &Progress) -> Result<CrChanged> {
        self.create(input, p).map_err(classify)
    }
    fn edit_api(&self, input: CrEditInput, p: &Progress) -> Result<CrChanged> {
        self.edit(input, p).map_err(classify)
    }
    fn close_api(&self, input: CrRef, p: &Progress) -> Result<CrChanged> {
        self.close(input, p).map_err(classify)
    }
    fn reopen_api(&self, input: CrRef, p: &Progress) -> Result<CrChanged> {
        self.reopen(input, p).map_err(classify)
    }
}

/// bit-core's change request for a reference: its mutations take only the scope (the lane's) and the number.
fn by_ref(r: &CrRef) -> ChangeRequest {
    ChangeRequest { number: r.number, slug: String::new(), name: String::new(), description: String::new(), status: String::new(), lane: r.lane.clone(), lane_hash: None }
}

fn changed(crs: &ChangeRequests, cr: ChangeRequest) -> CrChanged {
    CrChanged { url: cr.url(crs.cloud_domain()), change_request: cr }
}

impl Capability for ChangeRequestsCap {
    const ID: &'static str = "cocycles.cloud/change-requests";
    type Deps = (Account,);
    type Config = serde_json::Value;
    fn new((account,): (Arc<Account>,), _: serde_json::Value) -> Result<Self> {
        Ok(ChangeRequestsCap { _account: account, client: Default::default() })
    }
    fn api(api: &mut Api<Self>) {
        api.read("cr.status", Self::status_api);
        api.sensitive_write("cr.create", Self::create_api);
        api.sensitive_write("cr.edit", Self::edit_api);
        api.sensitive_write("cr.close", Self::close_api);
        api.sensitive_write("cr.reopen", Self::reopen_api);
    }
}
