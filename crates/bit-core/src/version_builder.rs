//! Build a new Version from the filesystem, the way legacy's snap does: every field legacy recomputes is
//! recomputed here (dependencies in detection order, dependency-resolver data, policy, dev files,
//! compositions, docs, env/extension versions); the rest is carried over from the parent version.

use anyhow::Result;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

use crate::deps::core_aspects::{DEP_RESOLVER_ASPECT, DEV_FILES_ASPECT, ENVS_ASPECT};
use crate::fs_version::{dev_globset, from_filesystem, FsIssues, WorkspaceContext};
use crate::models::{ext_id, ComponentId, Version};
use crate::workspace::files::ComponentFile;
use crate::workspace::BitMapEntry;

pub struct Built {
    /// the new Version JSON, without log/parents/origin/hash (the caller sets those)
    pub value: Value,
    pub issues: FsIssues,
}

pub fn build(
    ctx: &WorkspaceContext,
    entry: &BitMapEntry,
    files: &[ComponentFile],
    hashes: &std::collections::BTreeMap<String, String>,
    parent: &Version,
    file_entries: Vec<Value>,
) -> Result<Built> {
    let (fs, issues) = from_filesystem(ctx, entry, files, hashes, parent)?;
    let id = entry.id();
    let mut v = parent.value.clone();
    let obj = v.as_object_mut().unwrap();
    // API docs extracted from files that no longer exist are dropped (re-extracting changed files' docs
    // needs a TypeScript docs extractor — not yet)
    let present: std::collections::HashSet<String> =
        file_entries.iter().filter_map(|f| f["relativePath"].as_str().map(String::from)).collect();
    if let Some(docs) = obj.get_mut("docs").and_then(|d| d.as_array_mut()) {
        docs.retain(|d| d["filePath"].as_str().map_or(true, |p| present.contains(p)));
    }
    obj.insert("files".into(), Value::Array(file_entries));
    obj.insert("mainFile".into(), entry.main_file().into());

    // component dependencies, in detection order, with their package names
    let dep_obj = |d: &crate::fs_version::OrderedComponentDep| {
        let mut idm = Map::new();
        idm.insert("scope".into(), d.id.scope.clone().into());
        idm.insert("name".into(), d.id.name.clone().into());
        if !d.version.is_empty() {
            idm.insert("version".into(), d.version.clone().into());
        }
        json!({ "id": Value::Object(idm), "relativePaths": [], "packageName": d.package_name })
    };
    // component peers (a workspace policy peer) aren't Version dependencies: they live in the
    // dependency-resolver data only
    let runtime: Vec<Value> = issues.ordered.components.iter().filter(|d| !d.dev && d.peer_range.is_none()).map(dep_obj).collect();
    let dev: Vec<Value> = issues.ordered.components.iter().filter(|d| d.dev).map(dep_obj).collect();
    obj.insert("dependencies".into(), Value::Array(runtime));
    obj.insert("devDependencies".into(), Value::Array(dev));

    // package maps in recorded order
    for (key, lifecycle) in [("packageDependencies", "runtime"), ("devPackageDependencies", "dev"), ("peerPackageDependencies", "peer")] {
        let mut m = Map::new();
        for p in issues.ordered.packages.iter().filter(|p| p.lifecycle == lifecycle) {
            m.insert(p.name.clone(), p.version.clone().into());
        }
        obj.insert(key.into(), Value::Object(m));
    }
    obj.insert("overrides".into(), ordered_overrides(&fs.overrides, &issues.ordered.overrides));

    // flattened dependencies stay valid when the direct component deps (incl. extensions) are unchanged
    // (the caller swaps the component's own version into the flattened edges)

    // extensions
    let env_id = issues.env.clone();
    let env_bare = env_id.as_deref().map(|e| e.split('@').next().unwrap_or(e).to_string());
    // an env other than the one the parent recorded (`bitx env set`): a core env's patterns are its own, as legacy
    // computes them from the env it loads (the configured `config` group stays)
    let parent_env = parent.value["extensions"].as_array().into_iter().flatten().find(|e| ext_id(e).as_deref() == Some(ENVS_ASPECT)).and_then(|e| e["data"]["id"].as_str());
    let core_now = match (env_bare.as_deref(), parent_env) {
        (Some(now), Some(was)) if was.split('@').next() != Some(now) => crate::env_aspects::core_dev_patterns(now, entry.main_file()),
        _ => None,
    };
    let mut dev_patterns = match core_now {
        Some(mut groups) => {
            let stored = recompute_dev_patterns(parent, env_id.as_deref());
            if let (Some(cfg), Some(slot)) = (stored.iter().find(|(k, _)| k == "config"), groups.iter_mut().find(|(k, _)| k == "config")) {
                slot.1 = cfg.1.clone();
            }
            groups
        }
        None => recompute_dev_patterns(parent, env_id.as_deref()),
    };
    // the env's env.jsonc patterns (a workspace env's, or the installed env's at its version), as the env has them
    // now: each name's aspect group (the env's own names keyed by the env)
    if let (Some(env), Some(named)) = (env_bare.as_deref(), env_id.as_deref().and_then(|e| crate::fs_version::env_jsonc_named_patterns_of(ctx, e))) {
        // keyed by the env as it's loaded (dev-files: the env's id with its version - a workspace env at its .bitmap
        // version, before this run versions it)
        let keyed = match env_id.as_deref().filter(|e| e.contains('@')) {
            Some(full) => full.to_string(),
            None => match ctx.components.get(&ctx.parse_id(env).0).map(|(v, _)| v.as_str()).filter(|v| !v.is_empty()) {
                Some(v) => format!("{env}@{v}"),
                None => env.to_string(),
            },
        };
        crate::env_aspects::apply_env_jsonc_patterns(&mut dev_patterns, &named, &keyed);
    }
    // which files are previews (crate::previews). bitx's own `*.preview.*` pattern becomes the compositions
    // aspect's dev pattern only for a component with a file it matches: one without records exactly what legacy does
    let preview_patterns = {
        let cfg = ctx.workspace_config_aspect(crate::previews::COMPOSITIONS_ASPECT);
        crate::previews::patterns(Some(&serde_json::json!({ crate::previews::COMPOSITIONS_ASPECT: cfg })))
    };
    if let Some((_, pats)) = dev_patterns.iter_mut().find(|(k, _)| k == crate::previews::COMPOSITIONS_ASPECT) {
        for p in preview_patterns.iter().filter(|p| *p == crate::previews::PREVIEW_PATTERN) {
            let used = || {
                let one = crate::previews::Matcher::new(std::slice::from_ref(p));
                files.iter().any(|f| one.is_preview(&f.relative_path))
            };
            if !pats.contains(p) && used() {
                pats.push(p.clone());
            }
        }
    }
    // a component with no docs file and a README at its root: the README is its docs (crate::previews), recorded
    // only for it - one with a docs file, or no README, records exactly what legacy does
    if let Some((_, pats)) = dev_patterns.iter_mut().find(|(k, _)| k == crate::previews::DOCS_ASPECT) {
        if !pats.iter().any(|p| p == crate::previews::README_DOCS) && crate::previews::readme_is_docs(pats, files.iter().map(|f| f.relative_path.as_str())) {
            pats.push(crate::previews::README_DOCS.to_string());
        }
    }
    let groups: Vec<(String, Vec<String>, crate::fs_version::DevGlobs)> = dev_patterns
        .iter()
        .map(|(k, pats)| (k.clone(), pats.clone(), dev_globset(pats)))
        .collect();
    let rel_paths: Vec<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();
    if let Some(exts) = obj.get_mut("extensions").and_then(|e| e.as_array_mut()) {
        // aspects configured now that the parent doesn't have (`bitx deprecate`, an aspect set in .bitmap or
        // by variants): legacy's merge puts the .bitmap ones first, in their order; others after (the
        // Version hash sorts extensions, so this order is only how it's stored)
        let have: std::collections::HashSet<String> = exts.iter().filter_map(ext_id).collect();
        // (component.json's config is the component's own, like .bitmap's: it comes right after it)
        let config_file = crate::component_json::ComponentJson::load(&ctx.root.join(entry.root_dir()))?;
        let file_keys: Vec<String> = config_file.iter().flat_map(|c| c.extensions.keys().map(|k| crate::component_json::bare_id(k).to_string())).collect();
        let bitmap_keys: Vec<String> = entry.config().map(|c| c.keys().map(|k| k.split('@').next().unwrap_or(k).to_string()).collect::<Vec<_>>()).unwrap_or_default().into_iter().chain(file_keys.iter().cloned()).collect();
        let new_entry = |name: &str, version: &Option<String>| -> Value {
            if crate::deps::core_aspects::is_core_aspect_id(name) || !name.contains('/') {
                json!({ "name": name, "config": {}, "data": {} })
            } else {
                let (cid, _) = ctx.parse_id(name);
                json!({ "extensionId": { "scope": cid.scope, "name": cid.name, "version": version }, "config": {}, "data": {} })
            }
        };
        let mut front = Vec::new();
        for (name, _, version) in &issues.extensions {
            if have.contains(name) {
                continue;
            }
            if bitmap_keys.contains(name) {
                front.push((bitmap_keys.iter().position(|k| k == name).unwrap_or(0), new_entry(name, version)));
            } else {
                exts.push(new_entry(name, version));
            }
        }
        front.sort_by_key(|(i, _)| *i);
        for (i, (_, e)) in front.into_iter().enumerate() {
            exts.insert(i, e);
        }
        for e in exts.iter_mut() {
            let Some(name) = ext_id(e) else { continue };
            // non-core extension versions (e.g. the env) follow the workspace
            if let Some(eid) = e.get_mut("extensionId").filter(|x| x.is_object()) {
                if let Some((_, _, Some(ver))) = issues.extensions.iter().find(|(k, _, _)| *k == name) {
                    eid["version"] = ver.clone().into();
                }
                // a workspace component's own version, unless .bitmap pins one (`env@0.0.2`)
                let pinned = entry.config().is_some_and(|c| c.keys().any(|k| k.split_once('@').is_some_and(|(b, v)| b == name && !v.is_empty())));
                if !pinned {
                    if let Some(ws_ver) = ctx.components.get(&ctx.parse_id(&name).0).map(|(v, _)| v.clone()).filter(|v| !v.is_empty()) {
                        eid["version"] = ws_ver.into();
                    }
                }
            }
            // merged config (bitmap/variants/model) for this extension
            if let Some((_, cfg, _)) = issues.extensions.iter().find(|(k, _, _)| *k == name) {
                if cfg.is_object() {
                    // config set on the component itself (.bitmap, or kept from a version that had it) wins
                    // over variants and is marked __specific, like legacy
                    let in_bitmap = entry.config().is_some_and(|c| c.keys().any(|k| k.split('@').next() == Some(name.as_str()) || *k == name)) || file_keys.contains(&name);
                    // (a config the merge config sets isn't kept specific from the version before: legacy's merge-config
                    // origin carries its own `__specific`)
                    let from_merge = ctx.merge_configs.get(&entry.id()).and_then(|r| r.as_ref().ok()).is_some_and(|m| {
                        m.keys().any(|k| k.split('@').next() == Some(name.as_str()))
                            || m.get(crate::deps::core_aspects::ENVS_ASPECT).and_then(|e| e["env"].as_str()).is_some_and(|env| env.split('@').next() == Some(name.as_str()))
                    });
                    let was_specific = !from_merge && e["config"]["__specific"].as_bool() == Some(true);
                    let mut cfg = cfg.clone();
                    if in_bitmap || was_specific {
                        cfg["__specific"] = true.into();
                    }
                    if name == "teambit.pkg/pkg" && !ctx.root.join(crate::workspace::BITMAP).exists() {
                        drop_derived_package_name(&mut cfg, &entry.id());
                    }
                    e["config"] = cfg;
                }
            } else if e["config"].as_object().is_some_and(|c| !c.is_empty()) {
                // configured no more (a component.json that doesn't propagate left it out): a core aspect stays, its
                // data recomputed, without the config
                e["config"] = json!({});
            }
            match name.as_str() {
                DEP_RESOLVER_ASPECT => {
                    // computed on every snap from the component's current config, like legacy's workspace loader
                    // (calcPackageName), never carried from the version before: a package renamed in its
                    // package.json or pkg config records the new name, which install links and dependents use
                    let id = entry.id();
                    let pkg_cfg = issues.extensions.iter().find(|(k, _, _)| k == "teambit.pkg/pkg").map(|(_, c, _)| c);
                    let pkg_name = Value::from(
                        pkg_cfg
                            .and_then(|c| crate::deps::detect::configured_package_name(&id, c))
                            .unwrap_or_else(|| crate::deps::detect::component_package_name(&id)),
                    );
                    // (a crate, a Python project, a Java module: its own package - the name users install it by, where
                    // its manifest says it's published - not an npm name derived from its id)
                    let dir = ctx.root.join(entry.root_dir());
                    // (a core env's own component: its Bit name, `@cocycles/envs.rust`, never its crate's - it isn't
                    // published to any ecosystem)
                    let native = if crate::core_envs::is_env_component(&id) { None } else { crate::core_envs::for_dir(&ctx.root, &dir).and_then(|env| env.package(&ctx.root, &dir)) };
                    let pkg_name = match &native {
                        Some(p) => p["name"].clone(),
                        None => pkg_name,
                    };
                    let deps = dr_dependencies(&issues, env_dependency(ctx, &issues, env_bare.as_deref()));
                    let policy = record_policy(&issues.ordered.policy, &deps);
                    e["data"] = dep_resolver_data(&e["data"], pkg_name, deps, policy);
                    if let Some(d) = e["data"].as_object_mut() {
                        // (a crate's - bitx's env crates' too: recorded by a bitx that records its manifest's component
                        // dependencies - its `dependencies` are what its Cargo.toml says, also when empty;
                        // fs_version::Comparable::diff_with)
                        if crate::toolchain::Toolchain::of(&ctx.root, &dir) == Some(crate::toolchain::Toolchain::Cargo) {
                            d.insert(crate::fs_version::MANIFEST_DEPENDENCIES.into(), true.into());
                        }
                        if let Some(p) = native {
                            d.insert("package".into(), p);
                        }
                    }
                }
                DEV_FILES_ASPECT => {
                    let mut pat_map = Map::new();
                    let mut files_map = Map::new();
                    for (k, pats, set) in &groups {
                        pat_map.insert(k.clone(), json!(pats));
                        let matched: Vec<&str> = rel_paths.iter().copied().filter(|p| set.is_match(p)).collect();
                        files_map.insert(k.clone(), json!(matched));
                    }
                    e["data"] = json!({ "devPatterns": Value::Object(pat_map), "devFiles": Value::Object(files_map) });
                }
                "teambit.compositions/compositions" => {
                    // the compositions aspect's own patterns (legacy getPreviewFiles): compositionFilePattern
                    // files that are also preview files (.ts/.tsx/.js/.jsx), not the env's dev patterns (in
                    // manifest mode, `*.preview.*` too: crate::previews)
                    let patterns = &preview_patterns;
                    let set = Some(dev_globset(patterns));
                    let is_preview = |p: &str| ["ts", "tsx", "js", "jsx"].iter().any(|e| p.ends_with(&format!(".{e}")));
                    let mut comps = Vec::new();
                    for f in files {
                        if set.as_ref().is_some_and(|s| s.is_match(&f.relative_path)) && is_preview(&f.relative_path) {
                            let src = std::fs::read_to_string(&f.abs).unwrap_or_default();
                            let names = composition_names(&src);
                            for name in exported_names(&src) {
                                let mut c = Map::new();
                                c.insert("identifier".into(), name.clone().into());
                                c.insert("filepath".into(), f.relative_path.clone().into());
                                if let Some(d) = names.get(&name) {
                                    c.insert("displayName".into(), d.clone().into());
                                }
                                comps.push(Value::Object(c));
                            }
                        }
                    }
                    e["data"] = json!({ "compositions": comps });
                }
                ENVS_ASPECT => {
                    // a component on one of bitx's core envs records the env as its descriptor describes it now (legacy
                    // recomputes the envs data on every load): its badge on Bit Cloud, also on a version first snapped
                    // before the descriptor had one; an env component's own descriptor (`self`) stays. Keyed on its env
                    // now: one whose env changed (`bitx env set`) loses the old env's badge but keeps the recorded id, so
                    // the snap's env alignment (snap::align_env_data) sees the change and records the new env's data
                    let recorded = e["data"]["id"].as_str().map(|r| r.split('@').next().unwrap_or(r).to_string());
                    let now = env_bare.as_deref().and_then(crate::core_envs::descriptor_of).filter(|_| !crate::core_envs::is_env_component(&id));
                    match now {
                        Some(d) if recorded.as_deref() == Some(d.id) => {
                            let keep_self = e["data"].get("self").cloned();
                            e["data"] = crate::env_aspects::core_envs_aspect_data(d);
                            if let Some(s) = keep_self {
                                e["data"]["self"] = s;
                            }
                        }
                        _ if recorded.as_deref().and_then(crate::core_envs::descriptor_of).is_some() => {
                            if let Some(d) = e["data"].as_object_mut() {
                                for k in ["type", "name", "icon", "description"] {
                                    d.shift_remove(k);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                "teambit.docs/docs" => {
                    let set = groups.iter().find(|(k, _, _)| k == "teambit.docs/docs").map(|g| &g.2);
                    let mut doc: Option<(String, bool, Vec<Value>)> = files.iter().find(|f| set.is_some_and(|s| s.is_match(&f.relative_path))).map(|f| {
                        let src = std::fs::read_to_string(&f.abs).unwrap_or_default();
                        // .md/.mdx: frontmatter; .ts/.tsx/.js/.jsx: legacy's DefaultDocReader exports
                        let is_code = [".ts", ".tsx", ".js", ".jsx"].iter().any(|e| f.relative_path.ends_with(e));
                        let pairs = if is_code { docs_module_props(&src) } else { frontmatter(&src) };
                        // legacy's DocPropList.from: falsy values aren't props
                        let props: Vec<Value> = pairs.into_iter().filter(|(_, v)| !js_falsy(v)).map(|(k, v)| json!({ "name": k, "value": v })).collect();
                        (f.relative_path.clone(), is_code, props)
                    });
                    // a component on a core env (a Python project, a Java module, a crate): what its manifest says about
                    // it is its description and labels, unless its docs file sets them - without a docs file, the doc
                    // is the manifest's
                    let language = env_bare.as_deref().and_then(crate::core_envs::descriptor_of).filter(|_| !crate::core_envs::is_env_component(&id));
                    if let Some(d) = language {
                        let about = crate::core_envs::of_env(d.id).map(|env| env.about(&ctx.root, &ctx.root.join(entry.root_dir()))).unwrap_or_default();
                        let manifest = d.manifests.iter().find(|m| files.iter().any(|f| f.relative_path == **m));
                        if let (None, Some(m)) = (&doc, manifest) {
                            if about != Default::default() {
                                doc = Some((m.to_string(), false, Vec::new()));
                            }
                        }
                        if let Some((_, _, props)) = doc.as_mut() {
                            add_manifest_props(props, &about);
                        } else {
                            e["data"] = json!({});
                        }
                    } else {
                        // otherwise a manifest-mode package (no .bitmap, its own package.json): its package.json's
                        // description and keywords are its doc's description and labels, unless its docs file sets
                        // them - without a docs file, the doc is the package.json's
                        let own_pj = files.iter().find(|f| f.relative_path == "package.json").filter(|_| !ctx.root.join(crate::workspace::BITMAP).is_file());
                        if let Some(pj) = own_pj.and_then(|f| std::fs::read_to_string(&f.abs).ok()).and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
                            let about = package_json_about(&pj);
                            if !about.is_empty() {
                                let (_, _, props) = doc.get_or_insert_with(|| ("package.json".to_string(), false, Vec::new()));
                                for (name, value) in about {
                                    if !props.iter().any(|p| p["name"] == name) {
                                        props.push(json!({ "name": name, "value": value }));
                                    }
                                }
                            }
                        }
                    }
                    if let Some((path, is_code, props)) = doc {
                        // a docs module exporting none of those: legacy records no doc
                        e["data"] = if is_code && props.is_empty() { json!({}) } else { json!({ "doc": { "filePath": path, "props": props } }) };
                    }
                }
                _ => {}
            }
        }
    }
    // an env a higher-priority source replaced (bitx env set, a merge): its entry leaves the Version (legacy filters it
    // out of the merged extensions); snap then records the configured env's data
    if let Some(exts) = v.get_mut("extensions").and_then(|e| e.as_array_mut()) {
        exts.retain(|e| !ext_id(e).is_some_and(|n| issues.dropped_envs.contains(&n)));
        // a component aspect the merged config no longer has (removed with "-", left out of a component.json that
        // doesn't propagate) leaves the Version too; core aspects stay, they're re-added on every load
        exts.retain(|e| !e.get("extensionId").is_some_and(|x| x.is_object()) || ext_id(e).is_some_and(|n| issues.extensions.iter().any(|(k, _, _)| *k == n)));
        // an aspect listed twice (an older Bit's Version can have that) is one: legacy merges the extension lists with
        // lodash's unionWith, which keeps the first entry of an id
        let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        exts.retain(|e| ext_id(e).is_none_or(|n| seen_ids.insert(n)));
        // the component itself configured as an aspect (an env under a variant that sets it on `*`) isn't one of its
        // aspects: legacy's aspects-merger drops it (extsWithoutSelf) - a Version recording it would miss it from its
        // flattened dependencies, which bit.cloud refuses
        let own = id.to_string();
        exts.retain(|e| !(e.get("extensionId").is_some_and(|x| x.is_object()) && ext_id(e).as_deref() == Some(own.as_str())));
        add_extension_dependencies(exts, &issues);
    }
    // a Python, Java or Rust component's overview on Bit Cloud is the README page its build writes (lang_overview): the
    // preview data that points the overview at it is the version's own, recorded with it as legacy records preview data
    // on load - bit.cloud keeps a version's aspects as exported, a sign updates only its build
    if !crate::core_envs::is_env_component(&id) && crate::core_envs::for_dir(&ctx.root, &ctx.root.join(entry.root_dir())).is_some() {
        crate::lang_overview::set_preview_data(&mut v);
    }
    Ok(Built { value: v, issues })
}

/// Every component aspect the Version records is a dev dependency of the component, not only its env (legacy's
/// ComponentDependencyFactory.fromLegacyComponent: transformLegacyComponentExtensionToSerializedDependency for each
/// extension with an extensionId, in the extensions' order, after the runtime, dev and peer components). The env's
/// entry ([`env_dependency`]) keeps its place among them; the others are added around it. Not bitx's core envs
/// (`cocycles.envs/python@1.0.0`): built into bitx, never a package to install.
fn add_extension_dependencies(exts: &mut [Value], issues: &FsIssues) {
    let aspects: Vec<(ComponentId, String)> = exts
        .iter()
        .filter_map(|e| {
            let x = e.get("extensionId").filter(|x| x.is_object())?;
            let id = ComponentId::new(x["scope"].as_str()?, x["name"].as_str()?);
            Some((id, x["version"].as_str().unwrap_or_default().to_string()))
        })
        .filter(|(id, _)| !crate::deps::core_aspects::is_bitx_env(&id.to_string()))
        .collect();
    if aspects.is_empty() {
        return;
    }
    let Some(dr) = exts.iter_mut().find(|e| ext_id(e).as_deref() == Some(DEP_RESOLVER_ASPECT)) else { return };
    let Some(deps) = dr["data"]["dependencies"].as_array_mut() else { return };
    let is_ext = |d: &Value| d["__type"] == "component" && d["isExtension"] == true;
    let recorded: Vec<Value> = deps.iter().filter(|d| is_ext(d)).cloned().collect();
    let at = deps.iter().position(|d| is_ext(d)).unwrap_or_else(|| deps.iter().rposition(|d| d["__type"] == "component").map_or(0, |i| i + 1));
    deps.retain(|d| !is_ext(d));
    let mut list: Vec<Value> = Vec::new();
    for (id, version) in &aspects {
        let same = |d: &&Value| d["componentId"]["scope"] == id.scope.as_str() && d["componentId"]["name"] == id.name.as_str();
        if let Some(d) = recorded.iter().find(same) {
            list.push(d.clone());
            continue;
        }
        let pkg = crate::deps::detect::component_package_name(id);
        let (id_str, ver_str, cid_val) = comp_dep_fields(id, version);
        let mut m = Map::new();
        m.insert("id".into(), json!(id_str));
        m.insert("version".into(), json!(ver_str));
        m.insert("__type".into(), json!("component"));
        m.insert("lifecycle".into(), json!("dev"));
        m.insert("source".into(), json!(source_of(&issues.ordered.policy, &pkg, "auto")));
        m.insert("componentId".into(), cid_val);
        m.insert("isExtension".into(), json!(true));
        m.insert("packageName".into(), json!(pkg));
        list.push(Value::Object(m));
    }
    // an extension entry no aspect stands for (an env recorded without its extension entry) keeps its place
    for d in recorded {
        if !list.iter().any(|l| l["componentId"]["scope"] == d["componentId"]["scope"] && l["componentId"]["name"] == d["componentId"]["name"]) {
            list.push(d);
        }
    }
    let at = at.min(deps.len());
    deps.splice(at..at, list);
}

/// JavaScript's falsiness for a JSON value (null, false, 0, ""; arrays and objects are truthy).
pub(crate) fn js_falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        _ => false,
    }
}

/// Dev patterns: the parent's groups, with the env group keyed by the current env version.
fn recompute_dev_patterns(parent: &Version, env: Option<&str>) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    let stored = parent.value["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|e| ext_id(e).as_deref() == Some(DEV_FILES_ASPECT))
        .map(|e| e["data"]["devPatterns"].clone())
        .unwrap_or(Value::Null);
    let env_bare = env.map(|e| e.split('@').next().unwrap_or(e));
    for (k, pats) in stored.as_object().into_iter().flatten() {
        let pats: Vec<String> = pats.as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)).collect();
        let key = match (env_bare, env) {
            (Some(bare), Some(full)) if k.split('@').next() == Some(bare) && full.contains('@') => full.to_string(),
            _ => k.clone(),
        };
        out.push((key, pats));
    }
    out
}

