//! An env's current dependency policy, without running the env.
//! Mirrors EnvPolicy.fromConfigObject (scopes/dependencies/dependency-resolver/policy/env-policy/env-policy.ts):
//! - for components using the env: legacy maps (dependencies/devDependencies/peerDependencies) are force:true;
//!   `peers` (at `supportedRange`) → peer, `dev`/`runtime` entries → their lifecycle, force from the entry.
//! - for the env component itself ("env-own"): `peers` (at `version`) → runtime, force:true.
//! Sources, in order: a workspace env component's env.jsonc, an installed env package's env.jsonc,
//! Bit's core envs (embedded below).

use crate::platform::Canonical;
use std::path::Path;

use serde_json::Value;

use crate::workspace::jsonc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyEntry {
    pub name: String,
    pub version: String,
    pub lifecycle: String,
    pub force: bool,
    pub source: String,
    /// `optional` as recorded (None when the entry doesn't carry it)
    pub optional: Option<bool>,
    /// the recorded `value` object (`{version, resolveFromEnv}` or `{version, workspaceSingleton, override}`)
    pub value: Option<serde_json::Value>,
    /// env.jsonc `hidden` (recorded only when set)
    pub hidden: Option<bool>,
    /// recorded with `force` before `hidden`: an entry of an object-form policy (an env's legacy
    /// dependencies/devDependencies/peerDependencies maps: VariantPolicy.fromConfigObject's options are
    /// `{ source, force, hidden }`), where env.jsonc's arrays give `{ source, hidden, force }`
    pub force_first: bool,
}

impl PolicyEntry {
    pub(crate) fn new(
        name: &str,
        version: &str,
        lifecycle: &str,
        force: bool,
        source: &str,
    ) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            lifecycle: lifecycle.into(),
            force,
            source: source.into(),
            optional: None,
            value: None,
            hidden: None,
            force_first: false,
        }
    }

    /// The entry as the dependency-resolver records it in a Version's `policy` data.
    pub fn to_recorded(&self) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        m.insert("source".into(), self.source.clone().into());
        if self.force_first {
            m.insert("force".into(), self.force.into());
        }
        if let Some(h) = self.hidden {
            m.insert("hidden".into(), h.into());
        }
        m.insert("force".into(), self.force.into());
        if let Some(o) = self.optional {
            m.insert("optional".into(), o.into());
        }
        m.insert("dependencyId".into(), self.name.clone().into());
        m.insert(
            "value".into(),
            self.value.clone().unwrap_or_else(
                || serde_json::json!({ "version": self.version, "resolveFromEnv": false }),
            ),
        );
        m.insert("lifecycleType".into(), self.lifecycle.clone().into());
        serde_json::Value::Object(m)
    }
}

/// `value` for an env.jsonc entry: peers carrying `workspaceSingleton`/`override` keep them, others are
/// `{version, resolveFromEnv: false}` (entriesFromKey in env-policy.ts).
fn entry_value(e: &Value, version: &str) -> Value {
    if e.get("workspaceSingleton").is_some() || e.get("override").is_some() {
        let mut m = serde_json::Map::new();
        m.insert("version".into(), version.into());
        if let Some(w) = e.get("workspaceSingleton") {
            m.insert("workspaceSingleton".into(), w.clone());
        }
        if let Some(o) = e.get("override") {
            m.insert("override".into(), o.clone());
        }
        Value::Object(m)
    } else {
        serde_json::json!({ "version": version, "resolveFromEnv": false })
    }
}

/// Parse an env.jsonc file's text.
pub fn parse_env_jsonc(src: &str) -> Option<Value> {
    jsonc::parse(src).ok()
}

