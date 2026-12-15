//! The workspace as the UI sees it: every component's current Version (what `bitx snap` would write), built
//! once from the filesystem and rebuilt when the workspace changes.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

use anyhow::Result;
use rayon::prelude::*;
use serde_json::Value;

use crate::fs_version::WorkspaceContext;
use crate::models::{ext_id, ComponentId, ModelComponent};
use crate::repo::Repository;
use crate::workspace::files::WorkspaceIgnore;
use crate::workspace::Workspace;

pub struct Comp {
    pub id: ComponentId,
    /// the .bitmap version ("" for a new component); a stored component: its version
    pub version: String,
    pub main_file: String,
    /// the workspace directory; None: a stored version (files read from the scope)
    pub root_dir: Option<String>,
    /// the Version JSON as built from the filesystem
    pub value: Value,
    pub modified: bool,
    /// relative path → file hash
    pub hashes: BTreeMap<String, String>,
    /// what `bitx show` reports: env with its version, dev files, dependencies…
    pub report: crate::show::ShowReport,
    /// the component's history in the local scope (None: new)
    pub model: Option<ModelComponent>,
}

impl Comp {
    /// `scope/name`
    pub fn key(&self) -> String {
        format!("{}/{}", self.id.scope, self.id.name)
    }
    pub fn extension(&self, id: &str) -> Option<&Value> {
        self.value["extensions"]
            .as_array()?
            .iter()
            .find(|e| ext_id(e).as_deref() == Some(id))
    }
    /// an extension's data (Null when absent)
    pub fn data(&self, id: &str) -> &Value {
        self.extension(id)
            .map(|e| &e["data"])
            .unwrap_or(&Value::Null)
    }
    /// a file's content: from disk for a workspace component, else from the scope
    pub fn read_file(&self, ws: &Workspace, path: &str) -> Option<Vec<u8>> {
        let hash = self.hashes.get(path)?;
        match &self.root_dir {
            Some(dir) => std::fs::read(ws.root.join(dir).join(path)).ok(),
            None => Repository::open(&ws.scope_path)
                .ok()?
                .load(hash)
                .ok()
                .flatten()
                .map(|o| o.body),
        }
    }
    pub fn config(&self, id: &str) -> &Value {
        self.extension(id)
            .map(|e| &e["config"])
            .unwrap_or(&Value::Null)
    }
}

pub struct Snapshot {
    pub name: String,
    pub icon: String,
    pub comps: Vec<Arc<Comp>>,
    by_key: HashMap<String, usize>,
    /// `bitx status` per component (`scope/name`), and the versions not exported yet
    pub status: HashMap<String, crate::status::ComponentStatus>,
    pub staged: HashMap<String, Vec<String>>,
    /// the local scope's name (.bit/scope.json): main's lane scope in the UI
    pub scope_name: String,
    /// dependency-resolver rootComponents: every component carries the workspace-root aspect
    pub root_components: bool,
    /// on a lane, its heads (`scope/name` → hash): a component's head regardless of lane
    pub lane_heads: HashMap<String, String>,
}

impl Snapshot {
    /// the lane head on a lane, else main's head
    pub fn head_of(&self, c: &Comp) -> Option<String> {
        self.lane_heads
            .get(&c.key())
            .cloned()
            .or_else(|| c.model.as_ref().and_then(|m| m.head()))
    }
}

impl Snapshot {
    /// by `scope/name`, `scope/name@version`, or a name alone when unique
    pub fn find(&self, id: &str) -> Option<&Arc<Comp>> {
        let base = id
            .rsplit_once('@')
            .filter(|(b, _)| !b.is_empty())
            .map(|(b, _)| b)
            .unwrap_or(id);
        if let Some(i) = self.by_key.get(base) {
            return Some(&self.comps[*i]);
        }
        let mut by_name = self.comps.iter().filter(|c| c.id.name == base);
        match (by_name.next(), by_name.next()) {
            (Some(c), None) => Some(c),
            _ => None,
        }
    }
}

pub struct Model {
    pub ws: Workspace,
    snapshot: RwLock<Arc<Snapshot>>,
    /// stored versions asked for (`id@version` → component), loaded once
    stored: std::sync::Mutex<HashMap<String, Arc<Comp>>>,
}