/// The Version's `overrides` (force:true entries): each package in the order the policy set it (legacy
/// toLegacyDepsOverrides fills an object in policy order), lifecycle keys dependencies → dev → peer.
fn ordered_overrides(overrides: &BTreeMap<String, BTreeMap<String, String>>, order: &[(String, String)]) -> Value {
    let mut ov = Map::new();
    for (k, m) in overrides {
        let mut inner = Map::new();
        for (_, n) in order.iter().filter(|(key, n)| key == k && m.contains_key(n)) {
            inner.insert(n.clone(), m[n].clone().into());
        }
        for (n, ver) in m {
            if !inner.contains_key(n) {
                inner.insert(n.clone(), ver.clone().into());
            }
        }
        ov.insert(k.clone(), Value::Object(inner));
    }
    Value::Object(ov)
}

/// The dependency-resolver data: legacy assigns its new data over the loaded component's (upsertExtensionData:
/// Object.assign), so the keys the previous data had keep their place and the rest follow.
/// The policy as recorded. A pnpm workspace protocol (`workspace:^` from a package workspace's package.json) isn't a
/// version a scope accepts (it validates each policy version as semver and refuses the Version): it's resolved as
/// `pnpm publish` resolves it, against the version recorded for that component dependency - `workspace:^` →
/// `^<version>`, `workspace:~` → `~<version>`, `workspace:*` → `<version>`, `workspace:<range>` → `<range>`. One with no
/// component dependency to resolve against is left out.
fn record_policy(policy: &[crate::env_policy::PolicyEntry], deps: &[Value]) -> Vec<Value> {
    policy
        .iter()
        .filter_map(|p| {
            let Some(spec) = p.version.strip_prefix("workspace:") else { return Some(p.to_recorded()) };
            // (a snap on a lane is a hash: recorded as legacy's snapToSemver `0.0.0-<hash>`, which semver accepts)
            let version = deps.iter().find(|d| d["__type"] == "component" && d["packageName"] == p.name.as_str()).and_then(|d| d["version"].as_str())?;
            let version = crate::config_merge::snap_to_semver(version);
            let version = version.as_str();
            let resolved = match spec {
                "^" | "~" => format!("{spec}{version}"),
                "*" | "" => version.to_string(),
                range => range.to_string(),
            };
            let mut entry = p.clone();
            entry.version = resolved.clone();
            if let Some(Value::Object(v)) = entry.value.as_mut() {
                v.insert("version".into(), resolved.into());
            }
            Some(entry.to_recorded())
        })
        .collect()
}

