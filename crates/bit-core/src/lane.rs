//! Lanes: create (and later switch/merge). Writes what legacy `bit lane create` writes
//! (scopes/scope/objects/models/lane.ts Lane.create + LaneHistory), in one transaction.

use crate::program::BIT;
use std::path::Path;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::hash::{random_hash, sha1_hex};
use crate::heads::{diverge_unexported, Heads, Lane, LaneId, RemoteRefs, VersionGraph};
use crate::models::{ComponentId, ModelComponent};
use crate::object::{ObjectType, RawObject};
use crate::remote::GlobalConfig;
use crate::repo::{read_json_opt, Repository, Transaction};
use crate::workspace::Workspace;

/// Who is acting: Bit's `user.name`/`user.email`, falling back to git's config (like legacy's getConfig).
pub struct Identity {
    pub username: Option<String>,
    pub email: Option<String>,
}

impl Identity {
    pub fn load(ws_root: &Path) -> Self {
        let cfg = GlobalConfig::load();
        let git = git_user(ws_root);
        Identity {
            username: cfg.get("user.name").or_else(|| git.0.clone()),
            email: cfg.get("user.email").or(git.1),
        }
    }
}

/// `[user] name/email` from the repo's `.git/config`, then `~/.gitconfig` (no git process).
fn git_user(ws_root: &Path) -> (Option<String>, Option<String>) {
    let home = crate::platform::home_dir();
    let (mut name, mut email) = (None, None);
    for path in [ws_root.join(".git").join("config"), home.join(".gitconfig")] {
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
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

pub fn now_ms() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().to_string())
        .unwrap_or_default()
}

/// The lane's LaneHistory with one more entry: `message`, by `who`, recording the heads of `lane_v` (the Lane
/// object as it's being written) - legacy LaneHistory.addHistory.
pub(crate) fn history_with_entry(
    repo: &Repository,
    lane: &Lane,
    lane_v: &Value,
    who: &Identity,
    message: &str,
) -> Result<RawObject> {
    let mut log = serde_json::Map::new();
    if let Some(u) = &who.username {
        log.insert("username".into(), u.clone().into());
    }
    if let Some(e) = &who.email {
        log.insert("email".into(), e.clone().into());
    }
    log.insert("message".into(), message.into());
    log.insert("date".into(), now_ms().into());
    let comps: Vec<&Value> = lane_v["components"]
        .as_array()
        .map(|cs| cs.iter().collect())
        .unwrap_or_default();
    let with_head = |c: &Value| {
        Value::from(format!(
            "{}/{}@{}",
            c["id"]["scope"].as_str().unwrap_or(""),
            c["id"]["name"].as_str().unwrap_or(""),
            c["head"].as_str().unwrap_or("")
        ))
    };
    let mut entry = serde_json::Map::new();
    entry.insert("log".into(), Value::Object(log));
    entry.insert(
        "components".into(),
        comps.iter().map(|c| with_head(c)).collect(),
    );
    let deleted: Vec<Value> = comps
        .iter()
        .filter(|c| c["isDeleted"] == true)
        .map(|c| with_head(c))
        .collect();
    if !deleted.is_empty() {
        entry.insert("deleted".into(), deleted.into());
    }
    entry.insert(
        "updateDependents".into(),
        lane_v["updateDependents"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into(),
    );
    let hist_hash = sha1_hex(format!("{}:LaneHistory", lane.hash).as_bytes());
    let mut history = match repo.load(&hist_hash)? {
        Some(o) => o.json_value()?,
        None => {
            json!({ "name": lane.id.name, "scope": lane.id.scope, "laneHash": lane.hash, "history": {} })
        }
    };
    history["history"][uuid::Uuid::new_v4().to_string()] = Value::Object(entry);
    RawObject::json(ObjectType::LaneHistory, hist_hash, &history)
}

pub struct CreatedLane {
    pub id: LaneId,
    pub hash: String,
    pub forked_from: Option<LaneId>,
    pub components: usize,
    /// components whose unexported snaps on main moved to the new lane
    pub moved_from_main: Vec<ComponentId>,
}

/// `bitx lane create <name> [--scope]`: a new lane, forked from the current one (if any), checked out.
/// Legacy isValidLaneName: lowercase alphanumerics and `$ - _ !`, at most 800 characters.
fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 800
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "$-_!".contains(c))
    {
        bail!("lane \"{name}\" has invalid characters. lane name can only contain alphanumeric, lowercase characters, and the following [\"-\", \"_\", \"$\", \"!\"]");
    }
    Ok(())
}

