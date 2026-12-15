//! How a package's name relates to its component id on Bit Cloud, and where a package Bit Cloud doesn't serve is
//! published.
//!
//! Bit Cloud's npm registry derives a component id from a package name (cloud-registry `resolvePublishComponentId`,
//! the same mapping for publish and install): `@owner/scope.a.b` → `owner.scope/a/b`, `@owner/name` →
//! `owner.general/name` (the org's default publish scope). bitx uses the same mapping when the workspace doesn't name
//! a scope, so `npm publish` to Bit Cloud and `bitx export` give a package the same id. A package whose name doesn't
//! map back to its own id (a "custom name", e.g. `@slice/oven` in org `cocycles`) is still hosted on Bit Cloud as a
//! component, but its package is published by its build to its own registry; bitx records that registry on the
//! version so Bit Cloud can show the real install command.

use std::path::Path;

use serde_json::{json, Value};

use crate::models::ComponentId;

/// The defaultScope `bitx init` writes when none is given: a placeholder, not a choice - a workspace with it maps
/// package names the way Bit Cloud's registry does.
pub const IMPLICIT_DEFAULT_SCOPE: &str = "my-scope";
/// The scope Bit Cloud's registry puts `@owner/name` packages in (`defaultPublishScope`).
pub const DEFAULT_PUBLISH_SCOPE: &str = "general";
/// npm's public registry, as recorded (not a test stand-in's URL: the record says where the package goes for real).
pub const NPMJS: &str = "https://registry.npmjs.org/";
/// The pkg aspect's data key holding a custom-named package's name and registry. Legacy has no such key: its
/// `packageJson.name` / `publishConfig` config says what to publish, not where Bit Cloud should send installers when
/// the registry comes from an .npmrc.
pub const CUSTOM_PACKAGE_KEY: &str = "customPackage";

/// The workspace's defaultScope when the user set one: absent, empty and `bitx init`'s placeholder don't count.
pub fn explicit_default_scope(ws_config: Option<&Value>) -> Option<&str> {
    ws_config?["teambit.workspace/workspace"]["defaultScope"]
        .as_str()
        .filter(|s| !s.is_empty() && *s != IMPLICIT_DEFAULT_SCOPE)
}

/// a part of a package name a component id can hold as is
fn chunk(c: &str) -> bool {
    !c.is_empty()
        && c.chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_')
}

/// Bit Cloud's registry mapping (`resolvePublishComponentId`): `@owner/scope.a.b` → (`owner.scope`, `a/b`),
/// `@owner/name` → (`owner.general`, `name`). None for unscoped names and names a component id can't hold.
pub fn bit_cloud_id(pkg: &str) -> Option<(String, String)> {
    let (owner, rest) = pkg.strip_prefix('@')?.split_once('/')?;
    if !chunk(owner) || !rest.split('.').all(chunk) {
        return None;
    }
    Some(match rest.split_once('.') {
        Some((scope, name)) => (format!("{owner}.{scope}"), name.replace('.', "/")),
        None => (format!("{owner}.{DEFAULT_PUBLISH_SCOPE}"), rest.to_string()),
    })
}

/// A unit whose package name Bit Cloud's registry doesn't map to the unit's id: its package goes to `registry`.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomPackage {
    pub name: String,
    pub registry: String,
    /// the unit's Bit Cloud owner (its scope's first part)
    pub owner: String,
    /// why Bit Cloud doesn't serve it, in words
    pub reason: String,
}

impl CustomPackage {
    /// `published to npmjs.com · not served by Bit Cloud: its npm scope isn't the owner acme`
    pub fn note(&self) -> String {
        format!(
            "published to {} · not served by Bit Cloud: {}",
            registry_label(&self.registry),
            self.reason
        )
    }

    /// what the version records (the pkg aspect's data, `CUSTOM_PACKAGE_KEY`)
    pub fn to_json(&self) -> Value {
        json!({ "name": self.name, "registry": self.registry })
    }
}