fn dep_resolver_data(old: &Value, package_name: Value, dependencies: Vec<Value>, policy: Vec<Value>) -> Value {
    let mut data = Map::new();
    for (k, v) in old.as_object().into_iter().flatten() {
        if matches!(k.as_str(), "packageName" | "dependencies" | "policy" | "coreAspects") {
            data.insert(k.clone(), v.clone());
        }
    }
    data.insert("packageName".into(), package_name);
    data.insert("dependencies".into(), Value::Array(dependencies));
    data.insert("policy".into(), Value::Array(policy));
    Value::Object(data)
}

/// The dependency-resolver `dependencies` data: components (runtime, dev), the env extension, packages.
/// A dependency's recorded source: "config" when a forced config policy entry (component config,
/// variants) sets it, else what detection recorded.
fn source_of(policy: &[crate::env_policy::PolicyEntry], name: &str, detected: &str) -> String {
    // any config entry of that name counts, whatever its lifecycle or value (jest's peer "-" makes the
    // runtime jest "config")
    if detected == "auto" && policy.iter().any(|p| p.name == name && p.source == "config") {
        "config".to_string()
    } else if detected == "auto" && policy.iter().any(|p| p.name == name && p.source == "env-own") {
        // an env component's dependency its own env.jsonc lists
        "env-own".to_string()
    } else {
        detected.to_string()
    }
}