/// `bitx lane rename <new-name> [--lane-name <lane>]` (legacy LanesMain.rename): the local lane's name in
/// its Lane object, index.json, scope.json (tracking, new) and .bitmap, with a LaneHistory entry. The remote
/// lane is renamed by the next export. Returns the previous name.
pub fn rename(ws: &Workspace, new_name: &str, lane_name: Option<&str>) -> Result<String> {
    validate_name(new_name)?;
    let repo = Repository::open(&ws.scope_path)?;
    let mut bitmap = ws.bitmap()?;
    let current = bitmap.lane_id().and_then(|l| LaneId::parse(&l));
    let scope_json_path = repo.path.join("scope.json");
    let mut sj = read_json_opt(&scope_json_path)?.unwrap_or_else(|| json!({}));
    let tracked = |sj: &Value, local: &str| -> Option<Value> {
        sj["lanes"]["tracking"]
            .as_array()?
            .iter()
            .find(|t| t["localLane"] == local)
            .cloned()
    };
    if let Some(t) = tracked(&sj, new_name) {
        bail!(
            "unable to rename to {new_name}. this name is already used to track: {}/{}",
            t["remoteLane"].as_str().unwrap_or(""),
            t["remoteScope"].as_str().unwrap_or("")
        );
    }
    let id = match lane_name {
        Some(n) => {
            match LaneId::parse(n) {
                Some(id) => id,
                None => {
                    let index = repo.read_index()?;
                    let found: Vec<LaneId> = index
                        .lanes
                        .iter()
                        .filter(|l| l.name == n)
                        .filter_map(|l| {
                            Some(LaneId {
                                scope: l.scope.clone()?,
                                name: l.name.clone(),
                            })
                        })
                        .collect();
                    match found.as_slice() {
                    [one] => one.clone(),
                    [] => bail!("unable to find a local lane \"{n}\""),
                    _ => bail!("more than one local lane is named \"{n}\": use the full id (scope/{n})"),
                }
                }
            }
        }
        None => current.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "you're on main, which can't be renamed: pass the lane to rename (--lane-name)"
            )
        })?,
    };
    let lane = Lane::load(&repo, &id)?
        .ok_or_else(|| anyhow::anyhow!("unable to find a local lane \"{id}\""))?;
    let old = id.name.clone();
    if old == new_name {
        bail!("the lane is already named \"{new_name}\"");
    }

    // the Lane object (its hash stays), and a LaneHistory entry
    let mut lv = repo.load_required(&lane.hash)?.json_value()?;
    lv["name"] = new_name.into();
    let who = Identity::load(&ws.root);
    let mut log = serde_json::Map::new();
    if let Some(u) = &who.username {
        log.insert("username".into(), u.clone().into());
    }
    if let Some(e) = &who.email {
        log.insert("email".into(), e.clone().into());
    }
    log.insert(
        "message".into(),
        format!("rename lane from \"{old}\" to \"{new_name}\"").into(),
    );
    log.insert("date".into(), now_ms().into());
    let comp_strs: Vec<Value> = lv["components"]
        .as_array()
        .map(|cs| {
            cs.iter()
                .map(|c| {
                    format!(
                        "{}/{}@{}",
                        c["id"]["scope"].as_str().unwrap_or(""),
                        c["id"]["name"].as_str().unwrap_or(""),
                        c["head"].as_str().unwrap_or("")
                    )
                    .into()
                })
                .collect()
        })
        .unwrap_or_default();
    let hist_hash = sha1_hex(format!("{}:LaneHistory", lane.hash).as_bytes());
    let mut history = match repo.load(&hist_hash)? {
        Some(o) => o.json_value()?,
        // created from the renamed lane; an existing history keeps its (old) name, like legacy
        None => {
            json!({ "name": new_name, "scope": id.scope, "laneHash": lane.hash, "history": {} })
        }
    };
    let ud: Vec<Value> = lv["updateDependents"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if let Some(h) = history["history"].as_object_mut() {
        h.insert(
            uuid::Uuid::new_v4().to_string(),
            json!({ "log": Value::Object(log), "components": comp_strs, "updateDependents": ud }),
        );
    }

    // pointer files
    let index_path = repo.path.join("index.json");
    let mut index_v =
        read_json_opt(&index_path)?.unwrap_or_else(|| json!({ "components": [], "lanes": [] }));
    if let Some(e) = index_v["lanes"]
        .as_array_mut()
        .and_then(|ls| ls.iter_mut().find(|l| l["hash"] == lane.hash.as_str()))
    {
        e["id"]["name"] = new_name.into();
    }
    if let Some(lanes) = sj.get_mut("lanes").and_then(|l| l.as_object_mut()) {
        if let Some(t) = lanes.get_mut("tracking").and_then(|t| t.as_array_mut()) {
            t.retain(|x| x["localLane"] != old.as_str());
            t.push(
                json!({ "localLane": new_name, "remoteLane": new_name, "remoteScope": id.scope }),
            );
        }
        if let Some(n) = lanes.get_mut("new").and_then(|n| n.as_array_mut()) {
            for l in n.iter_mut().filter(|l| *l == old.as_str()) {
                *l = new_name.into();
            }
        }
    }
    let on_it = current.as_ref() == Some(&id);
    if on_it {
        if let Some(l) = bitmap.lane.as_mut() {
            l["id"]["name"] = new_name.into();
        }
    }

    let mut txn = Transaction::new();
    txn.replace_object(RawObject::json(ObjectType::Lane, lane.hash.clone(), &lv)?);
    txn.replace_object(RawObject::json(
        ObjectType::LaneHistory,
        hist_hash,
        &history,
    )?);
    txn.file(
        index_path,
        format!("{}\n", crate::json::stringify_indent(&index_v, 2)?),
    )
    .file(scope_json_path, crate::json::stringify_indent(&sj, 4)?);
    if on_it {
        for (path, content) in ws.bitmap_files(&bitmap)? {
            txn.file(path, content);
        }
    }
    txn.commit(&repo)?;
    Ok(old)
}

pub fn create(ws: &Workspace, name: &str, scope: Option<&str>) -> Result<CreatedLane> {
    create_with_hash(ws, name, scope, None)
}