/// Policy applied to components that use the env.
pub fn component_policy(config: &Value) -> Vec<PolicyEntry> {
    let mut legacy = Vec::new();
    for (key, lifecycle) in [
        ("dependencies", "runtime"),
        ("devDependencies", "dev"),
        ("peerDependencies", "peer"),
    ] {
        for (name, ver) in config[key].as_object().into_iter().flatten() {
            let mut p = PolicyEntry::new(
                name,
                ver.as_str().unwrap_or_default(),
                lifecycle,
                true,
                "env",
            );
            p.hidden = Some(false);
            p.force_first = true;
            legacy.push(p);
        }
    }
    let mut newer = Vec::new();
    for e in config["peers"].as_array().into_iter().flatten() {
        if let (Some(name), Some(range)) = (e["name"].as_str(), e["supportedRange"].as_str()) {
            let mut p = PolicyEntry::new(
                name,
                range,
                "peer",
                e["force"].as_bool().unwrap_or(false),
                "env",
            );
            p.optional = Some(e["optional"].as_bool().unwrap_or(false));
            p.value = Some(entry_value(e, range));
            newer.push(p);
        }
    }
    for (key, lifecycle) in [("dev", "dev"), ("runtime", "runtime")] {
        for e in config[key].as_array().into_iter().flatten() {
            if let (Some(name), Some(ver)) = (e["name"].as_str(), e["version"].as_str()) {
                let mut p = PolicyEntry::new(
                    name,
                    ver,
                    lifecycle,
                    e["force"].as_bool().unwrap_or(false),
                    "env",
                );
                p.optional = Some(e["optional"].as_bool().unwrap_or(false));
                p.hidden = e["hidden"].as_bool();
                p.value = Some(entry_value(e, ver));
                newer.push(p);
            }
        }
    }
    // the same package twice in one list (an env.jsonc listing @types/node twice): the first counts
    let mut seen = std::collections::HashSet::new();
    newer.retain(|e| seen.insert((e.name.clone(), e.lifecycle.clone())));
    // mergePolices([legacy, new]): a later entry replaces an earlier one with the same name + lifecycle
    let mut out: Vec<PolicyEntry> = Vec::new();
    for e in legacy.into_iter().chain(newer) {
        out.retain(|x| !(x.name == e.name && x.lifecycle == e.lifecycle));
        out.push(e);
    }
    out
}

/// Policy the env component applies to itself (`selfPolicy`, source "env-own"), in env.jsonc order; a peer listed
/// twice counts once, where it's first (VariantPolicy's constructor: uniqEntries).
pub fn self_policy(config: &Value) -> Vec<PolicyEntry> {
    let mut out: Vec<PolicyEntry> = Vec::new();
    for e in config["peers"].as_array().into_iter().flatten() {
        if let (Some(name), Some(ver)) = (e["name"].as_str(), e["version"].as_str()) {
            if out.iter().any(|p| p.name == name) {
                continue;
            }
            let mut p = PolicyEntry::new(name, ver, "runtime", true, "env-own");
            p.optional = Some(e["optional"].as_bool().unwrap_or(false));
            p.value = Some(entry_value(e, ver));
            out.push(p);
        }
    }
    out
}

/// The env's own peers as its merged policy records them: mergeVariantPolicies → VariantPolicy.mergePolices
/// concatenates the policies and reverses them (the strongest first), so in reverse env.jsonc order.
pub fn recorded_self_policy(own: &[PolicyEntry]) -> Vec<PolicyEntry> {
    own.iter().rev().cloned().collect()
}

/// The `policy` object of an env.jsonc at `dir`, if any (with what it `extends`).
pub fn env_jsonc_policy(dir: &Path) -> Option<Value> {
    Some(resolved_env_jsonc(dir)?["policy"].clone())
}

/// The version `dir`'s package.json pins `pkg` to (dependencies, then peer and dev dependencies): an exact version only.
pub fn pinned_dependency(dir: &Path, pkg: &str) -> Option<String> {
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(dir.join("package.json")).ok()?).ok()?;
    ["dependencies", "peerDependencies", "devDependencies"]
        .iter()
        .find_map(|k| manifest[*k][pkg].as_str())
        .map(|v| v.trim_start_matches('=').trim().to_string())
        .filter(|v| crate::semver::Semver::parse(v).is_some())
}

/// Dev patterns declared in an env.jsonc (`patterns: { name: [globs] }`, with what it `extends`), flattened.
pub fn env_jsonc_patterns(dir: &Path) -> Option<Vec<String>> {
    let v = resolved_env_jsonc(dir)?;
    let pats = v["patterns"].as_object()?;
    Some(
        pats.values()
            .flat_map(|p| p.as_array().cloned().unwrap_or_default())
            .filter_map(|p| p.as_str().map(String::from))
            .collect(),
    )
}