/// Whether `package` is a custom name for `id`, and where it's published: None when Bit Cloud serves it (its
/// mapping gives back the id), and for ids outside Bit Cloud (a scope without an owner). `publish_config` is the
/// package's `publishConfig` as recorded (the pkg config's `packageJson.publishConfig`), else its package.json's in
/// `unit_dir` is read.
pub fn custom_package(
    ws_root: &Path,
    unit_dir: &str,
    id: &ComponentId,
    package: &str,
    publish_config: Option<&Value>,
) -> Option<CustomPackage> {
    let (owner, _) = id.scope.split_once('.')?;
    // a package that isn't published (`"private": true` - an app, a test fixture) goes to no registry: nothing to
    // say about where it's served, and nothing recorded for a publish task to act on
    let pj = std::fs::read(ws_root.join(unit_dir).join("package.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    if pj
        .as_ref()
        .is_some_and(|pj| !crate::workspace::manifest::publishes(pj))
    {
        return None;
    }
    let mapped = bit_cloud_id(package);
    if mapped
        .as_ref()
        .is_some_and(|(s, n)| *s == id.scope && *n == id.name)
    {
        return None;
    }
    let npm_scope = package
        .strip_prefix('@')
        .and_then(|p| p.split_once('/'))
        .map(|(s, _)| s);
    let reason = match (npm_scope, &mapped) {
        (None, _) => format!("it has no npm scope (Bit Cloud serves @{owner}/… names)"),
        (Some(s), _) if s != owner => format!("its npm scope isn't the owner {owner}"),
        (Some(_), Some((s, n))) => format!("its name stands for {s}/{n}"),
        (Some(_), None) => {
            "its name isn't one Bit Cloud's registry maps to a component".to_string()
        }
    };
    Some(CustomPackage {
        name: package.to_string(),
        registry: target_registry(ws_root, unit_dir, package, publish_config),
        owner: owner.to_string(),
        reason,
    })
}

/// At snap/tag, on a new Version's pkg aspect entry (`{ name, config, data }`): a custom-named package's name and
/// registry in its data (`CUSTOM_PACKAGE_KEY`), recomputed each version (a stale one from the parent dropped). The
/// package name is the pkg config's `packageJson.name` - a component without one has Bit's own name, which Bit Cloud
/// serves. The config itself (`packageJson.name`, `packageJson.publishConfig`) is legacy's and stays as configured: it
/// is what the build's publish task reads.
pub fn record(pkg_ext: &mut Value, ws_root: &Path, unit_dir: &str, id: &ComponentId) {
    let custom =
        crate::deps::detect::configured_package_name(id, &pkg_ext["config"]).and_then(|name| {
            custom_package(
                ws_root,
                unit_dir,
                id,
                &name,
                Some(&pkg_ext["config"]["packageJson"]["publishConfig"]),
            )
        });
    match custom {
        Some(c) => pkg_ext["data"][CUSTOM_PACKAGE_KEY] = c.to_json(),
        None => {
            if let Some(d) = pkg_ext["data"].as_object_mut() {
                d.shift_remove(CUSTOM_PACKAGE_KEY);
            }
        }
    }
}

/// The custom-named units among `entries`, by the package names the workspace configures (`packageJson.name` in the
/// pkg config; in manifest mode the package.json `name`) - what `status` and `export` mention.
pub fn custom_packages(
    ws_root: &Path,
    entries: &[crate::workspace::BitMapEntry],
) -> Vec<(ComponentId, CustomPackage)> {
    entries
        .iter()
        .filter(|e| !e.is_workspace_root())
        .filter_map(|e| {
            let id = e.id();
            let name = crate::deps::detect::component_package_name(&id);
            // Bit's own name for the id: nothing configured, nothing to say
            if name == crate::deps::detect::default_package_name(&id) {
                return None;
            }
            let pc = e.config().and_then(|c| {
                c.iter()
                    .find(|(k, _)| k.split('@').next() == Some("teambit.pkg/pkg"))
                    .map(|(_, v)| v["packageJson"]["publishConfig"].clone())
            });
            custom_package(ws_root, e.root_dir(), &id, &name, pc.as_ref()).map(|c| (id, c))
        })
        .collect()
}

/// A package going into a scope bit.cloud creates: what its generated display name, description and icon come from.
#[derive(Debug, Clone, PartialEq)]
pub struct PackageHint {
    pub package_name: String,
    pub description: Option<String>,
    pub keywords: Vec<String>,
}

impl PackageHint {
    /// as provisionScope's `ProvisionScopePackageInput`
    pub fn to_json(&self) -> Value {
        let mut v = json!({ "packageName": self.package_name });
        if let Some(d) = &self.description {
            v["description"] = json!(d);
        }
        if !self.keywords.is_empty() {
            v["keywords"] = json!(self.keywords);
        }
        v
    }
}

/// The packages of `entries` that `wanted` takes, by their scope: each one's package name, and its package.json's
/// description and keywords when it has them.
pub fn package_hints(
    ws_root: &Path,
    entries: &[crate::workspace::BitMapEntry],
    wanted: impl Fn(&ComponentId) -> bool,
) -> std::collections::BTreeMap<String, Vec<PackageHint>> {
    let mut out: std::collections::BTreeMap<String, Vec<PackageHint>> = Default::default();
    for e in entries.iter().filter(|e| !e.is_workspace_root()) {
        let id = e.id();
        if !wanted(&id) {
            continue;
        }
        let pj: Value = std::fs::read_to_string(ws_root.join(e.root_dir()).join("package.json"))
            .ok()
            .and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok())
            .unwrap_or(Value::Null);
        let description = pj["description"]
            .as_str()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(String::from);
        let keywords = pj["keywords"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|k| k.as_str())
            .map(String::from)
            .collect();
        out.entry(id.scope.clone()).or_default().push(PackageHint {
            package_name: crate::deps::detect::component_package_name(&id),
            description,
            keywords,
        });
    }
    out
}

/// Where `npm publish` sends the package, by npm's precedence: its `publishConfig.registry`, else the .npmrc
/// registry for its npm scope (the workspace's .npmrc over the user's), else the .npmrc default registry, else npmjs.
/// Only read: nothing here writes an .npmrc.
pub fn target_registry(
    ws_root: &Path,
    unit_dir: &str,
    package: &str,
    publish_config: Option<&Value>,
) -> String {
    let from_manifest = || -> Option<Value> {
        let src = std::fs::read_to_string(ws_root.join(unit_dir).join("package.json")).ok()?;
        serde_json::from_str::<Value>(src.trim_start_matches('\u{feff}'))
            .ok()
            .map(|pj| pj["publishConfig"].clone())
    };
    let pc = publish_config
        .cloned()
        .filter(|v| v.is_object())
        .or_else(from_manifest)
        .unwrap_or(Value::Null);
    if let Some(r) = pc["registry"].as_str().filter(|r| !r.trim().is_empty()) {
        return with_slash(r.trim());
    }
    // npm's configuration, every source npm reads (the environment, the project's .npmrc, the user's, the global one)
    registry_from(
        &crate::install::npm_config::NpmConfig::load(ws_root),
        package,
    )
}

/// The registry npm's configuration gives `package`: its scope's, else the default one, else npmjs.
fn registry_from(cfg: &crate::install::npm_config::NpmConfig, package: &str) -> String {
    let scope = package
        .strip_prefix('@')
        .and_then(|p| p.split_once('/'))
        .map(|(s, _)| format!("@{s}"));
    scope
        .and_then(|s| cfg.scoped_registries().remove(&s).map(|(r, _)| r))
        .or_else(|| cfg.registry().map(|(r, _)| r))
        .map(|r| with_slash(&r))
        .unwrap_or_else(|| NPMJS.to_string())
}

fn with_slash(r: &str) -> String {
    format!("{}/", r.trim_end_matches('/'))
}

/// A registry URL as people say it: `npmjs.com` for npm's, else its host and path.
pub fn registry_label(url: &str) -> String {
    let bare = url.split("://").nth(1).unwrap_or(url).trim_end_matches('/');
    if bare == "registry.npmjs.org" || bare == "registry.npmjs.com" {
        return "npmjs.com".into();
    }
    bare.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn scratch() -> Scratch {
        let d =
            std::env::temp_dir().join(format!("bitx-pkgname-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        Scratch(d)
    }

    #[test]
    fn bit_cloud_mapping() {
        assert_eq!(
            bit_cloud_id("@acme/billing.ui.button"),
            Some(("acme.billing".into(), "ui/button".into()))
        );
        assert_eq!(
            bit_cloud_id("@acme/button"),
            Some(("acme.general".into(), "button".into()))
        );
        assert_eq!(bit_cloud_id("lodash"), None);
        assert_eq!(bit_cloud_id("@Acme/Button"), None);
        assert_eq!(bit_cloud_id("@acme/"), None);
    }

    #[test]
    fn explicit_default_scope_only_when_set() {
        assert_eq!(explicit_default_scope(None), None);
        assert_eq!(explicit_default_scope(Some(&json!({}))), None);
        assert_eq!(
            explicit_default_scope(Some(
                &json!({ "teambit.workspace/workspace": { "defaultScope": "" } })
            )),
            None
        );
        assert_eq!(
            explicit_default_scope(Some(
                &json!({ "teambit.workspace/workspace": { "defaultScope": "my-scope" } })
            )),
            None
        );
        assert_eq!(
            explicit_default_scope(Some(
                &json!({ "teambit.workspace/workspace": { "defaultScope": "cocycles.slice" } })
            )),
            Some("cocycles.slice")
        );
    }

    #[test]
    fn an_unpublished_package_has_no_registry() {
        let dir = scratch();
        let id = ComponentId::parse_scoped("acme.ui/v4").0;
        std::fs::create_dir_all(dir.path().join("apps/v4")).unwrap();
        // private (an app, a fixture): never published - nothing to say, nothing recorded
        std::fs::write(
            dir.path().join("apps/v4/package.json"),
            r#"{ "name": "v4", "private": true }"#,
        )
        .unwrap();
        assert_eq!(custom_package(dir.path(), "apps/v4", &id, "v4", None), None);
        std::fs::write(
            dir.path().join("apps/v4/package.json"),
            r#"{ "name": "v4" }"#,
        )
        .unwrap();
        assert!(custom_package(dir.path(), "apps/v4", &id, "v4", None).is_some());
    }

    #[test]
    fn custom_names() {
        let dir = scratch();
        let id = |s: &str| ComponentId::parse_scoped(s).0;
        // served: the mapping gives back the id
        assert_eq!(
            custom_package(
                dir.path(),
                "x",
                &id("acme.billing/ui/button"),
                "@acme/billing.ui.button",
                None
            ),
            None
        );
        assert_eq!(
            custom_package(
                dir.path(),
                "x",
                &id("acme.general/button"),
                "@acme/button",
                None
            ),
            None
        );
        // outside Bit Cloud (no owner): nothing to say
        assert_eq!(
            custom_package(dir.path(), "x", &id("my-scope/button"), "@slice/oven", None),
            None
        );
        let c = custom_package(
            dir.path(),
            "x",
            &id("cocycles.slice/oven"),
            "@slice/oven",
            Some(&json!({ "registry": "https://npm.example.com" })),
        )
        .unwrap();
        assert_eq!(c.registry, "https://npm.example.com/");
        assert_eq!(c.note(), "published to npm.example.com · not served by Bit Cloud: its npm scope isn't the owner cocycles");
        let same_owner = custom_package(
            dir.path(),
            "x",
            &id("acme.other/button"),
            "@acme/billing.button",
            Some(&json!({})),
        )
        .unwrap();
        assert_eq!(same_owner.reason, "its name stands for acme.billing/button");
        let unscoped = custom_package(
            dir.path(),
            "x",
            &id("acme.tools/lint"),
            "acme-lint",
            Some(&json!({})),
        )
        .unwrap();
        assert!(unscoped.reason.starts_with("it has no npm scope"));
    }

    #[test]
    fn registry_precedence() {
        let dir = scratch();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(dir.path().join("home")).unwrap();
        std::fs::write(ws.join(".npmrc"), "\n# the team's registry\n@slice:registry=https://npm.slice.dev/\nregistry=https://mirror.example.com\n").unwrap();
        std::fs::write(dir.path().join("home/.npmrc"), "@other:registry=https://other.example.com\nregistry=https://user-default.example.com\n").unwrap();
        let sys = crate::install::npm_config::Inputs {
            env: Vec::new(),
            home: dir.path().join("home"),
            cwd: ws.clone(),
            node: None,
            npm: None,
            windows: false,
            macos: false,
        };
        let cfg = crate::install::npm_config::NpmConfig::from_inputs(&ws, &sys);
        assert_eq!(registry_from(&cfg, "@slice/oven"), "https://npm.slice.dev/");
        assert_eq!(
            registry_from(&cfg, "@other/x"),
            "https://other.example.com/"
        );
        assert_eq!(registry_from(&cfg, "plain"), "https://mirror.example.com/");
        std::fs::remove_file(ws.join(".npmrc")).unwrap();
        let cfg = crate::install::npm_config::NpmConfig::from_inputs(&ws, &sys);
        assert_eq!(
            registry_from(&cfg, "@slice/oven"),
            "https://user-default.example.com/"
        );
        let cfg = crate::install::npm_config::NpmConfig::from_inputs(
            &dir.path().join("none"),
            &crate::install::npm_config::Inputs {
                home: dir.path().join("nohome"),
                ..sys
            },
        );
        assert_eq!(registry_from(&cfg, "@slice/oven"), NPMJS);
        assert_eq!(registry_label(NPMJS), "npmjs.com");
        assert_eq!(
            registry_label("https://npm.pkg.github.com/acme/"),
            "npm.pkg.github.com/acme"
        );
    }

    #[test]
    fn publish_config_from_the_package_json() {
        let dir = scratch();
        std::fs::create_dir_all(dir.path().join("oven")).unwrap();
        std::fs::write(dir.path().join("oven/package.json"), r#"{ "name": "@slice/oven", "publishConfig": { "registry": "https://npm.slice.dev" } }"#).unwrap();
        assert_eq!(
            target_registry(dir.path(), "oven", "@slice/oven", None),
            "https://npm.slice.dev/"
        );
        std::fs::write(
            dir.path().join(".npmrc"),
            "@slice:registry=https://ws.slice.dev\n",
        )
        .unwrap();
        assert_eq!(
            target_registry(dir.path(), "none", "@slice/oven", None),
            "https://ws.slice.dev/"
        );
    }
}
