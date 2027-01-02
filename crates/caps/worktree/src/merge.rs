//! The three-way merge of a child back into its parent: B (the base), P (the parent now), C (the child now), per path
//! and, for the structured files, per key. Pure: it reads the three sides and returns a plan (what to write and delete
//! in the parent, what changed, the conflicts); [`crate::apply`] writes it.
//!
//! - Files: compared whole (bytes plus the executable bit; a symlink by its target). C's change goes in where P didn't
//!   change the path; the same change on both sides is nothing; different changes are a conflict (`both-modified`,
//!   `both-added`, `modify-delete`, `delete-modify`). Renames in C (a deleted and an added path with the same content)
//!   are reported as such and applied as delete plus add.
//! - `.bitmap`: per entry and per field (per aspect under `config`); `$schema-version` and `_bit_lane` stay P's.
//! - `component.json`: per key, per aspect under `extensions`.
//! - `workspace.jsonc` and the root `package.json`: dependency policy per package and type, the rest per key path;
//!   written by editing P's text in place (comments and layout kept).
//! - Lockfiles aren't merged: install regenerates them.

use crate::base::{self, Base};
use crate::files::{FileEntry, Files, LOCKFILES};
use anyhow::Result;
use bit_core::repo::Repository;
use bit_core::workspace::jsonc;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const BITMAP: &str = ".bitmap";
const WORKSPACE_JSONC: &str = "workspace.jsonc";
const PACKAGE_JSON: &str = "package.json";
const DEP_RESOLVER: &str = "teambit.dependencies/dependency-resolver";
const DEP_TYPES: &[&str] = &["dependencies", "devDependencies", "peerDependencies"];

/// What goes into a parent path.
#[derive(Debug, Clone)]
pub enum Content {
    /// the child's file at the same path, expected to hash to `hash`
    FromChild { hash: String, mode: Option<u32> },
    /// bytes made by a structured merge
    Bytes(Vec<u8>),
    /// a symlink
    Link(String),
}

