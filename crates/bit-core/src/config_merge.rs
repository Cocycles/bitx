//! 3-way merge of a component's aspects config, for `bitx merge` and `bitx lane merge` (legacy
//! scopes/workspace/config-merger: ComponentConfigMerger, ConfigMergeResult, updateWorkspaceJsoncWithDepsIfNeeded).
//!
//! Most aspects merge as whole configs: equal, or changed on one side only, else a conflict (unless a strategy picks
//! a side). Two get special treatment, like legacy:
//! - the env (teambit.envs/envs + the env's own aspect entry) merges as one `{ env: "id@version" }` config, and a
//!   workspace env's version is never taken from the other side;
//! - dependency-resolver merges per dependency, from both the config policy and the data (auto-detected deps), into
//!   a policy array of `{ name, version, force }` (`force: false`: an auto-detected dependency's version).

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use serde_json::{json, Map, Value};

use crate::install::range::Range;
use crate::merge::Strategy;
use crate::models::{ext_id, Version};
use crate::semver::Semver;

const DEP_RESOLVER: &str = "teambit.dependencies/dependency-resolver";
const ENVS: &str = "teambit.envs/envs";
const BUILDER: &str = "teambit.pipelines/builder";
pub(crate) const CONFLICT_INDICATOR: &str = "CONFLICT::";
const DEP_FIELDS: [&str; 3] = ["dependencies", "devDependencies", "peerDependencies"];

/// One aspect's merge outcome (legacy MergeStrategyResult).
#[derive(Debug, Clone)]
pub(crate) struct AspectResult {
    pub id: String,
    pub merged: Option<Value>,
    pub conflict: Option<Conflict>,
}

#[derive(Debug, Clone)]
pub(crate) enum Conflict {
    /// whole configs (`"-"`: removed on that side)
    Basic { current: Value, other: Value },
    /// dependency-resolver: `{ dependencies: [{ name, version: "CONFLICT::cur::other::", force }] … }`
    Deps(Map<String, Value>),
}

/// Legacy ConfigMergeResult: per component, its aspects' results.
#[derive(Debug, Clone)]
pub(crate) struct ConfigMergeResult {
    pub comp_id: String,
    pub current_label: String,
    pub other_label: String,
    pub results: Vec<AspectResult>,
}

/// An aspect entry of a Version (legacy ExtensionDataEntry).
struct Ext<'a> {
    /// legacy `stringId`: the id, with `@version` for component aspects
    string_id: String,
    bare: String,
    version: Option<String>,
    raw: &'a Value,
}

impl<'a> Ext<'a> {
    fn of(e: &'a Value) -> Option<Self> {
        let bare = ext_id(e)?;
        let version = e["extensionId"]["version"]
            .as_str()
            .filter(|v| !v.is_empty())
            .map(String::from);
        let string_id = match &version {
            Some(v) => format!("{bare}@{v}"),
            None => bare.clone(),
        };
        Some(Self {
            string_id,
            bare,
            version,
            raw: e,
        })
    }

    /// legacy getConfig: the raw config without `__specific` ("-" when removed)
    fn config(&self) -> Value {
        let c = &self.raw["config"];
        if c == "-" {
            return c.clone();
        }
        let mut c = if c.is_object() { c.clone() } else { json!({}) };
        if let Some(o) = c.as_object_mut() {
            o.shift_remove("__specific");
        }
        c
    }

    fn specific(&self) -> bool {
        self.raw["config"]["__specific"] == true
    }
}

fn exts(v: &Version) -> Vec<Ext<'_>> {
    v.value["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Ext::of)
        .collect()
}

/// legacy findExtension(id, ignoreVersion = true): an entry whose id without version equals `id`. The config merger
/// passes it an aspect's stringId, so a versioned one (`scope/name@0.0.5`) matches nothing - legacy's behavior, which
/// makes a component aspect at another version on the other side an addition (its config merged in), never a
/// "removed on one side" conflict.
fn find<'a, 'b>(list: &'b [Ext<'a>], id: &str) -> Option<&'b Ext<'a>> {
    list.iter().find(|e| e.bare == id)
}

fn same(a: &Value, b: &Value) -> bool {
    // JSON.stringify equality (key order included)
    serde_json::to_string(a).ok() == serde_json::to_string(b).ok()
}

fn is_hash(v: &str) -> bool {
    v.len() == 40 && v.bytes().all(|b| b.is_ascii_hexdigit())
}

/// semver.satisfies(version, range), false for anything unparsable (like node-semver)
fn satisfies(version: &str, range: &str) -> bool {
    match (Semver::parse(version), Range::parse(range)) {
        (Some(v), Some(r)) => r.satisfies(&v),
        _ => false,
    }
}

#[derive(Debug, Clone)]
struct PolicyEntry {
    name: String,
    version: String,
    lifecycle: &'static str,
    force: bool,
}

fn lifecycle_of(key: &str) -> &'static str {
    match key {
        "devDependencies" => "dev",
        "peerDependencies" => "peer",
        _ => "runtime",
    }
}

fn dep_type_of(lifecycle: &str) -> &'static str {
    match lifecycle {
        "dev" => "devDependencies",
        "peer" => "peerDependencies",
        _ => "dependencies",
    }
}