/// Dev patterns declared in an env.jsonc (with what it `extends`), by name as it declares them.
pub fn env_jsonc_named_patterns(dir: &Path) -> Option<serde_json::Map<String, Value>> {
    resolved_env_jsonc(dir)?["patterns"]
        .as_object()
        .filter(|p| !p.is_empty())
        .cloned()
}

/// The env.jsonc at `dir`, merged with the env it `extends` (recursively), like legacy's
/// recursivelyMergeWithParentManifest. The parent is the package installed for the extending env; a core
/// env parent adds nothing.
pub fn resolved_env_jsonc(dir: &Path) -> Option<Value> {
    resolved_env_jsonc_with(dir, &|from: &Path, pkg: &str| package_dir_from(from, pkg))
}

/// [`resolved_env_jsonc`] of an env package that isn't installed (in the package store, before an install): a parent it
/// `extends` found by `resolve` (the env package's directory, the parent's package name), where node_modules has none.
pub fn resolved_env_jsonc_with(
    dir: &Path,
    resolve: &dyn Fn(&Path, &str) -> Option<std::path::PathBuf>,
) -> Option<Value> {
    resolved_env_jsonc_full(dir, resolve).map(|(v, _)| v)
}

/// [`resolved_env_jsonc`] of a workspace env's own directory, and whether every env it `extends` was found (false: a
/// parent env not installed yet - its peers come once it is).
pub fn workspace_env_jsonc(dir: &Path) -> Option<(Value, bool)> {
    resolved_env_jsonc_full(dir, &|from: &Path, pkg: &str| package_dir_from(from, pkg))
}

fn resolved_env_jsonc_full(
    dir: &Path,
    resolve: &dyn Fn(&Path, &str) -> Option<std::path::PathBuf>,
) -> Option<(Value, bool)> {
    let src = std::fs::read_to_string(dir.join("env.jsonc")).ok()?;
    let mut v = parse_env_jsonc(&src)?;
    let mut from = dir.canonical().unwrap_or_else(|_| dir.to_path_buf());
    for _ in 0..8 {
        let Some(parent_ref) = v["extends"].as_str().map(String::from) else {
            break;
        };
        let parent = if is_core_env(&parent_ref) {
            Some((serde_json::json!({}), from.clone()))
        } else {
            let pkg = if parent_ref.starts_with('@') {
                parent_ref.split('@').take(2).collect::<Vec<_>>().join("@")
            } else {
                crate::deps::detect::component_package_name(
                    &crate::models::ComponentId::parse_scoped(&parent_ref).0,
                )
            };
            resolve(&from, &pkg).and_then(|d| {
                let src = std::fs::read_to_string(d.join("env.jsonc")).ok()?;
                Some((parse_env_jsonc(&src)?, d))
            })
        };
        let Some((parent, parent_dir)) = parent else {
            return Some((v, false));
        };
        v = merge_env_jsonc(&parent, &v);
        from = parent_dir;
    }
    Some((v, true))
}

/// mergeEnvManifestPolicy + mergeEnvManifestPatterns: per `peers`/`dev`/`runtime`, the parent's entries the
/// child doesn't name, then the child's, without `-` removals; patterns by name, the child's winning. The
/// parent's own `extends` carries on.
fn merge_env_jsonc(parent: &Value, child: &Value) -> Value {
    let mut policy = serde_json::Map::new();
    for key in ["peers", "dev", "runtime"] {
        let child_entries: Vec<Value> =
            child["policy"][key].as_array().cloned().unwrap_or_default();
        let mut entries: Vec<Value> = parent["policy"][key]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|e| !child_entries.iter().any(|c| c["name"] == e["name"]))
            .collect();
        entries.extend(child_entries);
        entries.retain(|e| e["version"] != "-");
        policy.insert(key.into(), Value::Array(entries));
    }
    let mut patterns = parent["patterns"].as_object().cloned().unwrap_or_default();
    for (k, p) in child["patterns"].as_object().into_iter().flatten() {
        patterns.insert(k.clone(), p.clone());
    }
    let mut out = serde_json::json!({ "policy": policy, "patterns": patterns });
    if let Some(e) = parent.get("extends") {
        out["extends"] = e.clone();
    }
    out
}