/// [`create`], the Lane object under `hash` when given (else a random one, as legacy's Lane.create). A CI lane that
/// mirrors a git branch is re-created under the hash it had: bit.cloud binds a change request to its source lane's
/// hash when it's created, so the same lane object is what keeps the change request on the lane.
pub fn create_with_hash(
    ws: &Workspace,
    name: &str,
    scope: Option<&str>,
    hash: Option<&str>,
) -> Result<CreatedLane> {
    validate_name(name)?;
    if let Some(h) = hash.filter(|h| !crate::hash::is_hash(h)) {
        bail!("\"{h}\" isn't a lane hash");
    }
    let repo = Repository::open(&ws.scope_path)?;
    let mut bitmap = ws.bitmap()?;
    // like legacy: forked from a lane, the new lane goes to that lane's scope (its history is there); from main,
    // to the workspace's default scope
    let current_scope = bitmap
        .lane_id()
        .and_then(|l| LaneId::parse(&l))
        .map(|l| l.scope);
    let scope = match (scope, current_scope) {
        (Some(s), _) => s.to_string(),
        (None, Some(s)) => s,
        (None, None) => ws.default_scope()?.unwrap_or_else(|| "my-scope".into()),
    };
    let id = LaneId {
        scope: scope.clone(),
        name: name.to_string(),
    };
    let index = repo.read_index()?;
    if index
        .lanes
        .iter()
        .any(|l| l.name == id.name && l.scope.as_deref() == Some(id.scope.as_str()))
    {
        bail!("lane {id} already exists");
    }

    // forked from the current lane: it starts with that lane's components
    let current = bitmap.lane_id().and_then(|l| LaneId::parse(&l));
    let (forked_from, components): (Option<LaneId>, Vec<Value>) = match &current {
        Some(cur) => {
            let lane = Lane::load(&repo, cur)?;
            // an unexported lane doesn't exist on the remote: the new one is forked from what that one was (legacy)
            let forked = match &lane {
                Some(l) if l.is_new => l.forked_from.clone(),
                _ => Some(cur.clone()),
            };
            let comps = lane
                .map(|l| {
                    // a component deleted on the lane isn't carried to the new one (legacy); one the workspace has
                    // at a snap starts from that snap, not from the lane's head (an out-of-date workspace)
                    let ws_snap = |cid: &ComponentId| bitmap.entries.iter().find(|e| e.id() == *cid).map(|e| e.version().to_string()).filter(|v| crate::hash::is_hash(v));
                    let mut v: Vec<Value> = l
                        .components
                        .iter()
                        .filter(|(_, head)| !crate::import::head_is_deleted(&repo, head))
                        .map(|(cid, head)| json!({ "id": { "scope": cid.scope, "name": cid.name }, "head": ws_snap(cid).unwrap_or_else(|| head.clone()) }))
                        .collect();
                    v.sort_by(|a, b| a["id"]["name"].as_str().cmp(&b["id"]["name"].as_str()));
                    v
                })
                .unwrap_or_default();
            (forked, comps)
        }
        None => (None, vec![]),
    };

    let who = Identity::load(&ws.root);
    let date = now_ms();
    let hash = hash.map(String::from).unwrap_or_else(random_hash);
    // key order and pickBy(!!v) as in Lane.toObject
    let mut lane = serde_json::Map::new();
    lane.insert("name".into(), name.into());
    lane.insert("scope".into(), scope.clone().into());
    lane.insert("components".into(), Value::Array(components.clone()));
    let mut log = serde_json::Map::new();
    log.insert("date".into(), date.clone().into());
    if let Some(u) = &who.username {
        log.insert("username".into(), u.clone().into());
    }
    if let Some(e) = &who.email {
        log.insert("email".into(), e.clone().into());
    }
    lane.insert("log".into(), Value::Object(log));
    if let Some(f) = &forked_from {
        lane.insert(
            "forkedFrom".into(),
            json!({ "scope": f.scope, "name": f.name }),
        );
    }
    lane.insert("schema".into(), "1.0.0".into());
    // created from main: main's unexported snaps move to the lane (legacy moveStagedSnapsOfMainToLane)
    let mut moved_objects: Vec<RawObject> = Vec::new();
    let mut moved_from_main: Vec<ComponentId> = Vec::new();
    let mut components = components;
    if current.is_none() {
        let origin = json!({ "scope": scope, "name": name, "hash": hash });
        for m in staged_on_main(&repo, &bitmap)? {
            for v in &m.local {
                let mut ver = repo.load_required(v)?.json_value()?;
                // snaps of another lane (merged into main locally) were exported already
                if !ver["origin"]["lane"].is_null() {
                    continue;
                }
                let id = ver["origin"]
                    .get("id")
                    .cloned()
                    .unwrap_or_else(|| json!({ "scope": m.id.scope, "name": m.id.name }));
                ver["origin"] = json!({ "id": id, "lane": origin });
                moved_objects.push(RawObject::json(ObjectType::Version, v.clone(), &ver)?);
            }
            let mut comp = m.model.value.clone();
            if let Some(tags) = comp["versions"].as_object_mut() {
                tags.retain(|_, h| !m.local.iter().any(|l| h == l.as_str()));
            }
            if let Some(state) = comp["state"]["versions"].as_object_mut() {
                for l in &m.local {
                    state.shift_remove(l);
                }
            }
            match &m.remote_head {
                Some(r) => comp["head"] = r.clone().into(),
                None => {
                    comp.as_object_mut().map(|o| o.shift_remove("head"));
                }
            }
            moved_objects.push(RawObject::json(
                ObjectType::Component,
                m.model.hash.clone(),
                &comp,
            )?);
            moved_objects.push(crate::export::updated_version_history(
                &repo, &m.id, &m.local,
            )?);
            components
                .push(json!({ "id": { "scope": m.id.scope, "name": m.id.name }, "head": m.head }));
            moved_from_main.push(m.id);
        }
        lane.insert("components".into(), Value::Array(components.clone()));
    }
    let lane_obj = RawObject::json(ObjectType::Lane, hash.clone(), &Value::Object(lane))?;

    let mut hist_log = serde_json::Map::new();
    if let Some(u) = &who.username {
        hist_log.insert("username".into(), u.clone().into());
    }
    if let Some(e) = &who.email {
        hist_log.insert("email".into(), e.clone().into());
    }
    hist_log.insert("message".into(), "new lane".into());
    hist_log.insert("date".into(), now_ms().into());
    let comp_strs: Vec<Value> = components
        .iter()
        .map(|c| {
            format!(
                "{}/{}@{}",
                c["id"]["scope"].as_str().unwrap_or(""),
                c["id"]["name"].as_str().unwrap_or(""),
                c["head"].as_str().unwrap_or("")
            )
            .into()
        })
        .collect();
    let history = json!({
        "name": name,
        "scope": scope,
        "laneHash": hash,
        "history": { uuid::Uuid::new_v4().to_string(): { "log": Value::Object(hist_log), "components": comp_strs, "updateDependents": [] } },
    });
    let history_obj = RawObject::json(
        ObjectType::LaneHistory,
        sha1_hex(format!("{hash}:LaneHistory").as_bytes()),
        &history,
    )?;

    // pointer files
    let index_path = repo.path.join("index.json");
    let mut index_v =
        read_json_opt(&index_path)?.unwrap_or_else(|| json!({ "components": [], "lanes": [] }));
    if let Some(lanes) = index_v["lanes"].as_array_mut() {
        lanes.push(json!({ "id": { "name": name, "scope": scope }, "hash": hash }));
    }
    let scope_json_path = repo.path.join("scope.json");
    let mut sj = read_json_opt(&scope_json_path)?.unwrap_or_else(|| json!({}));
    {
        let lanes = sj
            .as_object_mut()
            .unwrap()
            .entry("lanes")
            .or_insert_with(|| json!({ "current": "main", "tracking": [], "new": [] }));
        let tracking = lanes
            .as_object_mut()
            .unwrap()
            .entry("tracking")
            .or_insert_with(|| json!([]));
        if let Some(t) = tracking.as_array_mut() {
            t.retain(|x| x["localLane"] != name);
            t.push(json!({ "localLane": name, "remoteLane": name, "remoteScope": scope }));
        }
        let new = lanes
            .as_object_mut()
            .unwrap()
            .entry("new")
            .or_insert_with(|| json!([]));
        if let Some(n) = new.as_array_mut() {
            n.push(name.into());
        }
    }
    bitmap.lane = Some(json!({ "id": { "name": name, "scope": scope }, "exported": false }));

    let mut txn = Transaction::new();
    // (replaced: a lane re-created under its hash may find that hash's objects from before in the local scope)
    txn.replace_object(lane_obj).replace_object(history_obj);
    for o in moved_objects {
        txn.replace_object(o);
    }
    txn.file(
        index_path,
        format!("{}\n", crate::json::stringify_indent(&index_v, 2)?),
    )
    .file(scope_json_path, crate::json::stringify_indent(&sj, 4)?);
    for (path, content) in ws.bitmap_files(&bitmap)? {
        txn.file(path, content);
    }
    txn.commit(&repo)?;
    Ok(CreatedLane {
        id,
        hash,
        forked_from,
        components: components.len(),
        moved_from_main,
    })
}

struct Staged {
    id: ComponentId,
    model: ModelComponent,
    head: String,
    remote_head: Option<String>,
    /// snaps on main that aren't on the remote, oldest first
    local: Vec<String>,
}

/// Components with snaps on main that weren't exported. Refuses (like legacy) when they can't move:
/// unexported tags, or a workspace that isn't on the main head.
fn staged_on_main(
    repo: &Repository,
    bitmap: &crate::workspace::bitmap::BitMap,
) -> Result<Vec<Staged>> {
    let refs = RemoteRefs::new(repo);
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for e in bitmap.entries.iter().filter(|e| !e.version().is_empty()) {
        let id = e.id();
        let Some(model) = ModelComponent::load(repo, &id)? else {
            continue;
        };
        let heads = Heads::populate(&model, None, &refs)?;
        let Some(head) = heads.head.clone() else {
            continue;
        };
        let graph = VersionGraph::load(repo, &id)?;
        if heads.remote_head.as_deref() == Some(head.as_str()) {
            // the workspace's version as a hash: .bitmap names tags by their version (`1.0.64`)
            let current = model
                .resolve(e.version())
                .unwrap_or_else(|| e.version().to_string());
            if !diverge_unexported(repo, &graph, &model, Some(&current), Some(&head))?
                .source_only
                .is_empty()
            {
                errors.push(format!(
                    "{id} - the workspace is on {}, a detached head that was not exported",
                    e.version()
                ));
            }
            continue;
        }
        let mut local = diverge_unexported(
            repo,
            &graph,
            &model,
            Some(&head),
            heads.remote_head.as_deref(),
        )?
        .source_only;
        if local.is_empty() {
            continue;
        }
        local.reverse();
        let tags: Vec<String> = local.iter().filter_map(|h| model.tag_of(h)).collect();
        if !tags.is_empty() {
            errors.push(format!(
                "{id} - has tags that were not exported ({})",
                tags.join(", ")
            ));
        } else if e.version() != head {
            errors.push(format!("{id} - the workspace is on {}, not on the main head {head}. run \"{BIT} checkout head\" to fix it", e.version()));
        } else {
            out.push(Staged {
                id,
                model,
                head,
                remote_head: heads.remote_head.clone(),
                local,
            });
        }
    }
    if !errors.is_empty() {
        bail!(
            "unable to create a lane, the following components have snaps or tags on main that were not exported and can't be moved to the new lane.\nexport or reset them first (see \"{BIT} status\"), or fix as suggested:\n{}",
            errors.join("\n")
        );
    }
    Ok(out)
}