/// VariantPolicy.fromConfigObject(config.policy).entries: runtime, dev, peer; object entries are forced
fn config_policy(config: &Value) -> Vec<PolicyEntry> {
    let mut out = Vec::new();
    for key in DEP_FIELDS {
        match &config["policy"][key] {
            Value::Array(items) => {
                for i in items {
                    out.push(PolicyEntry {
                        name: i["name"].as_str().unwrap_or_default().to_string(),
                        version: i["version"].as_str().unwrap_or_default().to_string(),
                        lifecycle: lifecycle_of(key),
                        force: i["force"] == true,
                    });
                }
            }
            Value::Object(m) => {
                for (name, v) in m {
                    let version = v
                        .as_str()
                        .map(String::from)
                        .or_else(|| v["version"].as_str().map(String::from));
                    let Some(version) = version else { continue };
                    out.push(PolicyEntry {
                        name: name.clone(),
                        version,
                        lifecycle: lifecycle_of(key),
                        force: true,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// A dependency from dependency-resolver data, its id without version, with the policy version (legacy getAllDeps).
#[derive(Debug, Clone)]
struct DataDep {
    is_component: bool,
    id: String,
    version: String,
    lifecycle: String,
    source: String,
    package_name: Option<String>,
    policy: Option<String>,
}

fn data_deps(v: &Version) -> Vec<DataDep> {
    let Some(dr) = v.value["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| ext_id(e).as_deref() == Some(DEP_RESOLVER))
    else {
        return vec![];
    };
    let policy = dr["data"]["policy"].as_array().cloned().unwrap_or_default();
    dr["data"]["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let is_component = d["__type"] == "component";
            let raw_id = d["id"].as_str().unwrap_or_default();
            let id = if is_component {
                raw_id.split('@').next().unwrap_or(raw_id).to_string()
            } else {
                raw_id.to_string()
            };
            let version = d["version"].as_str().unwrap_or_default().to_string();
            let policy_ver = if is_component {
                match policy.iter().find(|p| p["dependencyId"] == id.as_str()) {
                    Some(p) => p["value"]["version"].as_str().map(String::from),
                    None => Some(version.clone()),
                }
            } else {
                None
            };
            DataDep {
                is_component,
                id,
                version,
                lifecycle: d["lifecycle"].as_str().unwrap_or("runtime").to_string(),
                source: d["source"].as_str().unwrap_or_default().to_string(),
                package_name: d["packageName"].as_str().map(String::from),
                policy: policy_ver,
            }
        })
        .collect()
}

fn data_policy(v: &Version) -> Vec<Value> {
    v.value["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| ext_id(e).as_deref() == Some(DEP_RESOLVER))
        .and_then(|e| e["data"]["policy"].as_array().cloned())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Default)]
struct EnvData {
    id: String,
    version: Option<String>,
}

impl EnvData {
    fn as_str(&self) -> String {
        match &self.version {
            Some(v) => format!("{}@{v}", self.id),
            None => self.id.clone(),
        }
    }
}

pub(crate) struct ConfigMerger<'a> {
    pub comp_id: String,
    /// workspace component ids without version → `id@version` (legacy workspaceIds)
    pub workspace_ids: &'a BTreeMap<String, String>,
    /// the other lane's components as `id@head` (empty when the other side is main)
    pub other_lane_ids: &'a HashSet<String>,
    pub current: &'a Version,
    pub base: &'a Version,
    pub other: &'a Version,
    pub current_label: String,
    pub other_label: String,
    pub strategy: Option<Strategy>,
}

impl ConfigMerger<'_> {
    fn in_workspace_or_other_lane(&self, id: &str, version_on_other: Option<&str>) -> bool {
        self.workspace_ids.contains_key(id)
            || version_on_other.is_some_and(|v| self.other_lane_ids.contains(&format!("{id}@{v}")))
    }

    pub fn merge(&self) -> ConfigMergeResult {
        let (cur, base, oth) = (exts(self.current), exts(self.base), exts(self.other));
        let mut handled: Vec<String> = vec![BUILDER.into(), ENVS.into()];

        // populateEnvs
        let env_of = |list: &[Ext]| -> Option<String> {
            let e = list.iter().find(|e| e.bare == ENVS)?;
            e.raw["config"]["env"]
                .as_str()
                .or_else(|| e.raw["data"]["id"].as_str())
                .map(String::from)
        };
        let env = |list: &[Ext], record: bool, handled: &mut Vec<String>| -> Option<EnvData> {
            let id = env_of(list)?;
            let mut d = EnvData {
                id: id.clone(),
                version: None,
            };
            if let Some(e) = find(list, &id) {
                if record {
                    handled.push(e.string_id.clone());
                }
                d.version = e.version.clone();
            }
            Some(d)
        };
        let current_env = env(&cur, true, &mut handled).unwrap_or_default();
        let other_env = env(&oth, true, &mut handled).unwrap_or_default();
        let base_env = env(&base, false, &mut handled);
        let is_env = |id: &str| id == current_env.id || id == other_env.id;

        let mut results: Vec<AspectResult> = Vec::new();
        for c in &cur {
            if handled.contains(&c.string_id) {
                continue;
            }
            handled.push(c.string_id.clone());
            let b = find(&base, &c.string_id);
            if let Some(o) = find(&oth, &c.string_id) {
                let r = if c.bare == DEP_RESOLVER {
                    Some(self.deps_merge(c, o, b, &is_env))
                } else {
                    self.basic(&c.string_id, c.config(), o.config(), b.map(|b| b.config()))
                        .map(|r| keep_specific(r, o.specific()))
                };
                results.extend(r);
                continue;
            }
            if b.is_some() {
                // removed on other
                match self.strategy {
                    Some(Strategy::Theirs) => results.push(AspectResult {
                        id: c.string_id.clone(),
                        merged: Some("-".into()),
                        conflict: None,
                    }),
                    Some(Strategy::Ours) => {}
                    _ => results.push(AspectResult {
                        id: c.string_id.clone(),
                        merged: None,
                        conflict: Some(Conflict::Basic {
                            current: c.config(),
                            other: "-".into(),
                        }),
                    }),
                }
            }
        }
        for o in &oth {
            let mut id = o.string_id.clone();
            if handled.contains(&id) {
                continue;
            }
            handled.push(id.clone());
            if o.version.is_some() {
                // prefer the workspace's id of an aspect that's a workspace component
                if let Some(ws_id) = self.workspace_ids.get(&o.bare) {
                    if find(&cur, &o.bare).is_some() {
                        continue;
                    }
                    id = ws_id.clone();
                }
            }
            if find(&base, &id).is_some() {
                // removed on current
                results.push(AspectResult {
                    id,
                    merged: None,
                    conflict: Some(Conflict::Basic {
                        current: "-".into(),
                        other: o.config(),
                    }),
                });
                continue;
            }
            results.push(keep_specific(
                AspectResult {
                    id,
                    merged: Some(o.config()),
                    conflict: None,
                },
                o.specific(),
            ));
        }
        let other_envs_specific = oth
            .iter()
            .find(|e| e.bare == ENVS)
            .is_some_and(|e| e.specific());
        if let Some(r) = self.env_strategy(&current_env, &other_env, base_env.as_ref()) {
            results.push(keep_specific(r, other_envs_specific));
        }
        ConfigMergeResult {
            comp_id: self.comp_id.clone(),
            current_label: self.current_label.clone(),
            other_label: self.other_label.clone(),
            results,
        }
    }

    fn basic(
        &self,
        id: &str,
        current: Value,
        other: Value,
        base: Option<Value>,
    ) -> Option<AspectResult> {
        if same(&current, &other) {
            return None;
        }
        if base.as_ref().is_some_and(|b| same(b, &other)) {
            return None;
        }
        if base.as_ref().is_some_and(|b| same(b, &current)) {
            return Some(AspectResult {
                id: id.into(),
                merged: Some(other),
                conflict: None,
            });
        }
        match self.strategy {
            Some(Strategy::Theirs) => Some(AspectResult {
                id: id.into(),
                merged: Some(other),
                conflict: None,
            }),
            Some(Strategy::Ours) => None,
            _ => Some(AspectResult {
                id: id.into(),
                merged: None,
                conflict: Some(Conflict::Basic { current, other }),
            }),
        }
    }

    fn env_strategy(
        &self,
        current: &EnvData,
        other: &EnvData,
        base: Option<&EnvData>,
    ) -> Option<AspectResult> {
        if current.id == other.id && current.version == other.version {
            return None;
        }
        let current_changed_from_base = match base {
            None => true,
            Some(b) => {
                b.id != current.id
                    || matches!((&b.version, &current.version), (Some(bv), Some(cv)) if bv != cv)
            }
        };
        let env_id_changed = current.id != other.id;
        if (current_changed_from_base || !env_id_changed)
            && self.in_workspace_or_other_lane(&current.id, current.version.as_deref())
        {
            return None;
        }
        if !env_id_changed && self.strategy == Some(Strategy::Ours) {
            if let (Some(cv), Some(ov)) = (
                current.version.as_deref().and_then(Semver::parse),
                other.version.as_deref().and_then(Semver::parse),
            ) {
                let base_str = base.map(|b| b.as_str());
                let conflict_shape = base_str
                    .as_ref()
                    .is_none_or(|b| *b != current.as_str() && *b != other.as_str());
                if conflict_shape {
                    return (ov > cv).then(|| AspectResult {
                        id: ENVS.into(),
                        merged: Some(json!({ "env": other.as_str() })),
                        conflict: None,
                    });
                }
            }
        }
        self.basic(
            ENVS,
            json!({ "env": current.as_str() }),
            json!({ "env": other.as_str() }),
            base.map(|b| json!({ "env": b.as_str() })),
        )
    }

    /// legacy depResolverStrategy
    fn deps_merge(
        &self,
        cur_ext: &Ext,
        oth_ext: &Ext,
        base_ext: Option<&Ext>,
        is_env: &dyn Fn(&str) -> bool,
    ) -> AspectResult {
        let current_config = cur_ext.config();
        let other_config = oth_ext.config();
        let base_config = base_ext.map(|b| b.config());
        let current_policy = config_policy(&current_config);
        let other_policy = config_policy(&other_config);
        let base_policy = base_config.as_ref().map(config_policy);

        let current_all = data_deps(self.current);
        let current_auto: Vec<DataDep> = current_all
            .iter()
            .filter(|d| d.source == "auto")
            .cloned()
            .collect();
        let current_data_policy = data_policy(self.current);
        let other_data: Vec<DataDep> = data_deps(self.other)
            .into_iter()
            .filter(|d| d.source == "auto")
            .collect();
        let base_data: Vec<DataDep> = data_deps(self.base)
            .into_iter()
            .filter(|d| d.source == "auto")
            .collect();
        let mut seen = HashSet::new();
        let current_and_other: Vec<DataDep> = current_auto
            .iter()
            .chain(other_data.iter())
            .filter(|d| seen.insert(d.id.clone()))
            .cloned()
            .collect();
        let comp_id_by_pkg = |pkg: &str| {
            current_and_other
                .iter()
                .find(|d| d.is_component && d.package_name.as_deref() == Some(pkg))
                .map(|d| d.id.clone())
        };
        let from_current_data_by_pkg = |pkg: &str| {
            current_all
                .iter()
                .find(|d| {
                    if d.is_component {
                        d.package_name.as_deref() == Some(pkg)
                    } else {
                        d.id == pkg
                    }
                })
                .cloned()
        };
        let _ = &current_data_policy;

        let mut merged: BTreeMap<&'static str, Vec<Value>> = BTreeMap::new();
        let mut conflicted: BTreeMap<&'static str, Vec<Value>> = BTreeMap::new();
        let mut has_conflict = false;

        // config (explicit) policy
        let add_policy_entry =
            |dep: &PolicyEntry, merged: &mut BTreeMap<&'static str, Vec<Value>>| {
                if let Some(cid) = comp_id_by_pkg(&dep.name) {
                    if self.in_workspace_or_other_lane(&cid, Some(&dep.version)) {
                        return;
                    }
                }
                if let Some(fcd) = from_current_data_by_pkg(&dep.name) {
                    if !dep.force {
                        if fcd.version == dep.version {
                            return;
                        }
                        if !is_hash(&fcd.version)
                            && !is_hash(&dep.version)
                            && satisfies(&fcd.version, &dep.version)
                        {
                            return;
                        }
                    }
                }
                merged
                    .entry(dep_type_of(dep.lifecycle))
                    .or_default()
                    .push(json!({ "name": dep.name, "version": dep.version, "force": dep.force }));
            };
        let configs_equal = same(&current_config, &other_config);
        let changed_on_current = base_config.as_ref().is_some_and(|b| same(b, &other_config));
        if !configs_equal && !changed_on_current && current_config != "-" && other_config != "-" {
            if base_config
                .as_ref()
                .is_some_and(|b| same(b, &current_config))
            {
                // changed on other
                for dep in &other_policy {
                    add_policy_entry(dep, &mut merged);
                }
                for cd in &current_policy {
                    let in_base = base_policy
                        .as_ref()
                        .is_some_and(|bp| bp.iter().any(|d| d.name == cd.name));
                    let in_other = other_policy.iter().any(|d| d.name == cd.name);
                    if in_base && !in_other {
                        merged
                            .entry(dep_type_of(cd.lifecycle))
                            .or_default()
                            .push(json!({ "name": cd.name, "version": "-" }));
                    }
                }
            } else if !current_config["policy"].is_null() || !other_config["policy"].is_null() {
                let mut seen = HashSet::new();
                let both: Vec<PolicyEntry> = current_policy
                    .iter()
                    .chain(other_policy.iter())
                    .filter(|d| seen.insert(d.name.clone()))
                    .cloned()
                    .collect();
                for dep in both {
                    let Some(od) = other_policy.iter().find(|d| d.name == dep.name) else {
                        continue;
                    };
                    let Some(cd) = current_policy.iter().find(|d| d.name == dep.name) else {
                        add_policy_entry(od, &mut merged);
                        continue;
                    };
                    if cd.version == od.version {
                        continue;
                    }
                    let bv = base_policy
                        .as_ref()
                        .and_then(|bp| bp.iter().find(|d| d.name == dep.name))
                        .map(|d| d.version.clone());
                    if bv.as_deref() == Some(od.version.as_str()) {
                        continue;
                    }
                    if bv.as_deref() == Some(cd.version.as_str()) {
                        add_policy_entry(od, &mut merged);
                        continue;
                    }
                    if let Some(cid) = comp_id_by_pkg(&dep.name) {
                        if self.in_workspace_or_other_lane(&cid, Some(&od.version)) {
                            continue;
                        }
                    }
                    match self.strategy {
                        Some(Strategy::Theirs) => add_policy_entry(od, &mut merged),
                        Some(Strategy::Ours) => {}
                        _ => {
                            has_conflict = true;
                            conflicted.entry(dep_type_of(dep.lifecycle)).or_default().push(json!({
                                "name": cd.name,
                                "version": format!("{CONFLICT_INDICATOR}{}::{}::", cd.version, od.version),
                                "force": cd.force,
                            }));
                        }
                    }
                }
            }
        }

        // data (auto-detected) dependencies
        let has_config_for =
            |merged: &BTreeMap<&'static str, Vec<Value>>, dep_type: &str, name: &str| {
                merged
                    .get(dep_type)
                    .is_some_and(|l| l.iter().any(|d| d["name"] == name))
            };
        let pkg_name = |d: &DataDep| {
            if d.is_component {
                d.package_name.clone().unwrap_or_default()
            } else {
                d.id.clone()
            }
        };
        let add_data_dep = |d: &DataDep, merged: &mut BTreeMap<&'static str, Vec<Value>>| {
            let dep_type = dep_type_of(&d.lifecycle);
            if d.is_component && self.in_workspace_or_other_lane(&d.id, Some(&d.version)) {
                return;
            }
            if has_config_for(merged, dep_type, &d.id) {
                return;
            }
            merged.entry(dep_type).or_default().push(json!({ "name": pkg_name(d), "version": d.policy.clone().unwrap_or_else(|| d.version.clone()), "force": false }));
        };
        for dd in &current_and_other {
            if is_env(&dd.id) {
                continue;
            }
            let cd = current_all.iter().find(|d| d.id == dd.id);
            let Some(od) = other_data.iter().find(|d| d.id == dd.id) else {
                continue;
            };
            let bd = base_data.iter().find(|d| d.id == dd.id);
            let Some(cd) = cd else {
                if bd.is_none() {
                    add_data_dep(od, &mut merged);
                }
                continue;
            };
            if let (Some(cp), Some(op)) = (&cd.policy, &od.policy) {
                if satisfies(&cd.version, op) || satisfies(&od.version, cp) {
                    continue;
                }
            }
            let cv = cd.policy.clone().unwrap_or_else(|| cd.version.clone());
            let ov = od.policy.clone().unwrap_or_else(|| od.version.clone());
            if cv == ov {
                continue;
            }
            let bv = bd.map(|b| b.policy.clone().unwrap_or_else(|| b.version.clone()));
            if bv.as_deref() == Some(ov.as_str()) {
                continue;
            }
            if cd.is_component && self.in_workspace_or_other_lane(&cd.id, Some(&od.version)) {
                continue;
            }
            let dep_type = dep_type_of(&cd.lifecycle);
            if has_config_for(&merged, dep_type, &cd.id) {
                continue;
            }
            if bv.as_deref() == Some(cv.as_str()) {
                add_data_dep(od, &mut merged);
                continue;
            }
            match self.strategy {
                Some(Strategy::Theirs) => add_data_dep(od, &mut merged),
                Some(Strategy::Ours) => {}
                _ => {
                    has_conflict = true;
                    conflicted.entry(dep_type).or_default().push(json!({
                        "name": pkg_name(cd),
                        "version": format!("{CONFLICT_INDICATOR}{cv}::{ov}::"),
                        "force": false,
                    }));
                }
            }
        }

        let ordered = |m: BTreeMap<&'static str, Vec<Value>>| -> Map<String, Value> {
            let mut out = Map::new();
            for k in DEP_FIELDS {
                if let Some(v) = m.get(k).filter(|v| !v.is_empty()) {
                    out.insert(k.into(), Value::Array(v.clone()));
                }
            }
            out
        };
        let merged = ordered(merged);
        let conflicted = ordered(conflicted);
        AspectResult {
            id: DEP_RESOLVER.into(),
            merged: (!merged.is_empty()).then(|| json!({ "policy": merged })),
            conflict: has_conflict.then_some(Conflict::Deps(conflicted)),
        }
    }
}

fn keep_specific(r: AspectResult, other_specific: bool) -> AspectResult {
    match (&r.merged, other_specific) {
        (Some(Value::Object(m)), true) => {
            let mut m = m.clone();
            m.insert("__specific".into(), true.into());
            AspectResult {
                merged: Some(Value::Object(m)),
                ..r
            }
        }
        _ => r,
    }
}

impl ConfigMergeResult {
    pub fn has_conflicts(&self) -> bool {
        self.results.iter().any(|r| r.conflict.is_some())
    }

    pub fn conflicted_aspects(&self) -> Vec<String> {
        self.results
            .iter()
            .filter(|r| r.conflict.is_some())
            .map(|r| r.id.clone())
            .collect()
    }

    /// legacy getSuccessfullyMergedConfig
    pub fn merged_config(&self) -> Map<String, Value> {
        let mut out = Map::new();
        for r in &self.results {
            if let Some(m) = &r.merged {
                out.insert(r.id.clone(), m.clone());
            }
        }
        out
    }

    fn deps_result_mut(&mut self) -> Option<&mut AspectResult> {
        self.results.iter_mut().find(|r| r.id == DEP_RESOLVER)
    }

    /// legacy generateMergeConflictFile: this component's block of the merge-conflict file
    pub fn conflict_block(&self) -> Option<String> {
        let blocks: Vec<String> = self
            .results
            .iter()
            .filter_map(|r| self.conflict_string(r))
            .map(|c| format_conflict(&c))
            .collect();
        if blocks.is_empty() {
            return None;
        }
        Some(format!("{{\n{}\n}}", concatenate_conflicts(&blocks)))
    }

    fn conflict_string(&self, r: &AspectResult) -> Option<String> {
        let lt = "<".repeat(7);
        let gt = ">".repeat(7);
        match r.conflict.as_ref()? {
            Conflict::Deps(c) => {
                let s = crate::json::stringify_indent(&json!({ "policy": c }), 2).ok()?;
                let mut lines: Vec<String> = s
                    .lines()
                    .map(|line| {
                        if !line.contains(CONFLICT_INDICATOR) {
                            return line.to_string();
                        }
                        let parts: Vec<&str> = line.split("::").collect();
                        let (cur, oth) = (parts.get(1).copied().unwrap_or(""), parts.get(2).copied().unwrap_or(""));
                        format!("{lt} {}\n{}\"version\": \"{cur}\",\n=======\n{}\"version\": \"{oth}\",\n{gt} {}", self.current_label, " ".repeat(8), " ".repeat(8), self.other_label)
                    })
                    .collect();
                lines.remove(0);
                lines.insert(0, format!("\"{DEP_RESOLVER}\": {{"));
                Some(lines.join("\n"))
            }
            Conflict::Basic { current, other } => {
                let pretty = |v: &Value| crate::json::stringify_indent(v, 2).unwrap_or_default();
                let inner = |v: &Value| {
                    let s = pretty(v);
                    let mut l: Vec<&str> = s.lines().collect();
                    if !l.is_empty() {
                        l.remove(0);
                    }
                    l.pop();
                    l.join("\n")
                };
                let id = &r.id;
                Some(if current == "-" {
                    format!(
                        "{lt} {}\n\"{id}\": \"-\"\n=======\n\"{id}\": {}\n{gt} {}",
                        self.current_label,
                        pretty(other),
                        self.other_label
                    )
                } else if other == "-" {
                    format!(
                        "{lt} {}\n\"{id}\": {}\n=======\n\"{id}\": \"-\"\n{gt} {}",
                        self.current_label,
                        pretty(current),
                        self.other_label
                    )
                } else {
                    format!(
                        "\"{id}\": {{\n{lt} {}\n{}\n=======\n{}\n{gt} {}\n}}",
                        self.current_label,
                        inner(current),
                        inner(other),
                        self.other_label
                    )
                })
            }
        }
    }
}

fn format_conflict(c: &str) -> String {
    c.lines()
        .map(|l| {
            let l = format!("  {l}");
            let trimmed = l.trim_start();
            if trimmed.starts_with("<<<<<<<")
                || trimmed.starts_with(">>>>>>>")
                || trimmed.starts_with("=======")
            {
                trimmed.to_string()
            } else {
                l
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn concatenate_conflicts(conflicts: &[String]) -> String {
    let n = conflicts.len();
    conflicts
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if i == n - 1 {
                return c.clone();
            }
            if c.ends_with('}') {
                return format!("{c},");
            }
            let mut lines: Vec<String> = c.lines().map(String::from).collect();
            if let Some(pos) = lines.iter().rposition(|l| l == "  }") {
                lines[pos].push(',');
            }
            lines.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// legacy writeMergeConflictFile for all components: `<ws>/merge-conflict`, or nothing without conflicts.
pub(crate) fn conflict_file(results: &[ConfigMergeResult]) -> Option<String> {
    let divider = "-".repeat(80);
    let blocks: Vec<String> = results
        .iter()
        .filter_map(|r| {
            r.conflict_block()
                .map(|b| format!("{divider}\n[*] {}\n{divider}\n{b}", r.comp_id))
        })
        .collect();
    if blocks.is_empty() {
        return None;
    }
    Some(format!("# Resolve configuration conflicts per component and make sure the Component ID remain in place\n\n{}", blocks.join("\n\n")))
}

impl ConfigMergeResult {
    /// legacy applyVersion's processing of the merged config (it runs before the workspace.jsonc update)
    pub fn finalize(&mut self, current: &Version) {
        if let Some(Value::Object(m)) = self.deps_result_mut().and_then(|d| d.merged.as_mut()) {
            let mut wrapped = Map::new();
            wrapped.insert(DEP_RESOLVER.into(), Value::Object(m.clone()));
            finalize_merged_config(&mut wrapped, current);
            if let Some(Value::Object(f)) = wrapped.remove(DEP_RESOLVER) {
                *m = f;
            }
        }
    }
}

/// legacy applyVersion's processing of a merged config: the current component's own (forced) dependency policy
/// kept alongside the merged one (mergeScopeSpecificDepsPolicy), then deletion markers dropped.
fn finalize_merged_config(merged: &mut Map<String, Value>, current: &Version) {
    let Some(policy) = merged
        .get_mut(DEP_RESOLVER)
        .and_then(|c| c.get_mut("policy"))
        .and_then(|p| p.as_object_mut())
    else {
        return;
    };
    let current_policy = current.value["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| ext_id(e).as_deref() == Some(DEP_RESOLVER))
        .and_then(|e| e["config"]["policy"].as_object().cloned());
    if let Some(scope_policy) = current_policy {
        for (dep_type, deps) in &scope_policy {
            let Some(deps) = deps.as_object() else {
                continue;
            };
            let list = policy.entry(dep_type.clone()).or_insert_with(|| json!([]));
            let Some(list) = list.as_array_mut() else {
                continue;
            };
            for (name, v) in deps {
                if list.iter().any(|d| d["name"] == name.as_str()) {
                    continue;
                }
                list.push(json!({ "name": name, "version": v.as_str().map(Value::from).unwrap_or_else(|| v["version"].clone()), "force": true }));
            }
        }
    }
    let keys: Vec<String> = policy.keys().cloned().collect();
    for k in keys {
        let list: Vec<Value> = policy[&k]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|d| d["version"] != "-")
            .collect();
        if list.is_empty() {
            policy.shift_remove(&k);
        } else {
            policy[&k] = Value::Array(list);
        }
    }
}

/// What a merge does to workspace.jsonc's dependency policy (legacy updateWorkspaceJsoncWithDepsIfNeeded).
#[derive(Debug, Clone, Default)]
pub struct WorkspaceDepsUpdate {
    /// package → (from, to)
    pub updates: BTreeMap<String, (String, String)>,
    /// package → (ours, theirs), left as conflict markers in workspace.jsonc
    pub conflicts: BTreeMap<String, (String, String)>,
    /// package → why it wasn't updated (components want different versions)
    pub unchanged: BTreeMap<String, String>,
    /// why the conflicts couldn't be written into workspace.jsonc (legacy workspaceConfigConflictWriteError)
    pub conflict_write_error: Option<String>,
}

/// Aggregate the merged (non-forced) dependency versions of all merged components and apply the agreed ones to the
/// workspace policy entries that already list them; conflicting ones go into workspace.jsonc as conflict markers.
/// The deps handled here leave the components' conflicts.
pub(crate) fn update_workspace_policy(
    results: &mut [ConfigMergeResult],
    ws_config: &Value,
) -> WorkspaceDepsUpdate {
    let mut out = WorkspaceDepsUpdate::default();
    // name → [(component, version)]
    let collect = |results: &[ConfigMergeResult],
                   conflict: bool|
     -> BTreeMap<String, Vec<(String, String)>> {
        let mut m: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        for r in results {
            let Some(d) = r.results.iter().find(|x| x.id == DEP_RESOLVER) else {
                continue;
            };
            let lists: Option<Map<String, Value>> = if conflict {
                match &d.conflict {
                    Some(Conflict::Deps(c)) => Some(c.clone()),
                    _ => None,
                }
            } else {
                d.merged
                    .as_ref()
                    .filter(|m| *m != "-")
                    .map(|m| m["policy"].as_object().cloned().unwrap_or_default())
            };
            for field in DEP_FIELDS {
                for p in lists
                    .as_ref()
                    .and_then(|l| l.get(field))
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                {
                    if p["force"] == true {
                        continue;
                    }
                    let name = p["name"].as_str().unwrap_or_default().to_string();
                    if !m.contains_key(&name) {
                        order.push(name.clone());
                    }
                    m.entry(name).or_default().push((
                        r.comp_id.clone(),
                        p["version"].as_str().unwrap_or_default().to_string(),
                    ));
                }
            }
        }
        m
    };
    let non_conflict = collect(results, false);
    let conflict = collect(results, true);
    if non_conflict.is_empty() && conflict.is_empty() {
        return out;
    }
    let policy = &ws_config[DEP_RESOLVER]["policy"];
    if !policy.is_object() {
        return out;
    }
    let multiple = |uses: &[(String, String)]| -> String {
        let mut per: Vec<(String, Vec<String>)> = Vec::new();
        for (c, v) in uses {
            let v = if v.contains("::") {
                v.split("::").nth(2).unwrap_or(v).to_string()
            } else {
                v.clone()
            };
            match per.iter_mut().find(|(pv, _)| *pv == v) {
                Some((_, cs)) => cs.push(c.clone()),
                None => per.push((v, vec![c.clone()])),
            }
        }
        let s: Vec<String> = per
            .iter()
            .map(|(v, cs)| {
                format!(
                    "{v} (by {})",
                    if cs.len() > 1 {
                        format!("{} and {} more", cs[0], cs.len() - 1)
                    } else {
                        cs[0].clone()
                    }
                )
            })
            .collect();
        format!("multiple versions found. {}", s.join(", "))
    };
    // the policy as the updates leave it: legacy sets each update on the policy object before it looks at the
    // conflicts, so a package that's both (some components merged it cleanly, others conflict) conflicts with its
    // updated version - the one workspace.jsonc has by then
    let mut updated: HashMap<(&str, String), String> = HashMap::new();
    for (name, uses) in &non_conflict {
        for field in DEP_FIELDS {
            let Some(current) = policy[field][name].as_str() else {
                continue;
            };
            if !uses.iter().all(|(_, v)| *v == uses[0].1) {
                out.unchanged.insert(name.clone(), multiple(uses));
                continue;
            }
            let new = &uses[0].1;
            if current == new {
                continue;
            }
            crate::progress::log(&format!(
                "update workspace.jsonc: {name} from {current} to {new}. Triggered by: {}",
                uses.iter()
                    .map(|(c, _)| c.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            out.updates
                .insert(name.clone(), (current.to_string(), new.clone()));
            updated.insert((field, name.clone()), new.clone());
        }
    }
    let mut handled_conflicts: HashSet<String> = HashSet::new();
    for (name, uses) in &conflict {
        if !uses.iter().all(|(_, v)| *v == uses[0].1) {
            out.unchanged.insert(name.clone(), multiple(uses));
            continue;
        }
        let other = uses[0].1.split("::").nth(2).unwrap_or_default().to_string();
        for field in ["dependencies", "peerDependencies"] {
            let Some(current) = updated
                .get(&(field, name.clone()))
                .map(String::as_str)
                .or_else(|| policy[field][name].as_str())
            else {
                continue;
            };
            handled_conflicts.insert(name.clone());
            let other_semver = snap_to_semver(&other);
            if satisfies(&other_semver, current) {
                continue;
            }
            crate::progress::log(&format!("conflict workspace.jsonc: {name} current: {current}, other: {other_semver}. Triggered by: {}", uses.iter().map(|(c, _)| c.as_str()).collect::<Vec<_>>().join(", ")));
            out.conflicts
                .insert(name.clone(), (current.to_string(), other.clone()));
        }
    }
    if !handled_conflicts.is_empty() {
        for r in results.iter_mut() {
            let Some(d) = r.deps_result_mut() else {
                continue;
            };
            if let Some(Conflict::Deps(c)) = &mut d.conflict {
                for field in DEP_FIELDS {
                    if let Some(list) = c.get_mut(field).and_then(|l| l.as_array_mut()) {
                        list.retain(|p| {
                            !handled_conflicts.contains(p["name"].as_str().unwrap_or_default())
                        });
                        if list.is_empty() {
                            c.shift_remove(field);
                        }
                    }
                }
                if c.is_empty() {
                    d.conflict = None;
                }
            }
        }
    }
    out
}

/// What a checkout or switch does to workspace.jsonc's dependency policy (legacy updateDepsInWorkspaceConfig): the
/// written components' auto-detected dependencies that the policy lists at another version. A newer exact version
/// is a conflict (`theirs`: an update); a higher range, or a version the policy's range allows, an update; an older
/// one is left. `ours` leaves workspace.jsonc as it is.
pub(crate) fn checkout_policy_update(
    ws_config: &Value,
    versions: &[Version],
    ours: bool,
    theirs: bool,
) -> WorkspaceDepsUpdate {
    use crate::install::range::Range;
    let mut out = WorkspaceDepsUpdate::default();
    let policy = &ws_config[DEP_RESOLVER]["policy"];
    if ours || !policy.is_object() {
        return out;
    }
    let ws_version = |field: &str, name: &str| -> Option<String> {
        let v = &policy[field][name];
        v.as_str()
            .or_else(|| v["version"].as_str())
            .map(String::from)
    };
    let in_policy = |name: &str| -> Option<(String, &'static str)> {
        ["dependencies", "peerDependencies"]
            .into_iter()
            .find_map(|f| ws_version(f, name).map(|v| (v, f)))
    };
    // package → the versions the written components have (other than the policy's), in order
    let mut wanted: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for v in versions {
        let deps = v.value["extensions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|e| ext_id(e).as_deref() == Some(DEP_RESOLVER))
            .map(|e| e["data"]["dependencies"].clone());
        for d in deps
            .as_ref()
            .and_then(|d| d.as_array())
            .into_iter()
            .flatten()
        {
            if d["source"] != "auto" {
                continue;
            }
            let name = if d["__type"] == "component" {
                d["packageName"].as_str()
            } else {
                d["id"].as_str()
            };
            let (Some(name), Some(ver)) = (name, d["version"].as_str()) else {
                continue;
            };
            let Some((ws, _)) = in_policy(name) else {
                continue;
            };
            if ws == ver {
                continue;
            }
            let list = wanted.entry(name.to_string()).or_default();
            if !list.iter().any(|x| x == ver) {
                list.push(ver.to_string());
            }
        }
    }
    for (name, vers) in wanted {
        // components disagreeing on the version: left alone
        let [comp] = vers.as_slice() else { continue };
        let Some((ws, _)) = in_policy(&name) else {
            continue;
        };
        let (comp_v, ws_v) = (Semver::parse(comp), Semver::parse(&ws));
        let (comp_r, ws_r) = (
            comp_v.is_none().then(|| Range::parse(comp)).flatten(),
            ws_v.is_none().then(|| Range::parse(&ws)).flatten(),
        );
        enum Act {
            Update(String),
            Conflict,
        }
        // a newer version than the policy's: a conflict, unless the incoming side wins (`theirs`)
        let newer = || {
            if theirs {
                Act::Update(comp.clone())
            } else {
                Act::Conflict
            }
        };
        let act = match (&comp_v, &ws_v, &comp_r, &ws_r) {
            (Some(c), Some(w), _, _) => (c > w).then(newer),
            (None, None, Some(cr), Some(wr)) => match (cr.min_version(), wr.min_version()) {
                (Some(cm), Some(wm)) if cm > wm => Some(Act::Update(comp.clone())),
                _ => None,
            },
            (Some(c), None, _, Some(wr)) => match wr.min_version() {
                Some(wm) if wm > *c => None,
                // the policy's range operator over the component's version
                Some(_) if wr.satisfies(c) => {
                    let op = ws
                        .chars()
                        .next()
                        .filter(|ch| !ch.is_ascii_digit())
                        .map(String::from)
                        .unwrap_or_default();
                    let new = format!("{op}{comp}");
                    Range::parse(&new).is_some().then_some(Act::Update(new))
                }
                Some(_) => Some(newer()),
                None => None,
            },
            (None, Some(w), Some(cr), None) => {
                if cr.satisfies(w) {
                    Some(Act::Update(comp.clone()))
                } else if cr.min_version().is_some_and(|cm| cm > *w) {
                    Some(newer())
                } else {
                    None
                }
            }
            // a snap hash on either side: not updated
            _ => None,
        };
        match act {
            Some(Act::Update(to)) if to != ws => {
                out.updates.insert(name.clone(), (ws.clone(), to));
            }
            Some(Act::Conflict) => {
                out.conflicts
                    .insert(name.clone(), (ws.clone(), comp.clone()));
            }
            _ => {}
        }
    }
    out
}

/// legacy snapToSemver: a snap hash as `0.0.0-<hash>`, anything else as is
pub(crate) fn snap_to_semver(v: &str) -> String {
    if is_hash(v) {
        format!("0.0.0-{v}")
    } else {
        v.to_string()
    }
}

/// Apply `update` to workspace.jsonc's text: versions replaced in place (comments kept); conflicts as
/// `<<<<<<< ours` / `>>>>>>> theirs` blocks around the changed lines (legacy writeWorkspaceJsoncWithConflicts: the
/// file with the updates against the same file with each conflicting dependency at the other version, merged by
/// `git merge-file` over an empty base). Like legacy's writeWorkspaceJsoncWithConflictsGracefully, conflicts that
/// can't be written leave the file with its updates only, and the reason in `update.conflict_write_error` for the
/// command's output: the merge itself goes on.
pub(crate) fn apply_workspace_policy(src: &str, update: &mut WorkspaceDepsUpdate) -> String {
    let mut out = src.to_string();
    for (name, (from, to)) in &update.updates {
        let spelled = format!("\"{name}\": \"{from}\"");
        if out.contains(&spelled) {
            out = out.replacen(&spelled, &format!("\"{name}\": \"{to}\""), 1);
            continue;
        }
        // spelled otherwise (legacy sets the policy object and writes the whole file): the entry by its JSON path
        let Ok(cfg) = crate::workspace::jsonc::parse(&out) else {
            continue;
        };
        for field in ["dependencies", "peerDependencies", "devDependencies"] {
            if cfg[DEP_RESOLVER]["policy"][field][name].as_str() == Some(from.as_str()) {
                if let Ok(set) = crate::workspace::jsonc::set_string(
                    &out,
                    &[DEP_RESOLVER, "policy", field, name],
                    to,
                ) {
                    out = set;
                }
            }
        }
    }
    if update.conflicts.is_empty() {
        return out;
    }
    match conflicts_text(&out, &update.conflicts) {
        Ok(with_conflicts) => with_conflicts,
        Err(e) => {
            let list: Vec<String> = update
                .conflicts
                .iter()
                .map(|(name, (ours, theirs))| format!("{name}: ours: {ours}, theirs: {theirs}"))
                .collect();
            update.conflict_write_error = Some(format!(
                "unable to write workspace.jsonc with conflicts, due to an error: \"{e}\".\nsee the conflicts below and edit your workspace.jsonc as you see fit.\n{}",
                list.join("\n")
            ));
            out
        }
    }
}

fn conflicts_text(ours: &str, conflicts: &BTreeMap<String, (String, String)>) -> Result<String> {
    let mut theirs = ours.to_string();
    for (name, (current, other)) in conflicts {
        // e.g. "@ci/8oypmb6p-remote.bar.foo": "^0.0.3"
        let original = format!("\"{name}\": \"{current}\"");
        if !theirs.contains(&original) {
            anyhow::bail!("unable to find the dependency {original} in the workspace.jsonc");
        }
        theirs = theirs.replacen(&original, &format!("\"{name}\": \"{other}\""), 1);
    }
    match crate::merge::merge_text(b"", ours.as_bytes(), theirs.as_bytes(), "ours", "theirs") {
        Err(conflicted) => Ok(String::from_utf8_lossy(&conflicted).into_owned()),
        Ok(_) => anyhow::bail!("unable to generate conflict from the workspace.jsonc file"),
    }
}

/// After planning a merge's diverged components: workspace.jsonc's policy updated (or left with conflict markers)
/// from their merged dependencies, and their config conflicts written to `<ws>/merge-conflict`.
pub(crate) fn write_outcome(
    ws: &crate::workspace::Workspace,
    results: &mut [ConfigMergeResult],
) -> Result<WorkspaceDepsUpdate> {
    let mut update = WorkspaceDepsUpdate::default();
    let path = ws.root.join(crate::workspace::WORKSPACE_JSONC);
    if let Some(cfg) = ws.config()? {
        update = update_workspace_policy(results, &cfg);
        if !update.updates.is_empty() || !update.conflicts.is_empty() {
            let src = std::fs::read_to_string(&path)?;
            std::fs::write(&path, apply_workspace_policy(&src, &mut update))?;
        }
    }
    if let Some(content) = conflict_file(results) {
        std::fs::write(ws.root.join("merge-conflict"), content)?;
    }
    Ok(update)
}

/// After a snap (legacy removeMergeConfigFromComponents): the snapped components' entries leave the merge-conflict
/// file; it's deleted once nothing is during a merge.
pub(crate) fn remove_snapped_conflicts(
    root: &std::path::Path,
    snapped: &[crate::models::ComponentId],
    still_unmerged: bool,
) -> Result<()> {
    let path = root.join("merge-conflict");
    let Ok(src) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let divider = "-".repeat(80);
    let kept: Vec<&str> = src
        .split('\n')
        .filter(|l| *l != divider && !l.starts_with('#'))
        .collect();
    let mut blocks: Vec<(String, String)> = Vec::new();
    for item in kept.join("\n").split("[*]") {
        let mut lines = item.split('\n');
        let id = lines.next().unwrap_or_default().trim().to_string();
        if id.is_empty() {
            continue;
        }
        blocks.push((id, lines.collect::<Vec<_>>().join("\n")));
    }
    blocks.retain(|(id, _)| !snapped.iter().any(|s| s.to_string() == *id));
    if blocks.is_empty() || !still_unmerged {
        std::fs::remove_file(&path)?;
        return Ok(());
    }
    let body: Vec<String> = blocks
        .iter()
        .map(|(id, c)| format!("{divider}\n[*] {id}\n{divider}\n{c}"))
        .collect();
    std::fs::write(&path, format!("# Resolve configuration conflicts per component and make sure the Component ID remain in place\n\n{}", body.join("\n\n")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WS: &str = "{\n  \"teambit.dependencies/dependency-resolver\": {\n    \"policy\": {\n      \"dependencies\": {\n        \"a\": \"^1.0.0\",\n        \"b\": \"2.0.0\",\n        \"c\": \"3.0.0\"\n      }\n    }\n  }\n}\n";

    fn update(
        updates: &[(&str, &str, &str)],
        conflicts: &[(&str, &str, &str)],
    ) -> WorkspaceDepsUpdate {
        let map = |l: &[(&str, &str, &str)]| {
            l.iter()
                .map(|(n, a, b)| (n.to_string(), (a.to_string(), b.to_string())))
                .collect()
        };
        WorkspaceDepsUpdate {
            updates: map(updates),
            conflicts: map(conflicts),
            ..Default::default()
        }
    }

    /// a package updated and conflicted: the conflict is against the updated version (legacy sets the update first)
    #[test]
    fn a_conflict_after_an_update_of_the_same_package() {
        let mut u = update(&[("a", "^1.0.0", "1.0.0")], &[("a", "1.0.0", "0.9.0")]);
        let out = apply_workspace_policy(WS, &mut u);
        assert!(
            u.conflict_write_error.is_none(),
            "{:?}",
            u.conflict_write_error
        );
        assert!(out.contains("<<<<<<< ours\n        \"a\": \"1.0.0\",\n=======\n        \"a\": \"0.9.0\",\n>>>>>>> theirs\n"), "{out}");
        assert!(!out.contains("^1.0.0"), "{out}");
    }

    /// conflicts on lines close together are one block, as git merge-file joins them
    #[test]
    fn close_conflicts_are_one_block() {
        let mut u = update(&[], &[("a", "^1.0.0", "1.1.0"), ("c", "3.0.0", "3.1.0")]);
        let out = apply_workspace_policy(WS, &mut u);
        assert_eq!(out.matches("<<<<<<< ours").count(), 1, "{out}");
        assert!(out.contains("=======\n        \"a\": \"1.1.0\",\n        \"b\": \"2.0.0\",\n        \"c\": \"3.1.0\"\n>>>>>>> theirs"), "{out}");
    }

    /// a conflict that can't be written: the updates stay, the error says what to resolve (legacy
    /// writeWorkspaceJsoncWithConflictsGracefully)
    #[test]
    fn a_conflict_not_in_the_file_is_reported_not_thrown() {
        let mut u = update(&[("b", "2.0.0", "2.1.0")], &[("x", "1.0.0", "2.0.0")]);
        let out = apply_workspace_policy(WS, &mut u);
        assert!(out.contains("\"b\": \"2.1.0\""), "{out}");
        assert!(!out.contains("<<<<<<<"), "{out}");
        let e = u.conflict_write_error.expect("an error");
        assert!(e.starts_with("unable to write workspace.jsonc with conflicts, due to an error: \"unable to find the dependency \"x\": \"1.0.0\" in the workspace.jsonc\"."), "{e}");
        assert!(e.ends_with("\nx: ours: 1.0.0, theirs: 2.0.0"), "{e}");
    }

    /// conflicts that change nothing (the same snap on both sides): no markers to write, reported
    #[test]
    fn conflicts_without_a_change_are_reported() {
        let mut u = update(&[], &[("b", "2.0.0", "2.0.0")]);
        let out = apply_workspace_policy(WS, &mut u);
        assert_eq!(out, WS);
        assert!(u
            .conflict_write_error
            .unwrap()
            .contains("unable to generate conflict from the workspace.jsonc file"));
    }

    /// an update to an entry spelled without the space: set by its JSON path
    #[test]
    fn an_update_spelled_otherwise() {
        let ws = WS.replace("\"b\": \"2.0.0\"", "\"b\":\"2.0.0\"");
        let mut u = update(&[("b", "2.0.0", "2.1.0")], &[]);
        let out = apply_workspace_policy(&ws, &mut u);
        assert!(out.contains("\"b\":\"2.1.0\""), "{out}");
    }
}