/// `node_modules/<pkg>` from `dir` upwards (pnpm keeps a package's dependencies next to it).
fn package_dir_from(dir: &Path, pkg: &str) -> Option<std::path::PathBuf> {
    let mut d = Some(dir);
    while let Some(cur) = d {
        let p = cur.join("node_modules").join(pkg);
        if p.join("package.json").is_file() {
            return Some(p.canonical().unwrap_or(p));
        }
        d = cur.parent();
    }
    None
}

/// `EnvsMain.getCoreEnvsIds()`: envs that ship with Bit and are never installed as packages.
pub const CORE_ENVS: &[&str] = &[
    "teambit.harmony/aspect",
    "teambit.react/react",
    "teambit.harmony/node",
    "teambit.react/react-native",
    "teambit.html/html",
    "teambit.mdx/mdx",
    "teambit.envs/env",
    "teambit.mdx/readme",
    "teambit.harmony/bit-custom-aspect",
    "teambit.harmony/empty-env",
];

pub fn is_core_env(id: &str) -> bool {
    let bare = id.split('@').next().unwrap_or(id);
    CORE_ENVS.contains(&bare) || is_bitx_env(bare)
}

/// The scope of the envs built into bitx (Python, Java, Rust): `cocycles.envs/<lang>`. Recorded on every version of
/// such a component, so permanent: one constant. Not on Bit Cloud yet - `bitx export` refuses their components until
/// it is (see `export::bitx_env_guard`).
pub const BITX_ENVS_SCOPE: &str = "cocycles.envs";

/// Whether `id` is one of bitx's built-in envs (`cocycles.envs/python`): built in, never loaded as a package.
pub fn is_bitx_env(id: &str) -> bool {
    id.split('@')
        .next()
        .unwrap_or(id)
        .strip_prefix(BITX_ENVS_SCOPE)
        .is_some_and(|r| r.starts_with('/'))
}