/// `bitx lane alias <lane> <alias>` (legacy LanesMain.aliasLane): a local name for a lane, kept in scope.json's
/// tracking (never exported). Returns the lane's id.
pub fn alias(ws: &Workspace, lane_name: &str, alias: &str) -> Result<LaneId> {
    if alias.contains('/') {
        bail!("an alias cannot include a delimiter \"/\"");
    }
    if alias == lane_name {
        bail!("an alias cannot be the same as the lane name");
    }
    let repo = Repository::open(&ws.scope_path)?;
    let id = crate::lane_merge::resolve_lane(&repo, ws, lane_name)?
        .ok_or_else(|| anyhow::anyhow!("main can't have an alias"))?;
    if Lane::load(&repo, &id)?.is_none() {
        bail!("unable to find a local lane \"{lane_name}\"");
    }
    let path = repo.path.join("scope.json");
    let mut sj = read_json_opt(&path)?.unwrap_or_else(|| json!({}));
    let lanes = sj
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("scope.json is malformed"))?
        .entry("lanes")
        .or_insert_with(|| json!({ "current": "main", "tracking": [], "new": [] }));
    let tracking = lanes
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("scope.json is malformed"))?
        .entry("tracking")
        .or_insert_with(|| json!([]));
    if let Some(t) = tracking.as_array_mut() {
        let without_scope = lane_name.rsplit('/').next().unwrap_or(lane_name);
        if let Some(i) = t.iter().position(|x| x["localLane"] == without_scope) {
            t.remove(i);
        }
        match t.iter_mut().find(|x| x["localLane"] == alias) {
            Some(x) => {
                x["remoteLane"] = id.name.clone().into();
                x["remoteScope"] = id.scope.clone().into();
            }
            None => t.push(
                json!({ "localLane": alias, "remoteLane": id.name, "remoteScope": id.scope }),
            ),
        }
    }
    std::fs::write(&path, crate::json::stringify_indent(&sj, 4)?)?;
    Ok(id)
}

pub struct HistoryItem {
    pub id: String,
    /// ms since epoch
    pub date: String,
    pub username: Option<String>,
    pub message: String,
    pub components: Vec<String>,
    pub update_dependents: Vec<String>,
}

/// `bitx lane history [lane]` (legacy LaneHistoryCmd): the lane's history, oldest first. An exported lane's history
/// is fetched (merged into the local one) first.
pub fn history(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    lane_name: Option<&str>,
) -> Result<(LaneId, Vec<HistoryItem>)> {
    let repo = Repository::open(&ws.scope_path)?;
    let id = match lane_name {
        Some(n) => crate::lane_merge::resolve_lane(&repo, ws, n)?,
        None => ws.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l)),
    }
    .ok_or_else(|| anyhow::anyhow!("unable to show history of the default lane (main)"))?;
    let lane = Lane::load(&repo, &id)?;
    let hist_hash = |lane_hash: &str| sha1_hex(format!("{lane_hash}:LaneHistory").as_bytes());
    let mut lane_hash = lane.as_ref().map(|l| l.hash.clone());
    if lane.as_ref().is_none_or(|l| !l.is_new) {
        // legacy importLaneObject(includeLaneHistory): the remote's entries over the local ones
        if let Ok(objs) = remote.fetch(
            &id.scope,
            &[id.to_string()],
            json!({ "type": "lane", "includeLaneHistory": true }),
        ) {
            let mut txn = Transaction::new();
            for o in &objs {
                match o.object.kind {
                    ObjectType::Lane if lane_hash.is_none() => {
                        lane_hash = Some(o.hash.clone());
                    }
                    ObjectType::LaneHistory => {
                        let mut remote_v = o.object.json_value()?;
                        if let Some(local) = repo.load(&o.hash)? {
                            let mut merged = local.json_value()?;
                            if let (Some(m), Some(r)) = (
                                merged["history"].as_object_mut(),
                                remote_v["history"].as_object(),
                            ) {
                                for (k, v) in r {
                                    m.insert(k.clone(), v.clone());
                                }
                            }
                            remote_v = merged;
                        }
                        txn.replace_object(RawObject::json(
                            ObjectType::LaneHistory,
                            o.hash.clone(),
                            &remote_v,
                        )?);
                    }
                    _ => {}
                }
            }
            txn.commit(&repo)?;
        }
    }
    let lane_hash = lane_hash.ok_or_else(|| anyhow::anyhow!("unable to find a lane \"{id}\""))?;
    let Some(obj) = repo.load(&hist_hash(&lane_hash))? else {
        return Ok((id, vec![]));
    };
    let v = obj.json_value()?;
    let strs = |x: &Value| -> Vec<String> {
        x.as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(String::from))
            .collect()
    };
    let mut items: Vec<HistoryItem> = v["history"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, e)| HistoryItem {
            id: k.clone(),
            date: e["log"]["date"].as_str().unwrap_or_default().to_string(),
            username: e["log"]["username"].as_str().map(String::from),
            message: e["log"]["message"].as_str().unwrap_or_default().to_string(),
            components: strs(&e["components"]),
            update_dependents: strs(&e["updateDependents"]),
        })
        .collect();
    // getHistoryIds: by date (a stable sort keeps the stored order for equal dates)
    items.sort_by_key(|i| i.date.parse::<u128>().unwrap_or(0));
    Ok((id, items))
}