#[derive(Debug, Clone)]
pub struct Write {
    pub path: String,
    pub content: Content,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    /// added | modified | deleted | renamed
    pub change: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deletions: Option<usize>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct KeyChange {
    pub key: String,
    pub change: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentChange {
    pub id: String,
    /// new | modified | removed | moved | renamed
    pub change: String,
    pub root_dir: Option<String>,
    pub from: Option<Value>,
    pub files: Vec<FileChange>,
    pub config: Vec<KeyChange>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyChange {
    pub package: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub file: String,
    /// added | modified | removed
    pub change: String,
    pub to: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct WorkspaceChanges {
    pub files: Vec<FileChange>,
    pub dependencies: Vec<DependencyChange>,
    pub config: Vec<KeyChange>,
}

/// The merge's result.
#[derive(Debug, Default)]
pub struct Plan {
    pub writes: Vec<Write>,
    pub deletes: Vec<String>,
    /// paths renamed in C (from, to)
    pub renames: Vec<(String, String)>,
    pub components: Vec<ComponentChange>,
    pub workspace: WorkspaceChanges,
    pub conflicts: Vec<Value>,
    pub install_required: bool,
}

impl Plan {
    pub fn changes(&self) -> usize {
        self.writes.len() + self.deletes.len()
    }
}

/// The three sides.
pub struct Sides<'a> {
    pub repo: &'a Repository,
    pub base: &'a Base,
    pub parent_root: &'a Path,
    pub parent: &'a Files,
    pub child_root: &'a Path,
    pub child: &'a Files,
    /// unified diffs in the file changes (`diff --patch`)
    pub patches: bool,
}

impl Sides<'_> {
    fn base_bytes(&self, rel: &str) -> Option<Vec<u8>> {
        let e = self.base.files.get(rel)?;
        base::stored_bytes(self.repo, e.hash.as_deref()?).ok()
    }
    fn parent_bytes(&self, rel: &str) -> Option<Vec<u8>> {
        self.parent.get(rel).filter(|e| !e.is_link()).and_then(|_| std::fs::read(self.parent_root.join(rel)).ok())
    }
    fn child_bytes(&self, rel: &str) -> Option<Vec<u8>> {
        self.child.get(rel).filter(|e| !e.is_link()).and_then(|_| std::fs::read(self.child_root.join(rel)).ok())
    }
}

/// A three-way decision on one value.
#[derive(Debug, PartialEq)]
enum Three<T> {
    Keep,
    Take(Option<T>),
    Conflict,
}

fn three<T: PartialEq + Clone>(b: Option<&T>, p: Option<&T>, c: Option<&T>) -> Three<T> {
    if c == b {
        Three::Keep
    } else if p == b {
        Three::Take(c.cloned())
    } else if p == c {
        Three::Keep
    } else {
        Three::Conflict
    }
}

fn file_conflict_reason(b: Option<&FileEntry>, p: Option<&FileEntry>, c: Option<&FileEntry>) -> &'static str {
    match (b, p, c) {
        (None, _, _) => "both-added",
        (Some(_), Some(_), None) => "modify-delete",
        (Some(_), None, Some(_)) => "delete-modify",
        _ => "both-modified",
    }
}

fn is_structured(rel: &str) -> bool {
    rel == BITMAP || rel == WORKSPACE_JSONC || rel == PACKAGE_JSON || rel.ends_with("/component.json") || rel == "component.json"
}

/// Line counts (and a unified diff) between two texts; None for binary content.
fn line_counts(old: Option<&[u8]>, new: Option<&[u8]>, path: &str, patch: bool) -> (Option<usize>, Option<usize>, bool, Option<String>) {
    let text = |b: Option<&[u8]>| -> Option<String> {
        match b {
            None => Some(String::new()),
            Some(b) if b.contains(&0) => None,
            Some(b) => String::from_utf8(b.to_vec()).ok(),
        }
    };
    let (Some(o), Some(n)) = (text(old), text(new)) else { return (None, None, true, None) };
    let p = diffy::create_patch(&o, &n);
    let (mut add, mut del) = (0, 0);
    for h in p.hunks() {
        for l in h.lines() {
            match l {
                diffy::Line::Insert(_) => add += 1,
                diffy::Line::Delete(_) => del += 1,
                diffy::Line::Context(_) => {}
            }
        }
    }
    let patch = patch.then(|| {
        let a = if old.is_some() { format!("a/{path}") } else { "/dev/null".into() };
        let b = if new.is_some() { format!("b/{path}") } else { "/dev/null".into() };
        format!("--- {a}\n+++ {b}\n{}", p.to_string().split_once('\n').and_then(|(_, r)| r.split_once('\n')).map(|(_, r)| r).unwrap_or(""))
    });
    (Some(add), Some(del), false, patch)
}

/// Merge the sides (see the module docs).
pub fn plan(s: &Sides) -> Result<Plan> {
    let mut plan = Plan::default();
    let (b, p, c) = (&s.base.files, s.parent, s.child);
    let paths: BTreeSet<&String> = b.keys().chain(p.keys()).chain(c.keys()).collect();
    // renames in C: a deleted path and an added one with the same content
    let deleted_in_c: Vec<&String> = b.keys().filter(|k| !c.contains_key(*k)).collect();
    let mut added_by_hash: BTreeMap<&str, Vec<&String>> = BTreeMap::new();
    for (k, e) in c.iter().filter(|(k, _)| !b.contains_key(*k)) {
        if let Some(h) = e.hash.as_deref() {
            added_by_hash.entry(h).or_default().push(k);
        }
    }
    let mut renamed_to: BTreeMap<String, String> = BTreeMap::new();
    for d in deleted_in_c {
        let Some(h) = b[d].hash.as_deref() else { continue };
        if let Some(list) = added_by_hash.get_mut(h) {
            if let Some(to) = list.pop() {
                renamed_to.insert(d.clone(), to.clone());
            }
        }
    }
    let renamed_from: BTreeSet<&String> = renamed_to.values().collect();
    let mut file_changes: Vec<FileChange> = Vec::new();
    for rel in paths {
        if is_structured(rel) || LOCKFILES.contains(&rel.as_str()) {
            continue;
        }
        let (be, pe, ce) = (b.get(rel), p.get(rel), c.get(rel));
        match three(be, pe, ce) {
            Three::Keep => {}
            Three::Conflict => plan.conflicts.push(json!({ "reason": file_conflict_reason(be, pe, ce), "path": rel })),
            Three::Take(None) => {
                plan.deletes.push(rel.clone());
                if let Some(to) = renamed_to.get(rel) {
                    plan.renames.push((rel.clone(), to.clone()));
                    file_changes.push(FileChange { path: rel.clone(), change: "renamed".into(), to: Some(to.clone()), ..Default::default() });
                } else {
                    let (a, d, bin, patch) = line_counts(s.parent_bytes(rel).as_deref(), None, rel, s.patches);
                    file_changes.push(FileChange { path: rel.clone(), change: "deleted".into(), additions: a, deletions: d, binary: bin, patch, ..Default::default() });
                }
            }
            Three::Take(Some(e)) => {
                let content = match &e.link {
                    Some(t) => Content::Link(t.clone()),
                    None => Content::FromChild { hash: e.hash.clone().unwrap_or_default(), mode: e.mode },
                };
                plan.writes.push(Write { path: rel.clone(), content });
                // (the rename's target: reported under its source)
                if renamed_from.contains(rel) && pe.is_none() {
                    continue;
                }
                let (a, d, bin, patch) = line_counts(s.parent_bytes(rel).as_deref().filter(|_| pe.is_some()), s.child_bytes(rel).as_deref(), rel, s.patches);
                let change = if pe.is_none() { "added" } else { "modified" };
                file_changes.push(FileChange { path: rel.clone(), change: change.into(), additions: a, deletions: d, binary: bin, patch, ..Default::default() });
            }
        }
    }
    // the structured files
    let bitmaps = merge_bitmap(s, &mut plan)?;
    for rel in b.keys().chain(p.keys()).chain(c.keys()).filter(|r| *r == "component.json" || r.ends_with("/component.json")).collect::<BTreeSet<_>>() {
        merge_json_file(s, rel, &mut plan, &mut file_changes, JsonKind::ComponentJson)?;
    }
    merge_json_file(s, &WORKSPACE_JSONC.to_string(), &mut plan, &mut file_changes, JsonKind::WorkspaceJsonc)?;
    merge_json_file(s, &PACKAGE_JSON.to_string(), &mut plan, &mut file_changes, JsonKind::PackageJson)?;
    // file changes under their components (by root dir, the longest that holds them), the rest the workspace's
    group(&mut plan, file_changes, &bitmaps);
    plan.install_required |= !plan.workspace.dependencies.is_empty() || plan.components.iter().any(|c| c.change == "new" || c.change == "renamed");
    Ok(plan)
}

/// The three `.bitmap`s, parsed (Null when missing).
pub struct Bitmaps {
    pub base: Value,
    pub parent: Value,
    pub child: Value,
}

fn parse_jsonc(bytes: Option<Vec<u8>>) -> Value {
    bytes.and_then(|b| String::from_utf8(b).ok()).and_then(|s| jsonc::parse(&s).ok()).unwrap_or(Value::Null)
}

fn entries(v: &Value) -> BTreeMap<String, Value> {
    v.as_object().into_iter().flatten().filter(|(k, _)| !k.starts_with('$') && !k.starts_with('_')).map(|(k, e)| (k.clone(), e.clone())).collect()
}

fn entry_id(key: &str, e: &Value) -> String {
    let scope = e["scope"].as_str().filter(|s| !s.is_empty()).or(e["defaultScope"].as_str()).unwrap_or_default();
    let name = e["name"].as_str().unwrap_or(key);
    if scope.is_empty() {
        name.to_string()
    } else {
        format!("{scope}/{name}")
    }
}

/// An entry's fields, with `config` split per aspect (`config.<aspect>`).
fn entry_fields(e: Option<&Value>) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for (k, v) in e.and_then(Value::as_object).into_iter().flatten() {
        if k == "config" {
            for (a, av) in v.as_object().into_iter().flatten() {
                out.insert(format!("config.{a}"), av.clone());
            }
        } else {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

fn from_fields(fields: BTreeMap<String, Value>) -> Value {
    let mut o = Map::new();
    let mut config = Map::new();
    for (k, v) in fields {
        match k.strip_prefix("config.") {
            Some(a) => {
                config.insert(a.to_string(), v);
            }
            None => {
                o.insert(k, v);
            }
        }
    }
    if !config.is_empty() {
        o.insert("config".into(), Value::Object(config));
    }
    Value::Object(o)
}

fn merge_bitmap(s: &Sides, plan: &mut Plan) -> Result<Bitmaps> {
    let bb = parse_jsonc(s.base_bytes(BITMAP));
    let pb = parse_jsonc(s.parent_bytes(BITMAP));
    let cb = parse_jsonc(s.child_bytes(BITMAP));
    let (be, pe, ce) = (entries(&bb), entries(&pb), entries(&cb));
    let keys: BTreeSet<&String> = be.keys().chain(pe.keys()).chain(ce.keys()).collect();
    let mut merged: BTreeMap<String, Value> = pe.clone();
    let mut changed = false;
    let mut comps: Vec<ComponentChange> = Vec::new();
    for k in keys {
        let (b, p, c) = (be.get(k), pe.get(k), ce.get(k));
        let id = entry_id(k, c.or(p).or(b).unwrap());
        match three(b, p, c) {
            Three::Keep => {}
            Three::Take(v) => {
                changed = true;
                match v {
                    Some(v) => {
                        merged.insert(k.clone(), v.clone());
                    }
                    None => {
                        merged.remove(k);
                    }
                }
            }
            Three::Conflict => match (b, p, c) {
                (None, _, _) => plan.conflicts.push(json!({ "reason": "component-added-both", "component": id })),
                (Some(_), None, _) | (Some(_), _, None) => plan.conflicts.push(json!({ "reason": "component-modify-delete", "component": id })),
                _ => {
                    // per field (per aspect under config)
                    let (bf, pf, cf) = (entry_fields(b), entry_fields(p), entry_fields(c));
                    let mut out = pf.clone();
                    let mut ok = true;
                    for f in bf.keys().chain(pf.keys()).chain(cf.keys()).collect::<BTreeSet<_>>() {
                        match three(bf.get(f), pf.get(f), cf.get(f)) {
                            Three::Keep => {}
                            Three::Take(Some(v)) => {
                                out.insert(f.clone(), v);
                            }
                            Three::Take(None) => {
                                out.remove(f);
                            }
                            Three::Conflict => {
                                ok = false;
                                plan.conflicts.push(json!({ "reason": "component-conflict", "component": id, "key": f, "base": bf.get(f), "parent": pf.get(f), "child": cf.get(f) }));
                            }
                        }
                    }
                    if ok {
                        changed = true;
                        merged.insert(k.clone(), from_fields(out));
                    }
                }
            },
        }
        // what C changed in the entry, for the report
        if b != c {
            let change = match (b, c) {
                (None, Some(_)) => "new",
                (Some(_), None) => "removed",
                (Some(bv), Some(cv)) if bv["rootDir"] != cv["rootDir"] => "moved",
                _ => "modified",
            };
            let (bf, cf) = (entry_fields(b), entry_fields(c));
            let config: Vec<KeyChange> = bf
                .keys()
                .chain(cf.keys())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .filter(|f| bf.get(*f) != cf.get(*f) && *f != "rootDir")
                .map(|f| KeyChange { key: f.strip_prefix("config.").unwrap_or(f).to_string(), change: if bf.contains_key(f) && cf.contains_key(f) { "modified" } else if cf.contains_key(f) { "added" } else { "removed" }.into() })
                .filter(|_| b.is_some() && c.is_some())
                .collect();
            let from = (change == "moved").then(|| json!({ "id": id, "rootDir": b.and_then(|v| v["rootDir"].as_str()) }));
            comps.push(ComponentChange { id, change: change.into(), root_dir: c.or(b).and_then(|v| v["rootDir"].as_str()).map(String::from), from, files: Vec::new(), config });
        }
    }
    // a removed entry and a new one at the same root dir: a rename
    let removed: Vec<usize> = comps.iter().enumerate().filter(|(_, c)| c.change == "removed").map(|(i, _)| i).collect();
    let mut drop = BTreeSet::new();
    for r in removed {
        if let Some(n) = comps.iter().position(|c| c.change == "new" && c.root_dir.is_some() && c.root_dir == comps[r].root_dir) {
            comps[n].change = "renamed".into();
            comps[n].from = Some(json!({ "id": comps[r].id, "rootDir": comps[r].root_dir }));
            drop.insert(r);
        }
    }
    plan.components = comps.into_iter().enumerate().filter(|(i, _)| !drop.contains(i)).map(|(_, c)| c).collect();
    if changed {
        let mut out = Map::new();
        for (k, v) in &merged {
            out.insert(k.clone(), v.clone());
        }
        // (top-level keys are P's)
        for (k, v) in pb.as_object().into_iter().flatten().filter(|(k, _)| k.starts_with('$') || k.starts_with('_')) {
            out.insert(k.clone(), v.clone());
        }
        let text = bit_core::workspace::BitMap::parse(&serde_json::to_string(&Value::Object(out))?)?.to_string()?;
        plan.writes.push(Write { path: BITMAP.into(), content: Content::Bytes(text.into_bytes()) });
    }
    Ok(Bitmaps { base: bb, parent: pb, child: cb })
}

#[derive(Clone, Copy, PartialEq)]
enum JsonKind {
    ComponentJson,
    WorkspaceJsonc,
    PackageJson,
}

/// The key paths a structured JSON file merges on: `[key]`, or `[aspect, key]` a level down where the file nests
/// (component.json's `extensions`, workspace.jsonc's aspects), with dependency policies per package.
fn key_paths(v: &Value, kind: JsonKind) -> BTreeMap<Vec<String>, Value> {
    let mut out = BTreeMap::new();
    for (k, val) in v.as_object().into_iter().flatten() {
        let nested = match kind {
            JsonKind::ComponentJson => k == "extensions",
            JsonKind::WorkspaceJsonc => val.is_object(),
            JsonKind::PackageJson => DEP_TYPES.contains(&k.as_str()),
        };
        if !nested {
            out.insert(vec![k.clone()], val.clone());
            continue;
        }
        for (k2, v2) in val.as_object().into_iter().flatten() {
            if kind == JsonKind::WorkspaceJsonc && k == DEP_RESOLVER && k2 == "policy" {
                for (t, pkgs) in v2.as_object().into_iter().flatten() {
                    match pkgs.as_object() {
                        Some(pk) if DEP_TYPES.contains(&t.as_str()) => {
                            for (name, range) in pk {
                                out.insert(vec![k.clone(), k2.clone(), t.clone(), name.clone()], range.clone());
                            }
                        }
                        _ => {
                            out.insert(vec![k.clone(), k2.clone(), t.clone()], pkgs.clone());
                        }
                    }
                }
                continue;
            }
            out.insert(vec![k.clone(), k2.clone()], v2.clone());
        }
    }
    out
}

/// A dependency key path: (type, package).
fn dependency_of(path: &[String], kind: JsonKind) -> Option<(String, String)> {
    match kind {
        JsonKind::WorkspaceJsonc if path.len() == 4 && path[0] == DEP_RESOLVER && path[1] == "policy" => Some((path[2].clone(), path[3].clone())),
        JsonKind::PackageJson if path.len() == 2 => Some((path[0].clone(), path[1].clone())),
        _ => None,
    }
}

fn merge_json_file(s: &Sides, rel: &String, plan: &mut Plan, file_changes: &mut Vec<FileChange>, kind: JsonKind) -> Result<()> {
    let (be, pe, ce) = (s.base.files.get(rel), s.parent.get(rel), s.child.get(rel));
    match three(be, pe, ce) {
        Three::Keep => return Ok(()),
        // only C touched it: C's file as is
        Three::Take(v) => {
            match v {
                None => {
                    plan.deletes.push(rel.clone());
                    file_changes.push(FileChange { path: rel.clone(), change: "deleted".into(), ..Default::default() });
                }
                Some(e) => {
                    plan.writes.push(Write { path: rel.clone(), content: Content::FromChild { hash: e.hash.clone().unwrap_or_default(), mode: e.mode } });
                    let (a, d, bin, patch) = line_counts(s.parent_bytes(rel).as_deref(), s.child_bytes(rel).as_deref(), rel, s.patches);
                    file_changes.push(FileChange { path: rel.clone(), change: if pe.is_some() { "modified" } else { "added" }.into(), additions: a, deletions: d, binary: bin, patch, ..Default::default() });
                }
            }
            report_keys(s, rel, plan, kind);
            return Ok(());
        }
        Three::Conflict => {}
    }
    // both changed it: per key path, editing P's text
    let (bt, pt, ct) = (s.base_bytes(rel), s.parent_bytes(rel), s.child_bytes(rel));
    let (Some(pt), Some(ct)) = (pt.and_then(|b| String::from_utf8(b).ok()), ct.and_then(|b| String::from_utf8(b).ok())) else {
        plan.conflicts.push(json!({ "reason": file_conflict_reason(be, pe, ce), "path": rel }));
        return Ok(());
    };
    let parse = |t: &str| jsonc::parse(t).ok();
    let (Some(bv), Some(pv), Some(cv)) = (bt.as_deref().map(|b| String::from_utf8_lossy(b).to_string()).map_or(Some(json!({})), |t| parse(&t)), parse(&pt), parse(&ct)) else {
        plan.conflicts.push(json!({ "reason": "both-modified", "path": rel }));
        return Ok(());
    };
    let (bk, pk, ck) = (key_paths(&bv, kind), key_paths(&pv, kind), key_paths(&cv, kind));
    let mut text = pt.clone();
    let mut edited = false;
    let component = component_of_path(rel, s);
    for path in bk.keys().chain(pk.keys()).chain(ck.keys()).collect::<BTreeSet<_>>() {
        let (b, p, c) = (bk.get(path), pk.get(path), ck.get(path));
        let segs: Vec<&str> = path.iter().map(String::as_str).collect();
        match three(b, p, c) {
            Three::Keep => {}
            Three::Take(Some(v)) => {
                text = jsonc::set_value_pretty(&text, &segs, &v)?;
                edited = true;
            }
            Three::Take(None) => {
                text = jsonc::remove_key(&text, &segs)?.0;
                edited = true;
            }
            Three::Conflict => {
                let key = path.join(".");
                let mut conflict = match (dependency_of(path, kind), kind) {
                    (Some((t, pkg)), _) => json!({ "reason": "dependency-conflict", "file": rel, "package": pkg, "type": t }),
                    (None, JsonKind::ComponentJson) => json!({ "reason": "component-config-conflict", "file": rel, "component": component, "key": key }),
                    (None, _) => json!({ "reason": "workspace-config-conflict", "file": rel, "key": key }),
                };
                conflict["base"] = b.cloned().unwrap_or(Value::Null);
                conflict["parent"] = p.cloned().unwrap_or(Value::Null);
                conflict["child"] = c.cloned().unwrap_or(Value::Null);
                plan.conflicts.push(conflict);
            }
        }
    }
    if edited {
        let (a, d, bin, patch) = line_counts(Some(pt.as_bytes()), Some(text.as_bytes()), rel, s.patches);
        plan.writes.push(Write { path: rel.clone(), content: Content::Bytes(text.into_bytes()) });
        file_changes.push(FileChange { path: rel.clone(), change: "modified".into(), additions: a, deletions: d, binary: bin, patch, ..Default::default() });
    }
    report_keys(s, rel, plan, kind);
    Ok(())
}

/// What C changed in a structured file, per key path, for the report (dependencies, workspace config).
fn report_keys(s: &Sides, rel: &String, plan: &mut Plan, kind: JsonKind) {
    let parse = |b: Option<Vec<u8>>| b.and_then(|b| String::from_utf8(b).ok()).and_then(|t| jsonc::parse(&t).ok()).unwrap_or(json!({}));
    let (bv, cv) = (parse(s.base_bytes(rel)), parse(s.child_bytes(rel)));
    let (bk, ck) = (key_paths(&bv, kind), key_paths(&cv, kind));
    for path in bk.keys().chain(ck.keys()).collect::<BTreeSet<_>>() {
        let (b, c) = (bk.get(path), ck.get(path));
        if b == c {
            continue;
        }
        let change = match (b, c) {
            (None, Some(_)) => "added",
            (Some(_), None) => "removed",
            _ => "modified",
        };
        match (dependency_of(path, kind), kind) {
            (Some((t, pkg)), _) => plan.workspace.dependencies.push(DependencyChange { package: pkg, kind: t, file: rel.clone(), change: change.into(), to: c.and_then(|v| v.as_str()).map(String::from) }),
            (None, JsonKind::WorkspaceJsonc) => plan.workspace.config.push(KeyChange { key: path.join("."), change: change.into() }),
            (None, JsonKind::ComponentJson) => {
                if let Some(comp) = component_of_path(rel, s) {
                    if let Some(cc) = plan.components.iter_mut().find(|c| c.id == comp) {
                        cc.config.push(KeyChange { key: path.join("."), change: change.into() });
                    }
                }
            }
            _ => {}
        }
    }
    // a component's dependency config in component.json changed: install
    if kind == JsonKind::ComponentJson && bk.iter().any(|(k, v)| k.first().is_some_and(|f| f == "extensions") && ck.get(k) != Some(v)) {
        plan.install_required = true;
    }
}

/// The id of the component whose root dir holds `rel` (the child's `.bitmap`, else the parent's).
fn component_of_path(rel: &str, s: &Sides) -> Option<String> {
    let parse = |b: Option<Vec<u8>>| parse_jsonc(b);
    let maps = [parse(s.child_bytes(BITMAP)), parse(s.parent_bytes(BITMAP))];
    let mut best: Option<(usize, String)> = None;
    for m in &maps {
        for (k, e) in entries(m) {
            let Some(root) = e["rootDir"].as_str() else { continue };
            let root = root.trim_end_matches('/');
            if rel.starts_with(&format!("{root}/")) && best.as_ref().is_none_or(|(l, _)| root.len() > *l) {
                best = Some((root.len(), entry_id(&k, &e)));
            }
        }
    }
    best.map(|(_, id)| id)
}

/// File changes under the component whose root dir holds them (a component changed only in its files: `modified`),
/// the rest the workspace's.
fn group(plan: &mut Plan, changes: Vec<FileChange>, bitmaps: &Bitmaps) {
    let mut roots: Vec<(String, String)> = Vec::new();
    for m in [&bitmaps.child, &bitmaps.parent, &bitmaps.base] {
        for (k, e) in entries(m) {
            if let Some(r) = e["rootDir"].as_str() {
                let id = entry_id(&k, &e);
                if !roots.iter().any(|(rr, _)| rr == r) {
                    roots.push((r.trim_end_matches('/').to_string(), id));
                }
            }
        }
    }
    roots.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    for fc in changes {
        let owner = roots.iter().find(|(r, _)| fc.path.starts_with(&format!("{r}/"))).map(|(r, id)| (r.clone(), id.clone()));
        match owner {
            Some((root, id)) => match plan.components.iter_mut().find(|c| c.id == id) {
                Some(c) => c.files.push(fc),
                None => plan.components.push(ComponentChange { id, change: "modified".into(), root_dir: Some(root), from: None, files: vec![fc], config: Vec::new() }),
            },
            None => plan.workspace.files.push(fc),
        }
    }
    plan.components.sort_by(|a, b| a.id.cmp(&b.id));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_way() {
        let (a, b, c) = (1, 2, 3);
        assert_eq!(three(Some(&a), Some(&a), Some(&a)), Three::Keep);
        assert_eq!(three(Some(&a), Some(&b), Some(&a)), Three::Keep, "only the parent changed: its value stays");
        assert_eq!(three(Some(&a), Some(&a), Some(&b)), Three::Take(Some(b)), "only the child changed: taken");
        assert_eq!(three(Some(&a), Some(&b), Some(&b)), Three::Keep, "the same change: nothing to do");
        assert_eq!(three(Some(&a), Some(&b), Some(&c)), Three::Conflict);
        assert_eq!(three(Some(&a), Some(&a), None), Three::Take(None), "deleted in the child");
        assert_eq!(three(None, None, Some(&a)), Three::Take(Some(a)), "added in the child");
        assert_eq!(three(None, Some(&b), Some(&a)), Three::Conflict, "added on both sides, differently");
        assert_eq!(three(Some(&a), None, None), Three::Keep, "deleted on both sides");
    }

    #[test]
    fn dependency_policies_merge_per_package() {
        let v = json!({ DEP_RESOLVER: { "policy": { "dependencies": { "zod": "^3.0.0", "react": "18" }, "peerDependencies": {} } }, "teambit.workspace/workspace": { "name": "x" } });
        let k = key_paths(&v, JsonKind::WorkspaceJsonc);
        assert_eq!(k[&vec![DEP_RESOLVER.to_string(), "policy".into(), "dependencies".into(), "zod".into()]], json!("^3.0.0"));
        assert_eq!(k[&vec!["teambit.workspace/workspace".to_string(), "name".into()]], json!("x"));
        assert_eq!(dependency_of(&[DEP_RESOLVER.into(), "policy".into(), "dependencies".into(), "zod".into()], JsonKind::WorkspaceJsonc), Some(("dependencies".into(), "zod".into())));
    }

    #[test]
    fn line_counts_and_binary() {
        let (a, d, bin, p) = line_counts(Some(b"a\nb\n"), Some(b"a\nc\nd\n"), "x.txt", true);
        assert_eq!((a, d, bin), (Some(2), Some(1), false));
        assert!(p.unwrap().starts_with("--- a/x.txt\n+++ b/x.txt\n@@"));
        assert!(line_counts(Some(b"\0bin"), Some(b"x"), "b", false).2);
    }
}