/// Core envs' `getDependencies()`, from the Bit source this release mirrors.
pub fn core_env_policy(env_id: &str) -> Option<Value> {
    let react = serde_json::json!({
        "dependencies": { "react": "-", "react-dom": "-", "core-js": "^3.0.0" },
        "devDependencies": {
            "react": "-", "react-dom": "-", "@types/mocha": "-", "@types/node": "12.20.4",
            "@types/react": "^19.0.0", "@types/react-dom": "^19.0.0", "@types/jest": "^26.0.0",
            "@babel/runtime": "7.20.0", "@types/testing-library__jest-dom": "5.9.5"
        },
        "peerDependencies": { "react": "^17.0.0 || ^18.0.0 || ^19.0.0", "react-dom": "^17.0.0 || ^18.0.0 || ^19.0.0" }
    });
    Some(match env_id {
        // scopes/harmony/aspect/aspect.env.ts; teambit.envs/env composes the aspect env
        "teambit.harmony/aspect" | "teambit.envs/env" => serde_json::json!({
            "dependencies": { "react": "-", "react-dom": "-", "core-js": "^3.0.0", "@babel/runtime": "7.20.0" },
            "devDependencies": {
                "react": "-", "react-dom": "-", "@types/mocha": "-", "@types/node": "12.20.4",
                "@types/react": "^19.0.0", "@types/react-dom": "^19.0.0", "@types/jest": "^26.0.0",
                "@types/testing-library__jest-dom": "5.9.5"
            },
            "peerDependencies": { "react": "^17.0.0 || ^18.0.0 || ^19.0.0", "react-dom": "^17.0.0 || ^18.0.0 || ^19.0.0" }
        }),
        // scopes/react/react/react.env.ts
        "teambit.react/react" => react,
        // scopes/mdx/mdx/mdx.env.ts: react's policy + mdx runtime deps
        "teambit.mdx/mdx" => {
            let mut v = react;
            v["dependencies"]["@teambit/mdx.ui.mdx-scope-context"] = "1.0.0".into();
            v["dependencies"]["@mdx-js/react"] = "^3.1.1".into();
            v
        }
        // scopes/harmony/node/node.env.ts
        "teambit.harmony/node" => serde_json::json!({
            "devDependencies": { "@types/jest": "26.0.20", "@types/node": "22.10.5" },
            "peers": [
                { "name": "react", "version": "^19.0.0", "supportedRange": "^17.0.0 || ^18.0.0 || ^19.0.0" },
                { "name": "react-dom", "version": "^19.0.0", "supportedRange": "^17.0.0 || ^18.0.0 || ^19.0.0" }
            ]
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_jsonc_rules() {
        let cfg = serde_json::json!({
            "peers": [{ "name": "react", "version": "~19.2.0", "supportedRange": "^18.3.0 || ^19.2.0" }],
            "dev": [{ "name": "@types/x", "version": "1.0.0" }],
            "devDependencies": { "@types/node": "20" }
        });
        let key = |p: &PolicyEntry| {
            (
                p.name.clone(),
                p.version.clone(),
                p.lifecycle.clone(),
                p.force,
                p.source.clone(),
            )
        };
        let users: Vec<_> = component_policy(&cfg).iter().map(key).collect();
        assert!(users.contains(&key(&PolicyEntry::new(
            "react",
            "^18.3.0 || ^19.2.0",
            "peer",
            false,
            "env"
        ))));
        assert!(users.contains(&key(&PolicyEntry::new(
            "@types/x", "1.0.0", "dev", false, "env"
        ))));
        assert!(users.contains(&key(&PolicyEntry::new(
            "@types/node",
            "20",
            "dev",
            true,
            "env"
        ))));
        let own: Vec<_> = self_policy(&cfg).iter().map(key).collect();
        assert_eq!(
            own,
            vec![key(&PolicyEntry::new(
                "react", "~19.2.0", "runtime", true, "env-own"
            ))]
        );
    }

    /// A policy entry's keys as legacy creates them: an env's object-form maps give `{ source, force, hidden }`,
    /// env.jsonc's arrays `{ source, hidden, force }`.
    #[test]
    fn policy_entry_keys_follow_how_the_entry_was_made() {
        let cfg = serde_json::json!({ "dependencies": { "react": "-" }, "runtime": [{ "name": "lodash", "version": "4.17.21", "hidden": true }] });
        let keys = |p: &PolicyEntry| {
            p.to_recorded()
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        };
        let policy = component_policy(&cfg);
        assert_eq!(
            keys(&policy[0]),
            [
                "source",
                "force",
                "hidden",
                "dependencyId",
                "value",
                "lifecycleType"
            ]
        );
        assert_eq!(
            keys(&policy[1]),
            [
                "source",
                "hidden",
                "force",
                "optional",
                "dependencyId",
                "value",
                "lifecycleType"
            ]
        );
    }

    /// An env's own peers: a peer listed twice counts where it's first (VariantPolicy's uniqEntries), and its merged
    /// policy records them in reverse env.jsonc order (mergePolices reverses), the duplicate not moved.
    #[test]
    fn env_own_peers_are_recorded_in_reverse_env_jsonc_order() {
        let cfg = serde_json::json!({ "peers": [
            { "name": "react", "version": "19.0.0", "supportedRange": "^19.0.0" },
            { "name": "react-dom", "version": "19.0.0", "supportedRange": "^19.0.0" },
            { "name": "vite", "version": "^5.3.5", "supportedRange": "^5.3.5" },
            { "name": "react-dom", "version": "19.0.0", "supportedRange": "^19.0.0" },
            { "name": "graphql", "version": "^16.8.1", "supportedRange": "^16.8.1" },
        ] });
        let own = self_policy(&cfg);
        let names = |v: &[PolicyEntry]| v.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&own), ["react", "react-dom", "vite", "graphql"]);
        assert_eq!(
            names(&recorded_self_policy(&own)),
            ["graphql", "vite", "react-dom", "react"]
        );
    }
}
