//! A component's own config file, `<component dir>/component.json` (legacy workspace/component-config-file):
//! `{ componentId, propagate, defaultScope?, extensions }`. `bitx eject-conf` writes it; once it exists, the
//! component's specific config lives there instead of in .bitmap, and the workspace loads its `extensions` right
//! after .bitmap's config. `propagate` (false by default) decides whether the workspace variants and the model's
//! non-specific config still apply on top of it.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

use crate::workspace::BitMapEntry;

pub const FILE_NAME: &str = "component.json";

#[derive(Debug, Clone)]
pub struct ComponentJson {
    /// `{ scope, name, version? }`
    pub component_id: Value,
    pub propagate: bool,
    pub default_scope: Option<String>,
    /// aspect id (with `@version` for component aspects) → config (`"-"`: removed)
    pub extensions: Map<String, Value>,
}

impl ComponentJson {
    pub fn path(comp_dir: &Path) -> PathBuf {
        comp_dir.join(FILE_NAME)
    }

    /// The component's component.json, if it has one; an unparsable file, or one whose componentId has no scope,
    /// is an error (legacy refuses to load the component).
    pub fn load(comp_dir: &Path) -> Result<Option<Self>> {
        let path = Self::path(comp_dir);
        let Ok(src) = std::fs::read_to_string(&path) else {
            return Ok(None);
        };
        let parsed: Value = serde_json::from_str(&src).map_err(|e| {
            anyhow!(
                "failed parsing component.json file at {}. original error: {e}",
                comp_dir.display()
            )
        })?;
        if parsed["componentId"]["scope"]
            .as_str()
            .is_none_or(str::is_empty)
        {
            bail!("component.json file at {} is invalid, it must contain 'scope' property in the componentId", comp_dir.display());
        }
        Ok(Some(Self {
            component_id: parsed["componentId"].clone(),
            propagate: !crate::version_builder::js_falsy(&parsed["propagate"]),
            default_scope: parsed["defaultScope"].as_str().map(String::from),
            extensions: parsed["extensions"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
        }))
    }

    /// legacy toJson: componentId, propagate, defaultScope (when set), extensions
    pub fn to_json(&self) -> Value {
        let mut o = Map::new();
        o.insert("componentId".into(), self.component_id.clone());
        o.insert("propagate".into(), self.propagate.into());
        if let Some(s) = &self.default_scope {
            o.insert("defaultScope".into(), s.clone().into());
        }
        o.insert("extensions".into(), Value::Object(self.extensions.clone()));
        Value::Object(o)
    }

    /// Writes the file; an existing one is replaced only with `override_` (legacy AlreadyExistsError).
    pub fn write(&self, comp_dir: &Path, override_: bool) -> Result<PathBuf> {
        let path = Self::path(comp_dir);
        if path.exists() && !override_ {
            bail!(
                "config file at {} already exists. use override in case you want to override it",
                path.display()
            );
        }
        std::fs::write(
            &path,
            format!("{}\n", serde_json::to_string_pretty(&self.to_json())?),
        )?;
        Ok(path)
    }

    /// The key of an aspect's entry (legacy AspectList.get): the id as written, or a versionless id matching an
    /// entry of any version.
    fn key_of(&self, aspect: &str) -> Option<String> {
        self.extensions
            .keys()
            .find(|k| *k == aspect || bare_id(k) == aspect)
            .cloned()
    }

    pub fn get(&self, aspect: &str) -> Option<&Value> {
        self.key_of(aspect).and_then(|k| self.extensions.get(&k))
    }

    /// legacy addAspect: sets the aspect's config (merged into the existing one with `merge`, lodash-merge style)
    pub fn set_aspect(&mut self, aspect: &str, config: Value, merge: bool) {
        match self.key_of(aspect) {
            Some(k) => {
                let existing = self.extensions.get_mut(&k).expect("key exists");
                if merge && config.is_object() && existing.is_object() {
                    deep_merge(existing, config);
                } else {
                    *existing = config;
                }
            }
            None => {
                self.extensions.insert(aspect.to_string(), config);
            }
        }
    }

    /// legacy removeAspect: drops the aspect's entry, or (when it has none and `mark_removed`) records it as
    /// removed (`"-"`); false when nothing changed.
    pub fn remove_aspect(&mut self, aspect: &str, mark_removed: bool) -> bool {
        match self.key_of(aspect) {
            Some(k) => {
                self.extensions.shift_remove(&k);
                true
            }
            None if mark_removed => {
                self.extensions.insert(aspect.to_string(), "-".into());
                true
            }
            None => false,
        }
    }
}

/// An aspect id without its `@version` (a scoped package's leading `@` isn't one).
pub fn bare_id(id: &str) -> &str {
    match id.rfind('@') {
        Some(i) if i > 0 => &id[..i],
        _ => id,
    }
}

/// lodash merge(target, src) for JSON objects: nested objects merge, everything else is replaced.
pub fn deep_merge(target: &mut Value, src: Value) {
    match (target, src) {
        (Value::Object(t), Value::Object(s)) => {
            for (k, v) in s {
                match t.get_mut(&k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        deep_merge(existing, v)
                    }
                    _ => {
                        t.insert(k, v);
                    }
                }
            }
        }
        (t, s) => *t = s,
    }
}