/// A component dependency's `id`, `version` and `componentId` as legacy records them: an unversioned (new)
/// dependency is `latest`, its id and componentId without a version.
/// A Version a snap makes, of a component whose env is configured without a version and installed (`installed`:
/// `id@<installed version>`, [`FsIssues::installed_env`]): the env at that version where the Version names it without
/// one - its extension entry and its dependency - as legacy records the env it loaded from the package. Only the snap
/// does this: the Version `show` builds (what start's preview servers and the UI read) keeps the env as configured.
pub(crate) fn pin_installed_env(v: &mut Value, installed: &str) {
    let Some((env, version)) = installed.split_once('@') else { return };
    let same = |x: &Value| format!("{}/{}", x["scope"].as_str().unwrap_or_default(), x["name"].as_str().unwrap_or_default()) == env;
    let lacks = |x: &Value| x["version"].as_str().is_none_or(str::is_empty);
    for e in v["extensions"].as_array_mut().into_iter().flatten() {
        if let Some(x) = e.get_mut("extensionId").filter(|x| x.is_object() && same(x) && lacks(x)) {
            x["version"] = version.into();
        }
        if ext_id(e).as_deref() == Some(DEP_RESOLVER_ASPECT) {
            for d in e["data"]["dependencies"].as_array_mut().into_iter().flatten().filter(|d| d["__type"] == "component" && same(&d["componentId"]) && lacks(&d["componentId"])) {
                let (id, ver, cid) = comp_dep_fields(&ComponentId::parse_scoped(env).0, version);
                d["id"] = id.into();
                d["version"] = ver.into();
                d["componentId"] = cid;
            }
        }
    }
}