/// `bitx lane checkout <history-id>` / `bitx lane revert <history-id>` (legacy LanesMain.checkoutHistory /
/// revertHistory): the current lane's components to their versions at a history entry. checkout moves the
/// .bitmap versions too; revert only writes the files (the versions stay, the components show as modified) and
/// with `restore_deleted` brings back components removed since.
pub fn checkout_history(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    history_id: &str,
    revert: bool,
    restore_deleted: bool,
    strategy: crate::checkout::Strategy,
) -> Result<crate::checkout::CheckoutReport> {
    let mut bitmap = ws.bitmap()?;
    let lane_id = bitmap
        .lane_id()
        .and_then(|l| LaneId::parse(&l))
        .ok_or_else(|| {
            anyhow::anyhow!("unable to checkout history \"{history_id}\" while on main")
        })?;
    let (_, items) = history(ws, remote, None)?;
    let item = items.iter().find(|i| i.id == history_id).ok_or_else(|| {
        anyhow::anyhow!("unable to find history \"{history_id}\" in lane \"{lane_id}\"")
    })?;
    let repo = Repository::open(&ws.scope_path)?;
    // (a scope without a dot can't be told from the name by the string's form: the workspace's ids resolve it)
    let wanted: Vec<(ComponentId, String)> = item
        .components
        .iter()
        .filter_map(|c| {
            // history entries always name the scope (dotless ones too): the workspace's id when it has it, else split
            let (id, v) = ComponentId::parse(c);
            let id = if id.scope.is_empty() {
                bitmap
                    .entries
                    .iter()
                    .map(|e| e.id())
                    .find(|e| e.to_string() == id.name)
                    .unwrap_or_else(|| ComponentId::parse_scoped(c).0)
            } else {
                id
            };
            v.map(|v| (id, v))
        })
        .collect();
    crate::checkout::prefetch_versions(&repo, remote, &wanted)?;

    let ignore = crate::workspace::files::WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();
    let mut report = crate::checkout::CheckoutReport {
        strategy,
        ..Default::default()
    };
    let opts = crate::checkout::Options {
        to: crate::checkout::To::Head,
        patterns: vec![],
        all: true,
        strategy,
        workspace_only: false,
    };
    let mut plans = Vec::new();
    let mut new_comps = Vec::new();
    let mut kept_versions: Vec<(ComponentId, Value)> = Vec::new();
    for (id, hash) in &wanted {
        let Some(entry) = bitmap.entries.iter().find(|e| e.id() == *id) else {
            // not in the workspace: brought in (revert only with restore_deleted)
            if !revert || restore_deleted {
                new_comps.push((id.clone(), hash.clone()));
            }
            continue;
        };
        let model = ModelComponent::load(&repo, id)?
            .ok_or_else(|| anyhow::anyhow!("{id} isn't in the local scope"))?;
        let from = model.resolve(entry.version()).ok_or_else(|| {
            anyhow::anyhow!("{id}: version {} isn't in the local scope", entry.version())
        })?;
        if revert {
            kept_versions.push((id.clone(), entry.value["version"].clone()));
        }
        if let Some(plan) = crate::checkout::plan_component(
            ws,
            &repo,
            remote,
            &ignore,
            &root_dirs,
            entry,
            &model,
            &from,
            hash,
            &opts,
            &mut report,
        )? {
            plans.push(plan);
        }
    }
    plans.extend(crate::checkout::plan_new_components(
        ws,
        &repo,
        new_comps,
        &root_dirs,
        &mut report,
    )?);
    crate::checkout::ensure_resolved(&plans, strategy)?;
    crate::checkout::write_plans(ws, &plans, &mut bitmap, &mut report)?;
    // revert: the files changed, the versions didn't
    for (id, v) in kept_versions {
        if let Some(e) = bitmap.entries.iter_mut().find(|e| e.id() == id) {
            e.value["version"] = v;
        }
    }
    ws.write_bitmap(&bitmap)?;
    Ok(report)
}

fn valid_scope_name(s: &str) -> bool {
    crate::models::is_valid_scope_name(s)
}

/// `bitx lane change-scope <scope> [--lane-name <lane>]` (legacy LanesMain.changeScope): the scope a new (never
/// exported) lane will be exported to. Returns (local name, scope before).
pub fn change_scope(
    ws: &Workspace,
    scope: &str,
    lane_name: Option<&str>,
) -> Result<(String, String)> {
    let repo = Repository::open(&ws.scope_path)?;
    let mut bitmap = ws.bitmap()?;
    let current = bitmap.lane_id().and_then(|l| LaneId::parse(&l));
    let id = match lane_name {
        Some(n) => crate::lane_merge::resolve_lane(&repo, ws, n)?,
        None => current.clone(),
    }
    .ok_or_else(|| anyhow::anyhow!("you're on main: pass the lane (--lane-name)"))?;
    let local_name = lane_name
        .map(|n| n.rsplit('/').next().unwrap_or(n).to_string())
        .unwrap_or_else(|| id.name.clone());
    let lane = Lane::load(&repo, &id)?.ok_or_else(|| {
        anyhow::anyhow!(
            "unable to find a local lane \"{}\"",
            lane_name.unwrap_or(&id.name)
        )
    })?;
    if !lane.is_new {
        bail!("changing lane scope-name is allowed for new lanes only. this lane has been exported already.\nplease create a new lane instead, which will include all components of this lane");
    }
    if !valid_scope_name(scope) {
        bail!("\"{scope}\" is invalid, component scope names can only contain alphanumeric, lowercase characters, and the following [\"-\", \"_\", \"$\", \"!\"]");
    }
    let before = id.scope.clone();
    let mut lv = repo.load_required(&lane.hash)?.json_value()?;
    lv["scope"] = scope.into();

    // LaneHistory entry
    let who = Identity::load(&ws.root);
    let mut log = serde_json::Map::new();
    if let Some(u) = &who.username {
        log.insert("username".into(), u.clone().into());
    }
    if let Some(e) = &who.email {
        log.insert("email".into(), e.clone().into());
    }
    log.insert(
        "message".into(),
        format!("change scope from {before} to {scope}").into(),
    );
    log.insert("date".into(), now_ms().into());
    let comp_strs: Vec<Value> = lv["components"]
        .as_array()
        .map(|cs| {
            cs.iter()
                .map(|c| {
                    format!(
                        "{}/{}@{}",
                        c["id"]["scope"].as_str().unwrap_or(""),
                        c["id"]["name"].as_str().unwrap_or(""),
                        c["head"].as_str().unwrap_or("")
                    )
                    .into()
                })
                .collect()
        })
        .unwrap_or_default();
    let hist_hash = sha1_hex(format!("{}:LaneHistory", lane.hash).as_bytes());
    let mut history = match repo.load(&hist_hash)? {
        Some(o) => o.json_value()?,
        None => json!({ "name": id.name, "scope": scope, "laneHash": lane.hash, "history": {} }),
    };
    let ud: Vec<Value> = lv["updateDependents"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if let Some(h) = history["history"].as_object_mut() {
        h.insert(
            uuid::Uuid::new_v4().to_string(),
            json!({ "log": Value::Object(log), "components": comp_strs, "updateDependents": ud }),
        );
    }

    // tracking, index.json, .bitmap
    let sj_path = repo.path.join("scope.json");
    let mut sj = read_json_opt(&sj_path)?.unwrap_or_else(|| json!({}));
    if let Some(t) = sj
        .get_mut("lanes")
        .and_then(|l| l.get_mut("tracking"))
        .and_then(|t| t.as_array_mut())
    {
        match t.iter_mut().find(|x| x["localLane"] == local_name.as_str()) {
            Some(x) => {
                x["remoteLane"] = id.name.clone().into();
                x["remoteScope"] = scope.into();
            }
            None => t.push(
                json!({ "localLane": local_name, "remoteLane": id.name, "remoteScope": scope }),
            ),
        }
    }
    let index_path = repo.path.join("index.json");
    let mut index_v =
        read_json_opt(&index_path)?.unwrap_or_else(|| json!({ "components": [], "lanes": [] }));
    if let Some(e) = index_v["lanes"]
        .as_array_mut()
        .and_then(|ls| ls.iter_mut().find(|l| l["hash"] == lane.hash.as_str()))
    {
        e["id"]["scope"] = scope.into();
    }
    // only the current lane's .bitmap entry (legacy sets the changed lane as current even when it isn't)
    let on_it = current.as_ref() == Some(&id);
    if on_it {
        bitmap.lane = Some(json!({ "id": { "name": id.name, "scope": scope }, "exported": false }));
    }
    let mut txn = Transaction::new();
    txn.replace_object(RawObject::json(ObjectType::Lane, lane.hash.clone(), &lv)?);
    txn.replace_object(RawObject::json(
        ObjectType::LaneHistory,
        hist_hash,
        &history,
    )?);
    txn.file(
        index_path,
        format!("{}\n", crate::json::stringify_indent(&index_v, 2)?),
    )
    .file(sj_path, crate::json::stringify_indent(&sj, 4)?);
    if on_it {
        for (path, content) in ws.bitmap_files(&bitmap)? {
            txn.file(path, content);
        }
    }
    txn.commit(&repo)?;
    Ok((local_name, before))
}

/// `bitx lane fetch [lane] [--all]` (legacy `bit fetch --lanes`): a lane's component objects and its remote heads
/// (refs/remotes); the local lane isn't changed. `all`: every exported lane of the scope.
pub fn fetch(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    lane: Option<&str>,
    all: bool,
) -> Result<Vec<(LaneId, usize)>> {
    let repo = Repository::open(&ws.scope_path)?;
    let ids: Vec<LaneId> = if all {
        repo.read_index()?
            .lanes
            .iter()
            .filter_map(|l| {
                Some(LaneId {
                    scope: l.scope.clone()?,
                    name: l.name.clone(),
                })
            })
            .filter(|id| {
                Lane::load(&repo, id)
                    .ok()
                    .flatten()
                    .is_some_and(|l| !l.is_new)
            })
            .collect()
    } else {
        let id = match lane {
            Some(n) => crate::lane_merge::resolve_lane(&repo, ws, n)?,
            None => ws.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l)),
        };
        vec![id.ok_or_else(|| anyhow::anyhow!("you are not checked out to any lane. please specify a lane-id to fetch or use --all flag"))?]
    };
    let mut out = Vec::new();
    for id in ids {
        let fetched = crate::import::fetch_lane(&repo, remote, &id, true, false)?;
        let (path, content) = crate::checkout::remote_lane_refs(&repo, &id, &fetched.components)?;
        std::fs::write(path, content)?;
        // the hidden updateDependents follow the remote (legacy fetch --lanes): a newer cascade, or none
        if let Some(local) = Lane::load(&repo, &id)? {
            if let Some(obj) =
                crate::checkout::lane_with_remote_update_dependents(&repo, &local, &fetched.value)?
            {
                let mut txn = crate::repo::Transaction::new();
                txn.replace_object(obj);
                txn.commit(&repo)?;
            }
        }
        out.push((id, fetched.components.len()));
    }
    Ok(out)
}