/// Where a component's specific config is written (legacy addSpecificComponentConfig): its component.json when it
/// has one, else its .bitmap entry. Returns whether anything changed; the caller writes .bitmap when the entry did.
pub fn set_component_config(
    root: &Path,
    entry: &mut BitMapEntry,
    aspect: &str,
    config: Value,
    merge: bool,
) -> Result<bool> {
    let dir = root.join(entry.root_dir());
    if let Some(mut cj) = ComponentJson::load(&dir)? {
        let before = cj.extensions.clone();
        cj.set_aspect(aspect, config, merge);
        if cj.extensions == before {
            return Ok(false);
        }
        cj.write(&dir, true)?;
        return Ok(true);
    }
    let Some(obj) = entry.value.as_object_mut() else {
        return Ok(false);
    };
    let cfg = obj.entry("config").or_insert_with(|| json!({}));
    let Some(cfg) = cfg.as_object_mut() else {
        return Ok(false);
    };
    // (legacy BitMap.addComponentConfig: keyed by the id exactly as given)
    let before = cfg.get(aspect).cloned();
    match cfg.get_mut(aspect) {
        Some(existing) if merge && existing.is_object() && config.is_object() => {
            deep_merge(existing, config)
        }
        _ => {
            cfg.insert(aspect.to_string(), config);
        }
    }
    Ok(cfg.get(aspect) != before.as_ref())
}

/// legacy removeSpecificComponentConfig: drops the aspect's config from the component's component.json (when it has
/// one) or .bitmap entry; when it isn't there and `mark_removed`, records it as removed (`"-"`). Whether anything
/// changed; the caller writes .bitmap.
pub fn remove_component_config(
    root: &Path,
    entry: &mut BitMapEntry,
    aspect: &str,
    mark_removed: bool,
) -> Result<bool> {
    let dir = root.join(entry.root_dir());
    if let Some(mut cj) = ComponentJson::load(&dir)? {
        let removed = cj.remove_aspect(aspect, mark_removed);
        if removed {
            cj.write(&dir, true)?;
        }
        return Ok(removed);
    }
    let Some(obj) = entry.value.as_object_mut() else {
        return Ok(false);
    };
    let has = obj
        .get("config")
        .and_then(|c| c.get(aspect))
        .is_some_and(|c| !crate::version_builder::js_falsy(c));
    if has {
        let cfg = obj
            .get_mut("config")
            .and_then(|c| c.as_object_mut())
            .expect("config object");
        cfg.shift_remove(aspect);
        // no empty `config: {}` left behind
        if cfg.is_empty() {
            obj.shift_remove("config");
        }
        return Ok(true);
    }
    if !mark_removed {
        return Ok(false);
    }
    let cfg = obj.entry("config").or_insert_with(|| json!({}));
    if let Some(cfg) = cfg.as_object_mut() {
        cfg.insert(aspect.to_string(), "-".into());
    }
    Ok(true)
}

/// Whether the component has a component.json (so its config edits go there, not to .bitmap).
pub fn exists(root: &Path, entry: &BitMapEntry) -> bool {
    ComponentJson::path(&root.join(entry.root_dir())).is_file()
}