impl Model {
    pub fn load(ws: Workspace) -> Result<Model> {
        let snap = build(&ws)?;
        Ok(Model {
            ws,
            snapshot: RwLock::new(Arc::new(snap)),
            stored: std::sync::Mutex::new(HashMap::new()),
        })
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.snapshot.read().unwrap().clone()
    }

    /// `scope/name[@version]`: the workspace component at its .bitmap version (or no version asked), else that
    /// version as the scope stores it
    pub fn component(&self, snap: &Snapshot, id: &str) -> Option<Arc<Comp>> {
        let ws_comp = snap.find(id);
        let version = id
            .rsplit_once('@')
            .filter(|(b, _)| !b.is_empty())
            .map(|(_, v)| v);
        match (ws_comp, version) {
            (Some(c), None) => return Some(c.clone()),
            (Some(c), Some(v))
                if v == c.version
                    || c.model
                        .as_ref()
                        .and_then(|m| m.resolve(v))
                        .is_some_and(|h| {
                            Some(&h)
                                == c.model
                                    .as_ref()
                                    .and_then(|m| m.resolve(&c.version))
                                    .as_ref()
                        }) =>
            {
                return Some(c.clone())
            }
            _ => {}
        }
        let version = version?;
        if let Some(c) = self.stored.lock().unwrap().get(id) {
            return Some(c.clone());
        }
        let c = Arc::new(self.load_stored(id, version)?);
        self.stored
            .lock()
            .unwrap()
            .insert(id.to_string(), c.clone());
        Some(c)
    }

    fn load_stored(&self, id: &str, version: &str) -> Option<Comp> {
        let base = &id[..id.len() - version.len() - 1];
        let (cid, _) = ComponentId::parse(base);
        let repo = Repository::open(&self.ws.scope_path).ok()?;
        let model = ModelComponent::load(&repo, &cid).ok().flatten()?;
        let hash = model.resolve(version)?;
        // (its files too: the code tab reads them)
        if crate::checkout::ensure_version(&repo, &crate::remote::Remote::new(), &cid, &hash)
            .is_err()
            && crate::models::Version::load(&repo, &hash)
                .ok()
                .flatten()
                .is_none()
        {
            return None;
        }
        let v = crate::models::Version::load(&repo, &hash).ok().flatten()?;
        let hashes: BTreeMap<String, String> = v
            .files()
            .into_iter()
            .map(|f| (f.relative_path, f.hash))
            .collect();
        let report = crate::show::report(&cid, Some(version), false, &v.value, None, Some(&model));
        Some(Comp {
            id: cid,
            version: version.to_string(),
            main_file: v.value["mainFile"].as_str().unwrap_or_default().to_string(),
            root_dir: None,
            value: v.value,
            modified: false,
            hashes,
            report,
            model: Some(model),
        })
    }

    pub fn reload(&self) -> Result<Arc<Snapshot>> {
        let snap = Arc::new(build(&self.ws)?);
        *self.snapshot.write().unwrap() = snap.clone();
        Ok(snap)
    }

    /// Rebuild only `changed` (their files changed) and the workspace status; the rest is reused. A change to
    /// .bitmap (components added or removed) rebuilds everything.
    pub fn refresh(&self, changed: &[ComponentId]) -> Result<Arc<Snapshot>> {
        let old = self.snapshot();
        let bitmap = self.ws.bitmap()?;
        if bitmap.entries.len() != old.comps.len()
            || bitmap.entries.iter().any(|e| {
                old.find(&format!("{}/{}", e.id().scope, e.id().name))
                    .is_none()
            })
        {
            return self.reload();
        }
        let config = self.ws.config()?;
        let ctx = WorkspaceContext::new(&self.ws.root, &bitmap.entries, config.as_ref());
        let ignore = WorkspaceIgnore::new(&self.ws.root, false)?;
        let root_dirs: Vec<String> = bitmap
            .entries
            .iter()
            .map(|e| e.root_dir().to_string())
            .collect();
        let repo = Repository::open(&self.ws.scope_path).ok();
        let keys: std::collections::HashSet<String> = changed
            .iter()
            .map(|i| format!("{}/{}", i.scope, i.name))
            .collect();
        let comps: Vec<Arc<Comp>> = bitmap
            .entries
            .par_iter()
            .filter_map(|entry| {
                let id = entry.id();
                let key = format!("{}/{}", id.scope, id.name);
                if !keys.contains(&key) {
                    return old.find(&key).cloned();
                }
                build_comp(&ctx, &ignore, &root_dirs, repo.as_ref(), entry).map(Arc::new)
            })
            .collect();
        let snap = Arc::new(finish(
            &self.ws,
            &bitmap,
            config.as_ref(),
            comps,
            repo.as_ref(),
        ));
        *self.snapshot.write().unwrap() = snap.clone();
        Ok(snap)
    }
}