fn comp_dep_fields(id: &ComponentId, version: &str) -> (String, String, Value) {
    if version.is_empty() {
        (id.to_string(), "latest".into(), json!({ "scope": id.scope, "name": id.name }))
    } else {
        (format!("{id}@{version}"), version.to_string(), json!({ "scope": id.scope, "name": id.name, "version": version }))
    }
}

/// A manifest-mode pkg config's package name (the package.json `name`, which the workspace names the package by) left
/// out of the snap when it's the name Bit derives from the id anyway: legacy's publisher sends a component whose
/// recorded pkg config sets `packageJson.name` to an external registry (npm), so Ripple's build would fail publishing
/// a package bit.cloud's registry already serves. A name of its own is kept, and published like legacy publishes it.
pub(crate) fn drop_derived_package_name(cfg: &mut Value, id: &ComponentId) {
    if cfg["packageJson"]["name"].as_str() == Some(crate::deps::detect::default_package_name(id).as_str()) {
        if let Some(pj) = cfg["packageJson"].as_object_mut() {
            pj.shift_remove("name");
        }
    }
}

/// The env as the component's dev dependency (an extension one): its id and version (none for a core env).
fn env_dependency(ctx: &WorkspaceContext, issues: &FsIssues, env: Option<&str>) -> Option<(ComponentId, String)> {
    let env = env?;
    let cid = ctx.parse_id(env).0;
    if crate::deps::core_aspects::is_core_aspect_id(env) || crate::deps::core_aspects::is_core_env(env) {
        return None;
    }
    let ver = issues
        .extensions
        .iter()
        .find(|(k, _, _)| k == env)
        .and_then(|(_, _, v)| v.clone())
        // (the version the envs aspect's `env` names, with no entry of the env's own: `"env": "org.envs/my-env@1.0.0"`)
        .or_else(|| issues.env.as_deref().and_then(|e| e.split_once('@')).filter(|(b, _)| *b == env).map(|(_, v)| v.to_string()))
        .or_else(|| ctx.components.get(&cid).map(|(v, _)| v.clone()))
        .unwrap_or_default();
    let ver = ctx.components.get(&cid).map(|(v, _)| v.clone()).filter(|v| !v.is_empty()).unwrap_or(ver);
    Some((cid, ver))
}

