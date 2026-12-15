//! `<scope>/unmerged.json` (legacy components/legacy/scope/lanes/unmerged-components.ts): components a merge
//! left to be snapped - their other head, the lane it came from, squash/unrelated, the merged config.
//! The next snap consumes an entry: the merge snap gets both heads as parents (or the squashed / unrelated
//! form) and, without a message, `merge <lane>`.

use crate::program::BIT;
use anyhow::{bail, Result};
use serde_json::{json, Map, Value};

use crate::models::ComponentId;
use crate::repo::{read_json_opt, Repository};

pub struct Unmerged {
    entries: Vec<Value>,
    changed: bool,
}

fn matches(e: &Value, id: &ComponentId) -> bool {
    e["id"]["name"] == id.name.as_str() && e["id"]["scope"] == id.scope.as_str()
}

impl Unmerged {
    pub fn load(repo: &Repository) -> Result<Self> {
        let entries = read_json_opt(&repo.path.join("unmerged.json"))?
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        Ok(Self {
            entries,
            changed: false,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn ids(&self) -> Vec<ComponentId> {
        self.entries
            .iter()
            .map(|e| {
                ComponentId::new(
                    e["id"]["scope"].as_str().unwrap_or_default(),
                    e["id"]["name"].as_str().unwrap_or_default(),
                )
            })
            .collect()
    }

    pub fn entry(&self, id: &ComponentId) -> Option<&Value> {
        self.entries.iter().find(|e| matches(e, id))
    }

    /// A new entry (legacy addEntry: one per component).
    pub fn add(&mut self, entry: Value) -> Result<()> {
        let id = ComponentId::new(
            entry["id"]["scope"].as_str().unwrap_or_default(),
            entry["id"]["name"].as_str().unwrap_or_default(),
        );
        if self.entry(&id).is_some() {
            bail!("{id} is already during a merge ({BIT} merge --resolve or --abort it first)");
        }
        self.entries.push(entry);
        self.changed = true;
        Ok(())
    }

    pub fn remove(&mut self, id: &ComponentId) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| !matches(e, id));
        let removed = self.entries.len() != before;
        self.changed |= removed;
        removed
    }

    pub fn remove_all(&mut self) {
        self.changed |= !self.entries.is_empty();
        self.entries.clear();
    }

    /// `JSON.stringify(entries, null, 2)`, no trailing newline; only when something changed.
    pub fn write(&self, repo: &Repository) -> Result<()> {
        if self.changed {
            std::fs::write(
                repo.path.join("unmerged.json"),
                crate::json::stringify_indent(&Value::Array(self.entries.clone()), 2)?,
            )?;
        }
        Ok(())
    }

    /// The default message of a merge snap: `merge <lane id>` (main: `merge <scope>/main`).
    pub fn snap_message(entry: &Value) -> String {
        format!(
            "merge {}/{}",
            entry["laneId"]["scope"].as_str().unwrap_or_default(),
            entry["laneId"]["name"].as_str().unwrap_or_default()
        )
    }

    /// The merge snap's parents (and squash / unrelated metadata), on a Version being snapped whose
    /// `parents` are [the current head] (legacy SnappingMain._addCompToObjects). The merged config was applied
    /// when the component was loaded (fs_version's merge config).
    pub fn apply_to_version(
        entry: &Value,
        version: &mut Map<String, Value>,
        username: Option<&str>,
        email: Option<&str>,
        date: &str,
    ) {
        let head = entry["head"].clone();
        let current: Vec<Value> = version
            .get("parents")
            .and_then(|p| p.as_array().cloned())
            .unwrap_or_default();
        if let Some(u) = entry.get("unrelated").filter(|u| u.is_object()) {
            version.insert(
                "unrelated".into(),
                json!({ "head": u["unrelatedHead"], "laneId": u["unrelatedLaneId"] }),
            );
            version.insert("parents".into(), json!([u["headOnCurrentLane"]]));
            return;
        }
        if entry["unrelated"] == true {
            version.insert("unrelated".into(), json!({ "head": current.first().cloned().unwrap_or(Value::Null), "laneId": entry["laneId"] }));
            version.insert("parents".into(), json!([head]));
            return;
        }
        if entry["shouldSquash"] == true {
            // parents stay [current]; the other head is recorded as squashed
            let mut prev = current.clone();
            prev.truncate(1);
            prev.push(head);
            version.insert(
                "squashed".into(),
                json!({ "previousParents": prev, "laneId": entry["laneId"] }),
            );
            let mut log = Map::new();
            if let Some(u) = username {
                log.insert("username".into(), u.into());
            }
            if let Some(e) = email {
                log.insert("email".into(), e.into());
            }
            log.insert("date".into(), date.into());
            log.insert(
                "message".into(),
                format!(
                    "squashed during merge from {}/{}",
                    entry["laneId"]["scope"].as_str().unwrap_or_default(),
                    entry["laneId"]["name"].as_str().unwrap_or_default()
                )
                .into(),
            );
            let modified = version.entry("modified").or_insert_with(|| json!([]));
            if let Some(m) = modified.as_array_mut() {
                m.push(Value::Object(log));
            }
            return;
        }
        let mut parents = current;
        if !parents.contains(&head) {
            parents.push(head);
        }
        version.insert("parents".into(), Value::Array(parents));
    }
}