/// `bit fetch --lanes` with no lane ids (legacy ImporterMain.fetch): every lane the scope tracks remotely (its
/// `refs/remotes/<scope>/<lane>`) fetched and merged into the local lane - fast-forwarded where it's behind - then
/// main's heads of the workspace's exported components. Returns the lanes fetched with their component counts, and
/// the number of main components fetched.
pub fn fetch_tracked(
    ws: &Workspace,
    remote: &crate::remote::Remote,
) -> Result<(Vec<(LaneId, usize)>, usize)> {
    let repo = Repository::open(&ws.scope_path)?;
    let mut lanes = Vec::new();
    for id in remote_tracked_lanes(&repo) {
        if Lane::load(&repo, &id)?.is_some_and(|l| l.is_new) {
            continue;
        }
        let n = fetch_lane_into_scope(&repo, remote, &id, false)?;
        lanes.push((id, n));
    }
    let bitmap = ws.bitmap()?;
    let main = bitmap
        .entries
        .iter()
        .filter(|e| !e.is_new() && !e.scope().is_empty() && !e.local_only())
        .count();
    crate::checkout::fetch_main_heads(ws, remote, &bitmap, &|_| true)?;
    Ok((lanes, main))
}

/// The remote lane `id` fetched into the local scope without switching to it (legacy importLaneObject: a Lane the
/// scope doesn't have is saved as the remote has it; one it has is kept - its unexported snaps stay its heads - and
/// fast-forwarded where it's behind, the remote's heads in refs/remotes). `full`: everything the heads reference,
/// for a lane the scope doesn't have. Returns the number of the remote lane's components.
pub fn fetch_lane_into_scope(
    repo: &Repository,
    remote: &crate::remote::Remote,
    id: &LaneId,
    full: bool,
) -> Result<usize> {
    if Lane::load(repo, id)?.is_some() {
        crate::checkout::sync_lane(repo, remote, id)?;
    } else {
        let fetched = crate::import::fetch_lane(repo, remote, id, full, true)?;
        crate::import::register_lane(repo, id, &fetched.hash, &fetched.components)?;
        let (path, content) = crate::checkout::remote_lane_refs(repo, id, &fetched.components)?;
        std::fs::write(path, content)?;
    }
    Ok(repo.remote_lane_heads(&id.scope, &id.name)?.len())
}

/// The current lane .bitmap names, fetched when the local scope doesn't have it (legacy
/// Workspace.importCurrentLaneIfMissing, which every command that loads the workspace runs on start - its
/// cli.registerOnStart): a .bitmap from git, or a local scope that lost the lane. The Lane object from its scope, then
/// the lane's components at their lane heads with their histories, so the command runs on the lane as if it had been
/// there all along. Returns the lane when it was fetched. A lane .bitmap says was
/// exported must be on its remote: failing to get it fails the command (legacy throws); one never exported may be a
/// local lane whose object is gone, so the command goes on (legacy getCurrentRemoteLane warns).
pub fn import_current_lane_if_missing(
    ws: &Workspace,
    remote: &crate::remote::Remote,
) -> Result<Option<LaneId>> {
    let bitmap = ws.bitmap()?;
    let Some(id) = bitmap.lane_id().and_then(|l| LaneId::parse(&l)) else {
        return Ok(None);
    };
    let repo = Repository::open(&ws.scope_path)?;
    if Lane::load(&repo, &id)?.is_some() {
        return Ok(None);
    }
    let exported = bitmap.lane.as_ref().is_some_and(|l| l["exported"] == true);
    crate::progress::log(&format!("current lane {id} is missing, importing it"));
    let fetched = match crate::import::fetch_lane(&repo, remote, &id, false, true) {
        Ok(f) => f,
        Err(e) if exported => {
            return Err(e.context(format!(
                "the current lane {id} isn't in the local scope and fetching it from {} failed",
                id.scope
            )))
        }
        Err(e) => {
            crate::progress::log(&format!(
                "unable to get lane's data from a remote due to an error:\n{e:#}"
            ));
            return Ok(None);
        }
    };
    crate::import::register_lane(&repo, &id, &fetched.hash, &fetched.components)?;
    let (path, content) = crate::checkout::remote_lane_refs(&repo, &id, &fetched.components)?;
    std::fs::write(path, content)?;
    // the rest legacy's import brings along (importWithoutDeps with the histories): the components' histories and
    // dependency graphs. (Not the main versions of the workspace's other components: a snap asks for `import` when
    // one it depends on is missing, as legacy's does.)
    if !fetched.pending.is_empty() {
        crate::import::fetch_objects_into(
            &repo,
            remote,
            &id.scope,
            Some(&id.to_string()),
            &fetched.pending,
        )?;
    }
    Ok(Some(id))
}