fn dr_dependencies(issues: &FsIssues, env: Option<(ComponentId, String)>) -> Vec<Value> {
    let mut out = Vec::new();
    let comp = |id: &ComponentId, version: &str, lifecycle: &str, ext: bool, pkg: &str| {
        let source = source_of(&issues.ordered.policy, pkg, "auto");
        let mut m = Map::new();
        let (id_str, ver_str, cid_val) = comp_dep_fields(id, version);
        m.insert("id".into(), json!(id_str));
        m.insert("version".into(), json!(ver_str));
        m.insert("__type".into(), json!("component"));
        m.insert("lifecycle".into(), json!(lifecycle));
        m.insert("source".into(), json!(source));
        // an env-own entry carries its policy's optional flag
        if source == "env-own" {
            let optional = issues.ordered.policy.iter().find(|p| p.name == pkg && p.source == "env-own").and_then(|p| p.optional).unwrap_or(false);
            m.insert("optional".into(), json!(optional));
        }
        m.insert("componentId".into(), cid_val);
        m.insert("isExtension".into(), json!(ext));
        m.insert("packageName".into(), json!(pkg));
        Value::Object(m)
    };
    // runtime, dev, peer components, then the env (legacy's ComponentDependencyFactory.fromLegacyComponent), then
    // the packages
    for d in issues.ordered.components.iter().filter(|d| !d.dev && d.peer_range.is_none()) {
        out.push(comp(&d.id, &d.version, "runtime", false, &d.package_name));
    }
    for d in issues.ordered.components.iter().filter(|d| d.dev && d.peer_range.is_none()) {
        out.push(comp(&d.id, &d.version, "dev", false, &d.package_name));
    }
    // env peers that are components
    for (id, version, range, pkg, optional, source) in &issues.env_peer_components {
        let mut m = Map::new();
        m.insert("id".into(), format!("{id}@{version}").into());
        m.insert("version".into(), version.clone().into());
        m.insert("versionRange".into(), range.clone().into());
        m.insert("__type".into(), "component".into());
        m.insert("lifecycle".into(), "peer".into());
        m.insert("source".into(), source.clone().into());
        if let Some(o) = optional {
            m.insert("optional".into(), (*o).into());
        }
        m.insert("componentId".into(), json!({ "scope": id.scope, "name": id.name, "version": version }));
        m.insert("isExtension".into(), false.into());
        m.insert("packageName".into(), pkg.clone().into());
        out.push(Value::Object(m));
    }
    // peers (workspace policy peers) carry the policy's range
    for d in issues.ordered.components.iter() {
        let Some(range) = &d.peer_range else { continue };
        let (id_str, ver_str, cid_val) = comp_dep_fields(&d.id, &d.version);
        out.push(json!({
            "id": id_str,
            "version": ver_str,
            "versionRange": range,
            "__type": "component",
            "lifecycle": "peer",
            "source": "auto",
            "componentId": cid_val,
            "isExtension": false,
            "packageName": d.package_name,
        }));
    }
    if let Some((cid, ver)) = env {
        out.push(comp(&cid, &ver, "dev", true, &crate::deps::detect::component_package_name(&cid)));
    }
    for p in &issues.ordered.packages {
        let mut m = Map::new();
        m.insert("id".into(), p.name.clone().into());
        m.insert("version".into(), p.version.clone().into());
        m.insert("__type".into(), "package".into());
        m.insert("lifecycle".into(), p.lifecycle.into());
        m.insert("source".into(), source_of(&issues.ordered.policy, &p.name, &p.source).into());
        if let Some(h) = p.hidden {
            m.insert("hidden".into(), h.into());
        }
        if let Some(o) = p.optional {
            m.insert("optional".into(), o.into());
        }
        out.push(Value::Object(m));
    }
    out
}

/// A docs module's props as legacy's DefaultDocReader reads them (labels, description from `abstract` or
/// `description`, displayName), from `export const x = <string or string array literal>`.
fn docs_module_props(src: &str) -> Vec<(String, Value)> {
    let literal = |name: &str| -> Option<Value> {
        let at = src.find(&format!("export const {name}"))?;
        let rest = src[at..].split_once('=')?.1.trim_start();
        let q = rest.chars().next()?;
        if matches!(q, '\'' | '"' | '`') {
            let end = rest[1..].find(q)?;
            return Some(Value::String(rest[1..1 + end].to_string()));
        }
        if q == '[' {
            let end = rest.find(']')?;
            let items: Vec<Value> = split_list(&rest[1..end]).iter().map(|x| x.trim().trim_matches(|c| c == '\'' || c == '"' || c == '`').to_string()).filter(|x| !x.is_empty()).map(Value::String).collect();
            return Some(Value::Array(items));
        }
        None
    };
    let mut out = Vec::new();
    if let Some(v) = literal("labels") {
        out.push(("labels".to_string(), v));
    }
    if let Some(v) = literal("abstract").or_else(|| literal("description")) {
        out.push(("description".to_string(), v));
    }
    if let Some(v) = literal("displayName") {
        out.push(("displayName".to_string(), v));
    }
    out
}

/// A package.json's `description` and `keywords` as doc props (`description`, `labels`): the ones it sets, non-empty.
fn package_json_about(pj: &Value) -> Vec<(&'static str, Value)> {
    let mut out = Vec::new();
    if let Some(d) = pj["description"].as_str().map(str::trim).filter(|d| !d.is_empty()) {
        out.push(("description", Value::String(d.to_string())));
    }
    let keywords: Vec<Value> = pj["keywords"].as_array().into_iter().flatten().filter_map(|k| k.as_str().map(str::trim)).filter(|k| !k.is_empty()).map(|k| Value::String(k.to_string())).collect();
    if !keywords.is_empty() {
        out.push(("labels", Value::Array(keywords)));
    }
    out
}

/// A module's exported names, in source order, as legacy's TypeScriptParser.getExports reads them (the compositions
/// aspect's parser):
/// - `export [default] [async|declare|abstract] const|let|var|function|class X` (a variable statement's first
///   declaration, when it's a plain identifier);
/// - `export { A, B as C }` and `export { A } from './x'` (the exported name, `type` or not; never `default`);
/// - `export * as ns from './x'`.
///
/// Not `export default <expression>`, `export * from './x'`, enums, interfaces or types.
fn exported_names(src: &str) -> Vec<String> {
    fn ident(s: &str) -> &str {
        let end = s.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(s.len());
        &s[..end]
    }
    // `kw` followed by whitespace (or `extra`): what's after it
    fn word<'a>(s: &'a str, kw: &str, extra: &[char]) -> Option<&'a str> {
        let after = s.strip_prefix(kw)?;
        after.starts_with(|c: char| c.is_whitespace() || extra.contains(&c)).then(|| after.trim_start())
    }
    let mut out = Vec::new();
    let mut push = |name: &str| {
        let valid = name.starts_with(|c: char| !c.is_ascii_digit()) && ident(name) == name;
        if valid && name != "default" && !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    };
    // only code: an `export function X` inside a template literal or comment isn't an export
    let code = code_only(src);
    let mut at = 0;
    for line in code.split_inclusive('\n') {
        let start = at + (line.len() - line.trim_start().len());
        at += line.len();
        // (the rest of the module, not the line: an export clause may span lines)
        let Some(rest) = code[start..].strip_prefix("export") else { continue };
        if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '$') {
            continue;
        }
        let rest = rest.trim_start();
        // `export type { A }` / `export type * as ns`: a type-only export declaration, listed all the same
        let clause = word(rest, "type", &['{', '*']).filter(|r| r.starts_with(['{', '*'])).unwrap_or(rest);
        if let Some(list) = clause.strip_prefix('{') {
            let Some(end) = list.find('}') else { continue };
            // `A`, `A as B`, `type A`, `type A as B`: the exported name is the last word
            for element in list[..end].split(',') {
                if let Some(name) = element.split_whitespace().last() {
                    push(name);
                }
            }
            continue;
        }
        if let Some(star) = clause.strip_prefix('*') {
            if let Some(ns) = word(star.trim_start(), "as", &[]) {
                push(ident(ns));
            }
            continue;
        }
        let mut decl = rest;
        while let Some(r) = ["default", "async", "declare", "abstract"].iter().find_map(|m| word(decl, m, &[])) {
            decl = r;
        }
        let name = if let Some(r) = word(decl, "function", &['*']) {
            ident(r.trim_start_matches('*').trim_start())
        } else if let Some(r) = ["const", "let", "var", "class"].iter().find_map(|kw| word(decl, kw, &['{', '['])) {
            // (not `export const enum E`, nor an anonymous `export default class extends X`)
            match ident(r) {
                "enum" | "extends" | "implements" => "",
                n => n,
            }
        } else {
            ""
        };
        push(name);
    }
    out
}