fn build(ws: &Workspace) -> Result<Snapshot> {
    let bitmap = ws.bitmap()?;
    let config = ws.config()?;
    let ctx = WorkspaceContext::new(&ws.root, &bitmap.entries, config.as_ref());
    let ignore = WorkspaceIgnore::new(&ws.root, false)?;
    let root_dirs: Vec<String> = bitmap
        .entries
        .iter()
        .map(|e| e.root_dir().to_string())
        .collect();
    let repo = Repository::open(&ws.scope_path).ok();
    let comps: Vec<Arc<Comp>> = bitmap
        .entries
        .par_iter()
        .filter_map(|entry| {
            build_comp(&ctx, &ignore, &root_dirs, repo.as_ref(), entry).map(Arc::new)
        })
        .collect();
    Ok(finish(ws, &bitmap, config.as_ref(), comps, repo.as_ref()))
}

/// a workspace component as it is on disk
fn build_comp(
    ctx: &WorkspaceContext,
    ignore: &WorkspaceIgnore,
    root_dirs: &[String],
    repo: Option<&Repository>,
    entry: &crate::workspace::BitMapEntry,
) -> Option<Comp> {
    let id = entry.id();
    let model = repo.and_then(|r| ModelComponent::load(r, &id).ok().flatten());
    let b = crate::show::build_from_workspace(ctx, ignore, root_dirs, entry, repo, model.as_ref())
        .ok()?;
    let version = (!entry.version().is_empty()).then(|| entry.version().to_string());
    let report = crate::show::report(
        &id,
        version.as_deref(),
        b.modified,
        &b.value,
        None,
        model.as_ref(),
    );
    Some(Comp {
        id,
        version: entry.version().to_string(),
        main_file: entry.main_file().to_string(),
        root_dir: Some(entry.root_dir().to_string()),
        value: b.value,
        modified: b.modified,
        hashes: b.hashes,
        report,
        model,
    })
}

/// the snapshot around its components: lookup, status, lane heads
fn finish(
    ws: &Workspace,
    bitmap: &crate::workspace::BitMap,
    config: Option<&Value>,
    comps: Vec<Arc<Comp>>,
    repo: Option<&Repository>,
) -> Snapshot {
    let ws_cfg = config
        .map(|c| c["teambit.workspace/workspace"].clone())
        .unwrap_or(Value::Null);
    let name = ws_cfg["name"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| {
            ws.root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
    let icon = ws_cfg["icon"].as_str().unwrap_or_default().to_string();
    let by_key = comps
        .iter()
        .enumerate()
        .map(|(i, c)| (c.key(), i))
        .collect();
    let report = crate::status::status(ws).ok();
    let key = |id: &ComponentId| format!("{}/{}", id.scope, id.name);
    let staged = report
        .as_ref()
        .map(|r| {
            r.staged
                .iter()
                .map(|s| (key(&s.id), s.versions.clone()))
                .collect()
        })
        .unwrap_or_default();
    let status = report
        .map(|r| r.components.into_iter().map(|c| (key(&c.id), c)).collect())
        .unwrap_or_default();
    let scope_name = std::fs::read(ws.scope_path.join("scope.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["name"].as_str().map(String::from))
        .unwrap_or_default();
    let root_components = config
        .is_some_and(|c| c["teambit.dependencies/dependency-resolver"]["rootComponents"] == true);
    let lane_heads = match (
        repo,
        bitmap
            .lane_id()
            .and_then(|l| crate::heads::LaneId::parse(&l)),
    ) {
        (Some(r), Some(l)) => crate::heads::Lane::load(r, &l)
            .ok()
            .flatten()
            .map(|lane| {
                lane.components
                    .iter()
                    .map(|(id, h)| (key(id), h.clone()))
                    .collect()
            })
            .unwrap_or_default(),
        _ => HashMap::new(),
    };
    Snapshot {
        name,
        icon,
        comps,
        by_key,
        status,
        staged,
        scope_name,
        root_components,
        lane_heads,
    }
}