/// The lanes with remote refs in the local scope (`refs/remotes/<scope>/<lane>`, main aside), sorted.
fn remote_tracked_lanes(repo: &Repository) -> Vec<LaneId> {
    let names = |dir: &Path| -> Vec<String> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect()
    };
    let root = repo.path.join("refs").join("remotes");
    let mut out: Vec<LaneId> = names(&root)
        .into_iter()
        .filter(|scope| root.join(scope).is_dir())
        .flat_map(|scope| {
            names(&root.join(&scope))
                .into_iter()
                .filter(|n| n != crate::heads::DEFAULT_LANE)
                .map(move |name| LaneId {
                    scope: scope.clone(),
                    name,
                })
        })
        .collect();
    out.sort_by_key(|l| l.to_string());
    out
}

pub enum UpdatesSource {
    Remote,
    /// the lane isn't on the remote (never exported)
    LocalOnly,
    /// the remote couldn't be reached: the local lane object's entries
    RemoteUnavailable(String),
}

/// `bitx lane updates [lane]` (legacy getLaneUpdateDependents): the dependents Ripple CI cascaded onto a lane
/// (hidden updateDependents entries), read from the remote lane, else the local one.
pub fn updates(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    lane: Option<&str>,
) -> Result<(LaneId, Vec<String>, UpdatesSource)> {
    let repo = Repository::open(&ws.scope_path)?;
    let id = match lane {
        Some(n) => crate::lane_merge::resolve_lane(&repo, ws, n)?,
        None => ws.bitmap()?.lane_id().and_then(|l| LaneId::parse(&l)),
    }
    .ok_or_else(|| anyhow::anyhow!("the default lane (main) has no cascaded updates. switch to a lane or specify a lane name"))?;
    let local = Lane::load(&repo, &id)?;
    let strs = |v: &Value| -> Vec<String> {
        v["updateDependents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(String::from))
            .collect()
    };
    let mut remote_err = None;
    if local.as_ref().is_none_or(|l| !l.is_new) {
        match remote.fetch(&id.scope, &[id.to_string()], json!({ "type": "lane" })) {
            Ok(objs) => {
                if let Some(o) = objs.iter().find(|o| o.object.kind == ObjectType::Lane) {
                    return Ok((id, strs(&o.object.json_value()?), UpdatesSource::Remote));
                }
            }
            Err(e) => remote_err = Some(format!("{e:#}")),
        }
    }
    let local = local.ok_or_else(|| {
        anyhow::anyhow!(
            "lane \"{id}\" was not found locally{}",
            remote_err
                .as_ref()
                .map(|e| format!(", and fetching it from the remote failed: {e}"))
                .unwrap_or_default()
        )
    })?;
    let v = repo.load_required(&local.hash)?.json_value()?;
    let source = match remote_err {
        Some(e) if !e.contains("not found") => UpdatesSource::RemoteUnavailable(e),
        _ => UpdatesSource::LocalOnly,
    };
    Ok((id, strs(&v), source))
}

/// What `bitx lane updates --undo` did.
pub struct UndoneUpdates {
    pub id: LaneId,
    pub removed: Vec<String>,
    pub remote_changed: bool,
    pub local_changed: bool,
    /// the lane isn't on the remote: only the local lane object was changed
    pub remote_skipped: bool,
}

/// `bitx lane updates [lane] --undo` (legacy undoLaneUpdateDependents): the dependents Ripple CI cascaded onto a
/// lane, removed from the remote lane and the local one. The remote is the source of truth for them: an unreachable
/// remote fails it; a lane that was never exported changes locally only. With nothing to remove remotely, local
/// entries the remote already dropped are cleaned (an earlier undo whose local save failed).
pub fn undo_updates(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    lane: Option<&str>,
) -> Result<UndoneUpdates> {
    let (id, ids, source) = updates(ws, remote, lane)?;
    if let UpdatesSource::RemoteUnavailable(e) = &source {
        bail!("unable to undo the cascaded updates of lane \"{id}\": the remote lane could not be fetched ({e}). the remote is the source of truth for these entries, retry when it's reachable");
    }
    let remote_skipped = matches!(source, UpdatesSource::LocalOnly);
    let repo = Repository::open(&ws.scope_path)?;
    let who = Identity::load(&ws.root);
    // (entries match by component id, not version: legacy isEqualWithoutVersion)
    let without_version = |s: &str| s.rsplit_once('@').map_or(s, |(id, _)| id).to_string();
    let listed: Vec<String> = ids.iter().map(|s| without_version(s)).collect();
    if ids.is_empty() {
        let local_changed = !remote_skipped
            && remove_update_dependents(&repo, &id, &who, &|e| {
                !listed.contains(&without_version(e))
            })?;
        return Ok(UndoneUpdates {
            id,
            removed: ids,
            remote_changed: false,
            local_changed,
            remote_skipped,
        });
    }
    let remote_changed =
        !remote_skipped && remove_remote_update_dependents(remote, &id, &ids, &who)?;
    let local_changed =
        remove_update_dependents(&repo, &id, &who, &|e| listed.contains(&without_version(e)))?;
    Ok(UndoneUpdates {
        id,
        removed: ids,
        remote_changed,
        local_changed,
        remote_skipped,
    })
}

/// The `ids` out of the remote lane's updateDependents (legacy Remote.removeLaneUpdateDependents): a scope
/// directory changed in place, a scope server through its GraphQL `lanes { removeUpdateDependents }`.
fn remove_remote_update_dependents(
    remote: &crate::remote::Remote,
    id: &LaneId,
    ids: &[String],
    who: &Identity,
) -> Result<bool> {
    if let Some(dir) = remote.file_remote_dir(&id.scope) {
        let repo = Repository::open(dir)?;
        if Lane::load(&repo, id)?.is_none() {
            bail!("lane \"{id}\" was not found in scope \"{}\"", id.scope);
        }
        let wanted: Vec<&str> = ids
            .iter()
            .map(|s| s.rsplit_once('@').map_or(s.as_str(), |(i, _)| i))
            .collect();
        return remove_update_dependents(&repo, id, who, &|e| {
            wanted.contains(&e.rsplit_once('@').map_or(e, |(i, _)| i))
        });
    }
    let data = remote.graphql(
        &id.scope,
        "query RemoveLaneUpdateDependents($laneId: String!, $ids: [String!]) { lanes { removeUpdateDependents(laneId: $laneId, ids: $ids) } }",
        json!({ "laneId": id.to_string(), "ids": ids }),
        "write",
    )?;
    Ok(data["lanes"]["removeUpdateDependents"]
        .as_bool()
        .unwrap_or(false))
}

/// The updateDependents entries `remove` picks, out of the lane in `repo` (with a LaneHistory entry, legacy
/// Lanes.removeUpdateDependents); false when the lane has none of them (or isn't there).
fn remove_update_dependents(
    repo: &Repository,
    id: &LaneId,
    who: &Identity,
    remove: &dyn Fn(&str) -> bool,
) -> Result<bool> {
    let Some(lane) = Lane::load(repo, id)? else {
        return Ok(false);
    };
    let mut lv = repo.load_required(&lane.hash)?.json_value()?;
    let Some(entries) = lv["updateDependents"].as_array() else {
        return Ok(false);
    };
    let remaining: Vec<Value> = entries
        .iter()
        .filter(|e| !e.as_str().is_some_and(remove))
        .cloned()
        .collect();
    if remaining.len() == entries.len() {
        return Ok(false);
    }
    // none left: the field goes (legacy sets it undefined)
    match lv.as_object_mut() {
        Some(o) if remaining.is_empty() => {
            o.remove("updateDependents");
        }
        _ => lv["updateDependents"] = Value::Array(remaining),
    }
    let history = history_with_entry(repo, &lane, &lv, who, "remove update-dependents")?;
    let mut txn = Transaction::new();
    txn.replace_object(RawObject::json(ObjectType::Lane, lane.hash.clone(), &lv)?);
    txn.replace_object(history);
    txn.commit(repo)?;
    Ok(true)
}

/// legacy's `rebaseOntoRemoteLane` (bitx ci pr's adopt-on-conflict): another CI runner exported the current lane
/// first, so the remote's lane becomes this workspace's. Our local Lane object goes, the remote one is fetched, each
/// of our `snapped` heads (component, Version hash) gets the remote lane's head of that component as its first
/// parent (other parents - a merge snap's main head - kept; Version hashes aren't content hashes, so artifacts and
/// heads stay valid; the VersionHistory follows), and the remote Lane - with our snaps as the heads of what we
/// snapped - is saved as the current lane, exported. A re-export then lands both runners' snaps chained on one lane.
/// Returns what was rebased (`id@hash: [old parents] → [new parents]`, hashes shortened).
pub fn adopt_remote_lane(
    ws: &Workspace,
    remote: &crate::remote::Remote,
    lane_id: &LaneId,
    snapped: &[(ComponentId, String)],
) -> Result<Vec<String>> {
    let repo = Repository::open(&ws.scope_path)?;
    let ours = Lane::load(&repo, lane_id)?;
    let fetched = crate::import::fetch_lane(&repo, remote, lane_id, false, false)?;
    let remote_heads: std::collections::HashMap<&ComponentId, &String> =
        fetched.components.iter().map(|(i, h)| (i, h)).collect();
    let short = |h: &str| h.chars().take(9).collect::<String>();
    let mut txn = Transaction::new();
    let mut rebased = Vec::new();
    for (id, head) in snapped {
        let Some(remote_head) = remote_heads.get(id).map(|h| h.as_str()) else {
            continue;
        };
        if remote_head == head {
            continue;
        }
        let Some(mut version) = crate::models::Version::load(&repo, head)? else {
            bail!("unable to load the Version object of {id} ({head}) to rebase it onto the remote lane");
        };
        let before = version.parents();
        if before.iter().any(|p| p == remote_head) {
            continue;
        }
        let mut after = vec![remote_head.to_string()];
        after.extend(before.iter().skip(1).cloned());
        let parents: Vec<Value> = after.iter().map(|p| Value::String(p.clone())).collect();
        version.value["parents"] = Value::Array(parents.clone());
        txn.replace_object(RawObject::json(
            ObjectType::Version,
            head.clone(),
            &version.value,
        )?);
        // the VersionHistory entry the snap wrote, with the same parents
        let vh_hash = sha1_hex(format!("{id}:VersionHistory").as_bytes());
        if let Some(obj) = repo.load(&vh_hash)? {
            let mut vh = obj.json_value()?;
            if let Some(entry) = vh["versions"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|e| e["hash"] == head.as_str()))
            {
                entry["parents"] = Value::Array(parents);
                txn.replace_object(RawObject::json(ObjectType::VersionHistory, vh_hash, &vh)?);
            }
        }
        let fmt = |ps: &[String]| ps.iter().map(|p| short(p)).collect::<Vec<_>>().join(",");
        rebased.push(format!(
            "{id}@{}: parents [{}] → [{}]",
            short(head),
            fmt(&before),
            fmt(&after)
        ));
    }
    // the remote's Lane, our snaps as the heads of what we snapped (what we didn't snap stays as the remote has it)
    let mut lane_value = fetched.value.clone();
    let comps = lane_value["components"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("the remote lane {lane_id} has no components list"))?;
    for (id, head) in snapped {
        match comps
            .iter_mut()
            .find(|c| c["id"]["scope"] == id.scope.as_str() && c["id"]["name"] == id.name.as_str())
        {
            Some(c) => c["head"] = json!(head),
            None => {
                comps.push(json!({ "id": { "scope": id.scope, "name": id.name }, "head": head }))
            }
        }
    }
    txn.replace_object(RawObject::json(
        ObjectType::Lane,
        fetched.hash.clone(),
        &lane_value,
    )?);
    if let Some(l) = ours.as_ref().filter(|l| l.hash != fetched.hash) {
        txn.remove_object(l.hash.clone());
    }
    // the index points at the adopted lane; it's exported now (out of scope.json's new lanes)
    let index_path = repo.path.join("index.json");
    let mut index =
        read_json_opt(&index_path)?.unwrap_or_else(|| json!({ "components": [], "lanes": [] }));
    if let Some(lanes) = index["lanes"].as_array_mut() {
        lanes.retain(|l| {
            !(l["id"]["scope"] == lane_id.scope.as_str()
                && l["id"]["name"] == lane_id.name.as_str())
        });
        lanes.push(
            json!({ "id": { "name": lane_id.name, "scope": lane_id.scope }, "hash": fetched.hash }),
        );
    }
    txn.file(
        index_path,
        format!("{}\n", crate::json::stringify_indent(&index, 2)?),
    );
    let sj_path = repo.path.join("scope.json");
    if let Some(mut sj) = read_json_opt(&sj_path)? {
        if let Some(new) = sj["lanes"]["new"].as_array_mut() {
            new.retain(|n| n.as_str() != Some(lane_id.name.as_str()));
        }
        txn.file(sj_path, crate::json::stringify_indent(&sj, 4)?);
    }
    let refs_path = repo
        .path
        .join("refs")
        .join("remotes")
        .join(&lane_id.scope)
        .join(&lane_id.name);
    let refs: Vec<Value> = fetched
        .components
        .iter()
        .map(|(id, h)| json!({ "id": { "scope": id.scope, "name": id.name }, "head": h }))
        .collect();
    txn.file(
        refs_path,
        crate::json::stringify_indent(&Value::Array(refs), 2)?,
    );
    let mut bitmap = ws.bitmap()?;
    if let Some(bl) = bitmap.lane.as_mut() {
        bl["exported"] = json!(true);
    }
    for (path, content) in ws.bitmap_files(&bitmap)? {
        txn.file(path, content);
    }
    txn.commit(&repo)?;
    Ok(rebased)
}