/// `src` with the contents of strings, template literals and comments blanked (newlines kept), so line
/// scans only see code.
fn code_only(src: &str) -> String {
    let b: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let blank = |c: char| if c == '\n' { '\n' } else { ' ' };
    while i < b.len() {
        let c = b[i];
        if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                out.push(' ');
                i += 1;
            }
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            while i < b.len() && !(b[i] == '*' && b.get(i + 1) == Some(&'/')) {
                out.push(blank(b[i]));
                i += 1;
            }
            out.push_str("  ");
            i += 2;
        } else if c == '"' || c == '\'' || c == '`' {
            out.push(c);
            i += 1;
            while i < b.len() && b[i] != c {
                if b[i] == '\\' {
                    out.push(' ');
                    i += 1;
                }
                if i < b.len() {
                    out.push(blank(b[i]));
                    i += 1;
                }
                // a newline ends an unterminated '…' / "…" (never a template literal)
                if c != '`' && b.get(i.wrapping_sub(1)) == Some(&'\n') {
                    break;
                }
            }
            if i < b.len() && b[i] == c {
                out.push(c);
                i += 1;
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

/// `X.compositionName = "Display name"` assignments (the value may start on the next line).
fn composition_names(src: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let b = src.as_bytes();
    let pat = ".compositionName";
    let mut from = 0;
    while let Some(pos) = src[from..].find(pat).map(|p| p + from) {
        from = pos + pat.len();
        // identifier before the dot
        let mut s0 = pos;
        while s0 > 0 && (b[s0 - 1].is_ascii_alphanumeric() || b[s0 - 1] == b'_' || b[s0 - 1] == b'$') {
            s0 -= 1;
        }
        let ident = &src[s0..pos];
        let mut i = from;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b.get(i) != Some(&b'=') || b.get(i + 1) == Some(&b'=') {
            continue;
        }
        i += 1;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let Some(&q) = b.get(i) else { break };
        if !matches!(q, b'"' | b'\'' | b'`') {
            continue;
        }
        if let Some(len) = src[i + 1..].find(q as char) {
            if !ident.is_empty() {
                out.insert(ident.to_string(), src[i + 1..i + 1 + len].to_string());
            }
        }
    }
    out
}

/// Front matter `key: value` pairs (strings and simple `[a, b]` lists), in order.
/// A list's items, split at commas outside quotes: `'banner, enterprise', "x"` is two items, the first
/// with its comma (YAML flow sequences and JS array literals alike).
/// A language component's manifest description and keywords as its doc's `description` and `labels` props, each only
/// when its docs file doesn't set it (legacy reads both from the docs file alone).
fn add_manifest_props(props: &mut Vec<Value>, about: &crate::core_envs::About) {
    let has = |props: &[Value], name: &str| props.iter().any(|p| p["name"] == name);
    if let Some(d) = &about.description {
        if !has(props, "description") {
            props.push(json!({ "name": "description", "value": d }));
        }
    }
    if !about.keywords.is_empty() && !has(props, "labels") {
        props.push(json!({ "name": "labels", "value": about.keywords }));
    }
}

fn split_list(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in s.chars() {
        match (quote, c) {
            (None, '\'' | '"' | '`') => {
                quote = Some(c);
                cur.push(c);
            }
            (Some(q), _) if c == q => {
                quote = None;
                cur.push(c);
            }
            (None, ',') => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

fn frontmatter(src: &str) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    let mut lines = src.lines();
    if lines.next().map(str::trim) != Some("---") {
        return out;
    }
    // YAML: a plain scalar may continue on more-indented lines (folded with spaces)
    let mut joined: Vec<String> = Vec::new();
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        let continues = line.starts_with([' ', '\t']) && !line.trim_start().starts_with('-') && !joined.is_empty();
        if continues {
            let last = joined.last_mut().expect("non-empty");
            if !last.trim_end().ends_with(':') {
                last.push(' ');
            }
            last.push_str(line.trim());
        } else {
            joined.push(line.to_string());
        }
    }
    for line in &joined {
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim();
        let unquote = |s: &str| s.trim().trim_matches(|c| c == '\'' || c == '"').to_string();
        let value = if v.starts_with('[') && v.ends_with(']') {
            Value::Array(split_list(&v[1..v.len() - 1]).iter().map(|s| unquote(s)).filter(|s| !s.is_empty()).map(Value::String).collect())
        } else {
            Value::String(unquote(v))
        };
        out.push((k.trim().to_string(), value));
    }
    out
}

#[cfg(test)]
mod derived_package_name_tests {
    use super::*;

    /// a language component's manifest description and keywords are its doc's description and labels, unless its
    /// docs file's frontmatter sets them
    #[test]
    fn manifest_props_fill_what_the_docs_file_leaves_out() {
        let about = crate::core_envs::About::new(Some("From the manifest"), vec!["a".into(), "b".into()]);
        let mut props = Vec::new();
        add_manifest_props(&mut props, &about);
        assert_eq!(Value::Array(props), json!([{ "name": "description", "value": "From the manifest" }, { "name": "labels", "value": ["a", "b"] }]));
        let mut from_readme = vec![json!({ "name": "description", "value": "From the README" })];
        add_manifest_props(&mut from_readme, &about);
        assert_eq!(Value::Array(from_readme), json!([{ "name": "description", "value": "From the README" }, { "name": "labels", "value": ["a", "b"] }]));
        let mut none = Vec::new();
        add_manifest_props(&mut none, &Default::default());
        assert!(none.is_empty());
    }

    #[test]
    fn only_a_name_bit_derives_is_left_out() {
        let id = ComponentId::new("acme.shop", "ui/button");
        let mut derived = json!({ "packageJson": { "name": "@acme/shop.ui.button", "type": "module" } });
        drop_derived_package_name(&mut derived, &id);
        assert_eq!(derived, json!({ "packageJson": { "type": "module" } }));
        let mut own = json!({ "packageJson": { "name": "@acme/button" } });
        drop_derived_package_name(&mut own, &id);
        assert_eq!(own["packageJson"]["name"], "@acme/button");
    }
}

#[cfg(test)]
mod code_only_tests {
    #[test]
    fn exports_outside_strings_only() {
        let src = "const a = `\nexport function Counter() {}\n`;\n// export const Hidden = 1\nexport const Real = () => null;\n/* export class Nope {} */\nexport function Two() {}\n";
        assert_eq!(super::exported_names(src), vec!["Real".to_string(), "Two".to_string()]);
    }
}

#[cfg(test)]
mod dependency_resolver_tests {
    use super::*;
    use crate::fs_version::OrderedComponentDep;
    use crate::workspace::manifest_deps::OrderedPackageDep;

    fn comp(name: &str, dev: bool, peer_range: Option<&str>) -> OrderedComponentDep {
        OrderedComponentDep { id: ComponentId::new("acme.ui", name), version: "1.0.0".into(), package_name: format!("@acme/ui.{name}"), dev, peer_range: peer_range.map(String::from) }
    }

    /// ComponentDependencyFactory.fromLegacyComponent: runtime, dev, peer components, then the env (an extension
    /// dependency); the packages after them.
    #[test]
    fn components_are_runtime_dev_peer_then_the_env() {
        let mut issues = FsIssues::default();
        issues.ordered.components = vec![comp("button", false, None), comp("theme", false, Some("^1.0.0")), comp("tester", true, None)];
        issues.env_peer_components.push((ComponentId::new("acme.ui", "icon"), "1.0.0".into(), "^1.0.0".into(), "@acme/ui.icon".into(), None, "env".into()));
        issues.ordered.packages.push(OrderedPackageDep { name: "react".into(), version: "^19.0.0".into(), lifecycle: "peer", source: "env".into(), optional: None, hidden: None });
        let env = Some((ComponentId::new("acme.envs", "react-env"), "2.0.0".into()));
        let got: Vec<(String, String)> = dr_dependencies(&issues, env).iter().map(|d| (d["id"].as_str().unwrap().to_string(), d["lifecycle"].as_str().unwrap().to_string())).collect();
        let want = [
            ("acme.ui/button@1.0.0", "runtime"),
            ("acme.ui/tester@1.0.0", "dev"),
            ("acme.ui/icon@1.0.0", "peer"),
            ("acme.ui/theme@1.0.0", "peer"),
            ("acme.envs/react-env@2.0.0", "dev"),
            ("react", "peer"),
        ];
        assert_eq!(got, want.map(|(a, b)| (a.to_string(), b.to_string())));
    }

    /// upsertExtensionData assigns the new data over the loaded one: its keys keep their place, new ones follow.
    #[test]
    fn data_keys_keep_the_previous_versions_order() {
        let old = json!({ "policy": [], "dependencies": [], "packageName": "@acme/ui.button" });
        let data = dep_resolver_data(&old, json!("@acme/ui.button"), vec![], vec![]);
        assert_eq!(data.as_object().unwrap().keys().collect::<Vec<_>>(), ["policy", "dependencies", "packageName"]);
        let new = dep_resolver_data(&Value::Null, json!("@acme/ui.card"), vec![], vec![]);
        assert_eq!(new.as_object().unwrap().keys().collect::<Vec<_>>(), ["packageName", "dependencies", "policy"]);
    }

    /// toLegacyDepsOverrides fills each lifecycle's object in policy order (config first, then the env's own peers
    /// reversed), not sorted.
    #[test]
    fn workspace_protocol_policy_is_recorded_as_a_version() {
        let entry = |name: &str, version: &str| crate::env_policy::PolicyEntry {
            name: name.into(),
            version: version.into(),
            lifecycle: "runtime".into(),
            force: false,
            source: "config".into(),
            optional: None,
            value: None,
            hidden: None,
            force_first: false,
        };
        let deps = vec![
            json!({ "__type": "component", "packageName": "@acme/dough", "version": "1.2.1" }),
            json!({ "__type": "component", "packageName": "@acme/oven", "version": "0.0.0-abc" }),
            json!({ "__type": "component", "packageName": "@acme/money", "version": "69e7c9be269aad813007cea2931a75c9ad99d8d1" }),
        ];
        let policy = [entry("@acme/dough", "workspace:^"), entry("@acme/oven", "workspace:*"), entry("@acme/dough", "workspace:~"), entry("@acme/gone", "workspace:^"), entry("react", "^19.0.0"), entry("@acme/money", "workspace:^")];
        let versions: Vec<String> = record_policy(&policy, &deps).iter().map(|p| p["value"]["version"].as_str().unwrap().to_string()).collect();
        assert_eq!(versions, ["^1.2.1", "0.0.0-abc", "~1.2.1", "^19.0.0", "^0.0.0-69e7c9be269aad813007cea2931a75c9ad99d8d1"]);
    }

    #[test]
    fn overrides_follow_the_policy_order() {
        let mut ov: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (n, v) in [("react", "19.0.0"), ("@acme/docs-app", "^0.0.5"), ("vite", "^5.3.5")] {
            ov.entry("dependencies".into()).or_default().insert(n.into(), v.into());
        }
        let order: Vec<(String, String)> = ["@acme/docs-app", "vite", "react"].iter().map(|n| ("dependencies".to_string(), n.to_string())).collect();
        let out = ordered_overrides(&ov, &order);
        assert_eq!(out["dependencies"].as_object().unwrap().keys().collect::<Vec<_>>(), ["@acme/docs-app", "vite", "react"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_front_matter_and_exports() {
        let folded = frontmatter("---\ndescription:\n  Renders a Blog that contains routes\n  and posts.\nlabels: [\"blog\"]\n---\n");
        assert_eq!(folded[0], ("description".into(), json!("Renders a Blog that contains routes and posts.")));
        let fm = frontmatter("---\ndescription: 'Cards are containers.'\nlabels: ['Containers', 'Base card']\n---\n# hi");
        assert_eq!(fm[0], ("description".into(), json!("Cards are containers.")));
        assert_eq!(fm[1], ("labels".into(), json!(["Containers", "Base card"])));
        // a quoted item keeps its comma, as YAML reads it
        let one = frontmatter("---\nlabels: ['banner, enterprise']\n---\n");
        assert_eq!(one[0], ("labels".into(), json!(["banner, enterprise"])));
        let mixed = frontmatter("---\nlabels: [a, 'b, c', \"d\"]\n---\n");
        assert_eq!(mixed[0], ("labels".into(), json!(["a", "b, c", "d"])));
        assert_eq!(exported_names("export const A = 1;\nexport function B() {}\nconst c = 2;\nexport type T = {};"), vec!["A", "B"]);
    }

    /// #240: re-exports and export clauses are exports, as legacy's TypeScriptParser.getExports lists them.
    #[test]
    fn exported_names_include_re_exports_like_legacy() {
        assert_eq!(exported_names("export { Basic } from './basic-composition';\n"), vec!["Basic"]);
        let src = "import { X } from './x';\nconst Local = () => null;\nexport {\n  Local,\n  X as Renamed, // a comment\n  type T,\n  default as FromDefault,\n  Y as default,\n} from './y';\nexport type { OnlyType } from './t';\nexport * as ns from './ns';\nexport * from './all';\nexport{Tight}\n";
        assert_eq!(exported_names(src), vec!["Local", "Renamed", "T", "FromDefault", "OnlyType", "ns", "Tight"]);
        let decls = "export default function Named() {}\nexport default class extends Base {}\nexport async function Later() {}\nexport function* gen() {}\nexport abstract class Shape {}\nexport declare const D: number;\nexport const enum E { A }\nexport enum F { B }\nexport interface I {}\nexport default Thing;\nexport const { a, b } = obj;\nexport let first = 1, second = 2;\nexporter();\n";
        assert_eq!(exported_names(decls), vec!["Named", "Later", "gen", "Shape", "D", "first"]);
        // a clause inside a string or comment isn't one
        assert!(exported_names("const s = `\nexport { Hidden } from './h'\n`;\n/* export * as no from './n' */\n").is_empty());
    }
}
