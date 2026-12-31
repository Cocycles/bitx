//! Cargo crates as components: until a Rust env exists, their install and compile are Cargo's own
//! (`cargo fetch`, `cargo build -p …`), run once for the whole workspace.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

/// The crate's `[package] name` when `dir` holds a Cargo package.
pub fn crate_name(dir: &Path) -> Option<String> {
    let src = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let v: toml::Value = toml::from_str(&src).ok()?;
    v.get("package")?.get("name")?.as_str().map(String::from)
}

/// The crates the root's `[patch]` points at in the repository that aren't workspace members (rootDirs, normalized):
/// vendored copies of other people's crates (bitx's `vendor/layout-rs`). They're components - builds use them - but
/// their version is upstream's: a tag never bumps or writes it.
pub fn vendored_dirs(root: &Path) -> std::collections::HashSet<String> {
    let Some(v) = std::fs::read_to_string(root.join("Cargo.toml")).ok().and_then(|s| toml::from_str::<toml::Value>(&s).ok()) else { return Default::default() };
    let members: Vec<String> = v.get("workspace").and_then(|w| w.get("members")).and_then(|m| m.as_array()).into_iter().flatten().filter_map(|m| m.as_str()).map(crate::core_envs::normalize).collect();
    let mut out = std::collections::HashSet::new();
    for (_, reg) in v.get("patch").and_then(|p| p.as_table()).into_iter().flatten() {
        for (_, spec) in reg.as_table().into_iter().flatten() {
            if let Some(p) = spec.get("path").and_then(|p| p.as_str()) {
                let dir = crate::core_envs::normalize(p);
                // (a member it also patches isn't a vendored copy; a glob member covering it either)
                let member = members.iter().any(|m| *m == dir || m.strip_suffix("/*").is_some_and(|b| dir.rsplit_once('/').is_some_and(|(parent, _)| parent == b)));
                if !member {
                    out.insert(dir);
                }
            }
        }
    }
    out
}

/// Whether `dir`'s Cargo.toml declares a package (a `[package]` table) - not only a workspace.
pub fn is_package(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("Cargo.toml")).is_ok_and(|s| s.lines().any(|l| l.trim_start().starts_with("[package]")))
}

/// What the crate says about itself (`[package] description`, `keywords`, inherited from `[workspace.package]` as
/// cargo does): its doc props.
pub fn crate_about(root: &Path, dir: &Path) -> crate::core_envs::About {
    let ws_root = cargo_workspace_root(dir).unwrap_or_else(|| root.to_path_buf());
    let Some(m) = resolved_manifest(&ws_root, dir).and_then(|s| toml::from_str::<toml::Table>(&s).ok()) else { return Default::default() };
    let Some(pkg) = m.get("package") else { return Default::default() };
    crate::core_envs::About::new(pkg.get("description").and_then(|d| d.as_str()), crate::core_envs::toml_strings(pkg.get("keywords")))
}

/// The Cargo workspace the crate in `dir` belongs to, as cargo finds it: the `package.workspace` path its manifest
/// names, else the nearest directory up from it (itself included) whose Cargo.toml has a `[workspace]` listing it
/// among its members (globs) and not excluding it. None when it's in no workspace.
pub fn cargo_workspace_root(dir: &Path) -> Option<std::path::PathBuf> {
    let read = |d: &Path| std::fs::read_to_string(d.join("Cargo.toml")).ok().and_then(|s| toml::from_str::<toml::Table>(&s).ok());
    let own = read(dir)?;
    if let Some(p) = own.get("package").and_then(|p| p.get("workspace")).and_then(|w| w.as_str()) {
        return Some(dir.join(p));
    }
    for d in dir.ancestors() {
        let Some(ws) = read(d).and_then(|m| m.get("workspace").cloned()) else { continue };
        let rel = dir.strip_prefix(d).ok()?.to_string_lossy().replace('\\', "/");
        if rel.is_empty() {
            return Some(d.to_path_buf());
        }
        let globs = |k: &str| -> globset::GlobSet {
            let mut b = globset::GlobSetBuilder::new();
            for m in ws.get(k).and_then(|m| m.as_array()).into_iter().flatten().filter_map(|m| m.as_str()) {
                if let Ok(g) = globset::GlobBuilder::new(m.trim_start_matches("./").trim_end_matches('/')).literal_separator(true).build() {
                    b.add(g);
                }
            }
            b.build().unwrap_or_else(|_| globset::GlobSet::empty())
        };
        if globs("members").is_match(&rel) && !globs("exclude").is_match(&rel) {
            return Some(d.to_path_buf());
        }
    }
    None
}

/// The crate in `dir`'s Cargo.toml as it builds outside the workspace: what it inherits from the root's
/// `[workspace]` written in (`version.workspace = true` → the root's `[workspace.package] version`; a dependency's
/// `workspace = true` → the root's `[workspace.dependencies]` entry, its features merged and its path made relative
/// to the crate; `[lints] workspace = true` → the root's `[workspace.lints]`) - what `cargo package` does. None when
/// it can't be read; its own text when it inherits nothing.
pub fn resolved_manifest(root: &Path, dir: &Path) -> Option<String> {
    let src = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let mut m: toml::Table = toml::from_str(&src).ok()?;
    let ws: toml::Table = std::fs::read_to_string(root.join("Cargo.toml")).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default();
    let ws = ws.get("workspace").and_then(|w| w.as_table()).cloned().unwrap_or_default();
    if !resolve_inherited(&mut m, &ws, dir.strip_prefix(root).unwrap_or(dir)) {
        return Some(src);
    }
    toml::to_string(&m).ok()
}

/// A manifest's inherited values written in from its workspace's `[workspace]` table (`ws`; the crate at `rel_dir` from
/// the workspace root) - see [`resolved_manifest`]. Whether anything was.
fn resolve_inherited(m: &mut toml::Table, ws: &toml::Table, rel_dir: &Path) -> bool {
    let inherits = |v: &toml::Value| v.as_table().is_some_and(|t| t.get("workspace").and_then(|w| w.as_bool()) == Some(true));
    let mut changed = false;
    if let Some(pkg) = m.get_mut("package").and_then(|p| p.as_table_mut()) {
        let wpkg = ws.get("package").and_then(|p| p.as_table());
        for (k, v) in pkg.iter_mut() {
            if inherits(v) {
                if let Some(x) = wpkg.and_then(|w| w.get(k)) {
                    *v = x.clone();
                    changed = true;
                }
            }
        }
    }
    let wdeps = ws.get("dependencies").and_then(|d| d.as_table()).cloned().unwrap_or_default();
    let resolve_table = |t: &mut toml::Table, changed: &mut bool| {
        for (name, spec) in t.iter_mut() {
            if !inherits(spec) {
                continue;
            }
            let Some(base) = wdeps.get(name) else { continue };
            let mut out: toml::Table = match base {
                toml::Value::String(v) => [("version".to_string(), toml::Value::String(v.clone()))].into_iter().collect(),
                toml::Value::Table(t) => t.clone(),
                _ => continue,
            };
            // the crate's own settings: features add to the workspace's, optional and default-features are its
            let own = spec.as_table().cloned().unwrap_or_default();
            if let Some(f) = own.get("features").and_then(|f| f.as_array()) {
                let mut all: Vec<toml::Value> = out.get("features").and_then(|f| f.as_array()).cloned().unwrap_or_default();
                for x in f {
                    if !all.contains(x) {
                        all.push(x.clone());
                    }
                }
                out.insert("features".into(), toml::Value::Array(all));
            }
            for k in ["optional", "default-features", "package"] {
                if let Some(v) = own.get(k) {
                    out.insert(k.into(), v.clone());
                }
            }
            // a path in the root's table is the root's: relative to the crate here
            if let Some(p) = out.get("path").and_then(|p| p.as_str()).map(String::from) {
                out.insert("path".into(), toml::Value::String(relative_path(rel_dir, Path::new(&p))));
            }
            *spec = toml::Value::Table(out);
            *changed = true;
        }
    };
    for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(t) = m.get_mut(k).and_then(|t| t.as_table_mut()) {
            resolve_table(t, &mut changed);
        }
    }
    if let Some(targets) = m.get_mut("target").and_then(|t| t.as_table_mut()) {
        for (_, target) in targets.iter_mut() {
            for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(t) = target.get_mut(k).and_then(|t| t.as_table_mut()) {
                    resolve_table(t, &mut changed);
                }
            }
        }
    }
    if m.get("lints").is_some_and(inherits) {
        if let Some(l) = ws.get("lints") {
            m.insert("lints".into(), l.clone());
            changed = true;
        }
    }
    changed
}

/// What a crate takes from its workspace root besides inheritance: the root Cargo.toml's `[patch]` (crates replaced
/// workspace-wide - a git fork, a vendored copy) and `[profile.*]` (how it's compiled), as a TOML text for the
/// generated workspace of an isolated build; None when the root has neither. A `[patch]` path is the root's (a
/// folder no crate owns): laying it out needs that folder (see `lay_out_from_versions`).
pub fn workspace_config(root: &Path) -> Option<String> {
    let m: toml::Table = toml::from_str(&std::fs::read_to_string(root.join("Cargo.toml")).ok()?).ok()?;
    let mut out = toml::Table::new();
    for k in ["patch", "profile"] {
        if let Some(v) = m.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    (!out.is_empty()).then(|| toml::to_string(&out).ok()).flatten()
}

/// A resolved manifest for a version's graph: without its own `[package] version` (the Version says which, as the
/// graph's root does - consecutive versions with the same dependencies share one graph; sign writes it back), and with
/// each path dependency's `version` requirement pinned to the version its crate gets (`dir_versions`: rootDir →
/// version), so the crates laid out together for an isolated build agree.
pub fn at_versions(manifest: &str, crate_dir: &str, dir_versions: &std::collections::HashMap<String, String>, vendored: bool) -> String {
    let Ok(mut m) = toml::from_str::<toml::Table>(manifest) else { return manifest.to_string() };
    // (a snap's version is a hash, not one Cargo takes: only a tag's is written)
    let semver = |v: &str| crate::semver::Semver::parse(v).is_some();
    // (a vendored crate keeps upstream's version: its Bit version is never its Cargo version)
    if !vendored {
        if let Some(pkg) = m.get_mut("package").and_then(|p| p.as_table_mut()) {
            pkg.remove("version");
        }
    }
    let base = Path::new(crate_dir);
    let pin = |t: &mut toml::Table| {
        for (_, spec) in t.iter_mut() {
            let Some(spec) = spec.as_table_mut() else { continue };
            let Some(p) = spec.get("path").and_then(|p| p.as_str()) else { continue };
            let dir = crate::core_envs::normalize(&base.join(p).to_string_lossy());
            if let Some(v) = dir_versions.get(&dir).filter(|v| semver(v)) {
                spec.insert("version".into(), toml::Value::String(format!("={v}")));
            }
        }
    };
    for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(t) = m.get_mut(k).and_then(|t| t.as_table_mut()) {
            pin(t);
        }
    }
    toml::to_string(&m).unwrap_or_else(|_| manifest.to_string())
}

/// Crates laid out from their versions for an isolated build (bitx sign): each at `<out>/<crate name>`, its files
/// as its version holds them and its manifest as its version's graph recorded it (`manifests`), its own version
/// written back and each path dependency pointed at its crate's new folder; the workspace crates their graphs name
/// laid out with them; a workspace `Cargo.toml` of exactly these crates and a `Cargo.lock` from the graphs.
pub struct LaidOut {
    pub dir: std::path::PathBuf,
    /// (component, its crate's name) for each target
    pub targets: Vec<(crate::models::ComponentId, String)>,
    /// every package the versions' graphs locked (`name version`): what cargo may keep of the lock
    pub locked: std::collections::BTreeSet<String>,
}

impl LaidOut {
    /// Why the crate `krate` can't be packaged, when it can't: a dependency (not a dev one) straight from git with no
    /// version - no registry takes a crate like that (cargo package refuses it), though it builds and tests.
    pub fn unpackable(&self, krate: &str) -> Option<String> {
        let m: toml::Table = toml::from_str(&std::fs::read_to_string(self.dir.join(krate).join("Cargo.toml")).ok()?).ok()?;
        let mut tables: Vec<&toml::Table> = ["dependencies", "build-dependencies"].iter().filter_map(|k| m.get(*k)?.as_table()).collect();
        for t in m.get("target").and_then(|t| t.as_table()).into_iter().flat_map(|t| t.values()) {
            tables.extend(["dependencies", "build-dependencies"].iter().filter_map(|k| t.get(*k)?.as_table()));
        }
        let git: Vec<&str> = tables.iter().flat_map(|t| t.iter()).filter(|(_, s)| s.get("git").is_some() && s.get("version").is_none()).map(|(n, _)| n.as_str()).collect();
        (!git.is_empty()).then(|| format!("not packaged: it depends on crates from git with no version ({}), which no registry takes", git.join(", ")))
    }

    /// The packages cargo's lock has now that no version's graph recorded (after a `cargo fetch` pruned it to what
    /// these crates use - a workspace's lock records edges for features other crates turn on): a build that needs one
    /// isn't the one the versions recorded.
    pub fn unrecorded(&self) -> Vec<String> {
        let Some(lock) = std::fs::read_to_string(self.dir.join("Cargo.lock")).ok().and_then(|s| toml::from_str::<toml::Value>(&s).ok()) else { return vec!["Cargo.lock (unreadable)".into()] };
        lock.get("package")
            .and_then(|p| p.as_array())
            .into_iter()
            .flatten()
            .filter_map(|p| Some(format!("{} {}", p.get("name")?.as_str()?, p.get("version")?.as_str()?)))
            .filter(|p| !self.locked.contains(p))
            .collect()
    }
}

/// `targets`: (component, Version hash). A workspace crate a graph names must be in `repo` (sign imports them).
pub fn lay_out_from_versions(repo: &crate::repo::Repository, targets: &[(crate::models::ComponentId, String)], out: &Path) -> Result<LaidOut> {
    use crate::models::{ComponentId, ModelComponent, Version};
    let _ = std::fs::remove_dir_all(out);
    std::fs::create_dir_all(out)?;
    // purl → node, every graph's packages; each laid-out crate: (name, version)
    let mut packages: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    let mut crates: BTreeMap<String, String> = BTreeMap::new();
    let mut laid_targets = Vec::new();
    // the root Cargo.toml's [patch] and [profile], as the first target's graph recorded them
    let mut workspace_cfg: Option<String> = None;
    let mut todo: Vec<(ComponentId, String, bool)> = targets.iter().map(|(id, h)| (id.clone(), h.clone(), true)).collect();
    // version hash → its crate's name, once laid out (a target another target's graph named first is laid out once,
    // and still a target)
    let mut seen: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    while let Some((id, hash, is_target)) = todo.pop() {
        if let Some(name) = seen.get(&hash) {
            if is_target && !laid_targets.iter().any(|(t, _): &(ComponentId, String)| *t == id) {
                laid_targets.push((id.clone(), name.clone()));
            }
            continue;
        }
        let v = Version::load(repo, &hash)?.ok_or_else(|| anyhow::anyhow!("version {hash} of {id} isn't in the scope"))?;
        let graph_ref = v.value["dependenciesGraphRef"].as_str().ok_or_else(|| anyhow::anyhow!("{id}: its version has no dependency graph (tag it again with this bitx)"))?;
        let graph = repo.load_required(graph_ref)?.json_value()?;
        if is_target && workspace_cfg.is_none() {
            workspace_cfg = graph["workspace"]["Cargo.toml"].as_str().map(String::from);
        }
        let manifest = graph["manifests"]["Cargo.toml"].as_str().ok_or_else(|| anyhow::anyhow!("{id}: its version didn't record its Cargo.toml (tag it again with this bitx)"))?;
        let mut m: toml::Table = toml::from_str(manifest)?;
        member_of_generated_workspace(&mut m);
        let name = m.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str()).map(String::from).ok_or_else(|| anyhow::anyhow!("{id}: its recorded Cargo.toml names no package"))?;
        // its version: the tag's; a snap's (on a lane) is legacy's package version of a snap, `0.0.0-<hash>` - the hash
        // itself isn't one Cargo takes
        let model = ModelComponent::load(repo, &id)?;
        let version = model.as_ref().and_then(|m| m.tag_of(&hash)).filter(|t| crate::semver::Semver::parse(t).is_some()).unwrap_or_else(|| snap_version(&hash));
        // (a vendored crate's recorded manifest keeps upstream's version; anyone else's gets its tag's back)
        let version = match m.get("package").and_then(|p| p.get("version")).and_then(|v| v.as_str()) {
            Some(own) => own.to_string(),
            None => {
                if let Some(pkg) = m.get_mut("package").and_then(|p| p.as_table_mut()) {
                    pkg.insert("version".into(), toml::Value::String(version.clone()));
                }
                version
            }
        };
        // path dependencies: at their crates' folders here (`../<crate>`)
        let point = |t: &mut toml::Table| {
            for (key, spec) in t.iter_mut() {
                let Some(spec) = spec.as_table_mut() else { continue };
                if spec.contains_key("path") {
                    let krate = spec.get("package").and_then(|p| p.as_str()).unwrap_or(key).to_string();
                    spec.insert("path".into(), toml::Value::String(format!("../{krate}")));
                }
            }
        };
        for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(t) = m.get_mut(k).and_then(|t| t.as_table_mut()) {
                point(t);
            }
        }
        if let Some(targets) = m.get_mut("target").and_then(|t| t.as_table_mut()) {
            for (_, t) in targets.iter_mut() {
                for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    if let Some(t) = t.get_mut(k).and_then(|t| t.as_table_mut()) {
                        point(t);
                    }
                }
            }
        }
        let dir = out.join(&name);
        for f in v.files() {
            if f.relative_path == "Cargo.toml" || f.relative_path == "Cargo.lock" {
                continue;
            }
            let p = dir.join(&f.relative_path);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&p, repo.load_required(&f.hash)?.body)?;
        }
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("Cargo.toml"), toml::to_string(&m)?)?;
        crates.insert(name.clone(), version.clone());
        seen.insert(hash.clone(), name.clone());
        if is_target {
            laid_targets.push((id.clone(), name.clone()));
        }
        // the graph's packages (its own node at this version), and the workspace crates it names, laid out too
        let root = graph["root"].as_str().unwrap_or_default().to_string();
        for (purl, node) in graph["packages"].as_object().into_iter().flatten() {
            let purl = if *purl == root { format!("{root}@{version}") } else { cargo_purl(purl) };
            packages.entry(purl).or_insert_with(|| node.clone());
            if let Some(c) = node["component"].as_str().filter(|c| c.contains('@')) {
                let (cid, ver) = ComponentId::parse(c);
                let Some(ver) = ver else { continue };
                let model = ModelComponent::load(repo, &cid)?.ok_or_else(|| anyhow::anyhow!("{id} depends on {c}, which isn't in the scope"))?;
                let h = model.resolve(&ver).ok_or_else(|| anyhow::anyhow!("{id} depends on {c}, whose version isn't in the scope"))?;
                todo.push((model.id(), h, false));
            }
        }
    }
    // each path dependency on a laid-out crate requires the version it has here (a snap's `0.0.0-<hash>` meets no
    // requirement the repository wrote)
    for (name, _) in &crates {
        let file = out.join(name).join("Cargo.toml");
        let mut m: toml::Table = toml::from_str(&std::fs::read_to_string(&file)?)?;
        let mut changed = false;
        let mut pin = |t: &mut toml::Table| {
            for (key, spec) in t.iter_mut() {
                let Some(spec) = spec.as_table_mut() else { continue };
                if !spec.contains_key("path") {
                    continue;
                }
                let krate = spec.get("package").and_then(|p| p.as_str()).unwrap_or(key).to_string();
                if let Some(v) = crates.get(&krate) {
                    let req = toml::Value::String(format!("={v}"));
                    if spec.get("version") != Some(&req) {
                        spec.insert("version".into(), req);
                        changed = true;
                    }
                }
            }
        };
        for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(t) = m.get_mut(k).and_then(|t| t.as_table_mut()) {
                pin(t);
            }
        }
        if let Some(targets) = m.get_mut("target").and_then(|t| t.as_table_mut()) {
            for (_, t) in targets.iter_mut() {
                for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    if let Some(t) = t.get_mut(k).and_then(|t| t.as_table_mut()) {
                        pin(t);
                    }
                }
            }
        }
        if changed {
            std::fs::write(&file, toml::to_string(&m)?)?;
        }
    }
    // the workspace: exactly these crates, with what the root's own Cargo.toml set for them (`[patch]`,
    // `[profile]`); a `[patch]` path is a folder of the root no crate owns, not versioned yet: said so, by path
    let members: Vec<String> = crates.keys().cloned().collect();
    let mut ws = format!("[workspace]\nresolver = \"2\"\nmembers = [{}]\n", members.iter().map(|m| format!("\"{m}\"")).collect::<Vec<_>>().join(", "));
    if let Some(cfg) = workspace_cfg.as_deref().and_then(|c| toml::from_str::<toml::Table>(c).ok()) {
        let mut cfg = cfg;
        let mut needs: Vec<String> = Vec::new();
        if let Some(patch) = cfg.get_mut("patch").and_then(|p| p.as_table_mut()) {
            for (_, reg) in patch.iter_mut() {
                let Some(reg) = reg.as_table_mut() else { continue };
                reg.retain(|name, spec| {
                    let Some(p) = spec.get("path").and_then(|p| p.as_str()).map(String::from) else { return true };
                    let used = packages.keys().any(|k| k.strip_prefix("pkg:cargo/").is_some_and(|r| r.rsplit_once('@').is_some_and(|(n, _)| n == name)));
                    // a crate of the repository (a vendored one, a component like the members): laid out here, at its
                    // own folder
                    if crates.contains_key(name) {
                        if let Some(t) = spec.as_table_mut() {
                            t.insert("path".into(), toml::Value::String(name.to_string()));
                        }
                        return true;
                    }
                    if used {
                        needs.push(format!("{name} (from {p})"));
                    }
                    false
                });
            }
        }
        if !needs.is_empty() {
            anyhow::bail!("the build replaces crates with folders of its repository that aren't components: {}", needs.join(", "));
        }
        ws.push('\n');
        ws.push_str(&toml::to_string(&cfg)?);
    }
    std::fs::write(out.join("Cargo.toml"), ws)?;
    std::fs::write(out.join("Cargo.lock"), lockfile(&packages, &crates))?;
    let locked = packages.keys().filter_map(|p| p.strip_prefix("pkg:cargo/")?.rsplit_once('@').map(|(n, v)| format!("{n} {v}"))).collect();
    Ok(LaidOut { dir: out.to_path_buf(), targets: laid_targets, locked })
}

/// The crates at `dirs` (workspace-relative) laid out together in one isolated Cargo workspace under `out`, from the
/// working tree - what `bitx build` builds, as sign lays them out from their versions: each crate (and every workspace
/// crate they depend on by path) with its files and its Cargo.toml as it builds outside the repository (workspace
/// inheritance resolved, path dependencies at their folders here), the root's `[patch]` and `[profile]` (a path patch
/// at its crate's folder here when it's laid out too, else its folder in the repository), and the repository's lock.
pub fn lay_out_from_tree(root: &Path, dirs: &[String], out: &Path) -> Result<LaidOut> {
    std::fs::create_dir_all(out)?;
    // the closure over path dependencies: dir → crate name
    let mut todo: Vec<String> = dirs.to_vec();
    let mut laid: BTreeMap<String, String> = BTreeMap::new();
    while let Some(dir) = todo.pop() {
        if laid.contains_key(&dir) {
            continue;
        }
        let name = crate_name(&root.join(&dir)).with_context(|| format!("{dir} is not a Cargo package"))?;
        let manifest: toml::Table = toml::from_str(&std::fs::read_to_string(root.join(&dir).join("Cargo.toml"))?)?;
        todo.extend(path_deps(&manifest, root, &dir));
        laid.insert(dir, name);
    }
    // each laid-out crate's version (its own, workspace inheritance resolved): a path dependency on it pins it, as
    // packaging needs (cargo package refuses a path dependency without a version)
    let versions: BTreeMap<String, String> = laid
        .iter()
        .filter_map(|(dir, name)| {
            let m: toml::Table = toml::from_str(&resolved_manifest(root, &root.join(dir)).or_else(|| std::fs::read_to_string(root.join(dir).join("Cargo.toml")).ok())?).ok()?;
            Some((name.clone(), m.get("package")?.get("version")?.as_str()?.to_string()))
        })
        .collect();
    for (dir, name) in &laid {
        let cap = out.join(name);
        // fresh sources each time (no target/ here: the build's target directory is the repository's)
        let _ = std::fs::remove_dir_all(&cap);
        copy_package(&root.join(dir), &cap)?;
        let resolved = resolved_manifest(root, &root.join(dir)).unwrap_or(std::fs::read_to_string(root.join(dir).join("Cargo.toml"))?);
        let mut m: toml::Table = toml::from_str(&resolved)?;
        // (a crate is a member of the laid-out workspace: a workspace table of its own would be a second root - a root
        // crate's, a fuzz crate's - and the root's [patch] / [profile] are the laid-out workspace's below)
        // (a fuzz crate's own `[workspace] members = ["."]` too: every laid-out crate is a member of that one)
        m.remove("workspace");
        if dir == "." {
            for k in ["patch", "profile"] {
                m.remove(k);
            }
        }
        let point = |t: &mut toml::Table| {
            for (key, spec) in t.iter_mut() {
                let Some(spec) = spec.as_table_mut() else { continue };
                let Some(p) = spec.get("path").and_then(|p| p.as_str()).map(String::from) else { continue };
                let target = normalize(&root.join(dir).join(&p), root).and_then(|rel| laid.get(&rel).cloned()).unwrap_or_else(|| spec.get("package").and_then(|x| x.as_str()).unwrap_or(key).to_string());
                spec.insert("path".into(), toml::Value::String(format!("../{target}")));
                if !spec.contains_key("version") {
                    if let Some(v) = versions.get(&target) {
                        spec.insert("version".into(), toml::Value::String(format!("={v}")));
                    }
                }
            }
        };
        for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(t) = m.get_mut(k).and_then(|t| t.as_table_mut()) {
                point(t);
            }
        }
        if let Some(targets) = m.get_mut("target").and_then(|t| t.as_table_mut()) {
            for (_, t) in targets.iter_mut() {
                for k in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    if let Some(t) = t.get_mut(k).and_then(|t| t.as_table_mut()) {
                        point(t);
                    }
                }
            }
        }
        std::fs::write(cap.join("Cargo.toml"), toml::to_string(&m)?)?;
    }
    // the workspace: these crates, and the root's [patch] / [profile]
    let names: Vec<&String> = laid.values().collect();
    let mut ws = format!("[workspace]\nresolver = \"2\"\nmembers = [{}]\n", names.iter().map(|m| format!("\"{m}\"")).collect::<Vec<_>>().join(", "));
    let root_manifest: toml::Table = std::fs::read_to_string(root.join("Cargo.toml")).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default();
    let mut cfg = toml::Table::new();
    for k in ["patch", "profile"] {
        let Some(v) = root_manifest.get(k) else { continue };
        let mut v = v.clone();
        if k == "patch" {
            for (_, reg) in v.as_table_mut().into_iter().flatten() {
                for (_, spec) in reg.as_table_mut().into_iter().flatten() {
                    let Some(spec) = spec.as_table_mut() else { continue };
                    let Some(p) = spec.get("path").and_then(|p| p.as_str()).map(String::from) else { continue };
                    let target = match normalize(&root.join(&p), root).and_then(|rel| laid.get(&rel).cloned()) {
                        Some(name) => name,
                        None => root.join(&p).to_string_lossy().replace('\\', "/"),
                    };
                    spec.insert("path".into(), toml::Value::String(target));
                }
            }
        }
        cfg.insert(k.into(), v);
    }
    if !cfg.is_empty() {
        ws.push('\n');
        ws.push_str(&toml::to_string(&cfg)?);
    }
    std::fs::write(out.join("Cargo.toml"), ws)?;
    if let Ok(lock) = std::fs::read(root.join("Cargo.lock")) {
        std::fs::write(out.join("Cargo.lock"), lock)?;
    }
    let targets = dirs.iter().filter_map(|d| laid.get(d).map(|n| (crate::models::ComponentId::new("", n), n.clone()))).collect();
    Ok(LaidOut { dir: out.to_path_buf(), targets, locked: Default::default() })
}

/// The target directory cargo builds the workspace at `root` into (CARGO_TARGET_DIR, `.cargo/config.toml`'s
/// `build.target-dir`, else `target/`): where an isolated build in a repository reuses what's compiled already.
pub fn target_dir(root: &Path) -> std::path::PathBuf {
    let out = Command::new("cargo").args(["metadata", "--format-version", "1", "--no-deps"]).current_dir(root).stderr(std::process::Stdio::null()).output();
    out.ok()
        .filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
        .and_then(|v| v["target_directory"].as_str().map(std::path::PathBuf::from))
        .unwrap_or_else(|| root.join("target"))
}

/// The .bitmap / bit.lock flag of a crate an import wrote into this workspace: its Cargo.toml may be built here
/// ([`built_here`]); a crate of the repository's own never is (a path it moved is its change).
pub const IMPORTED_CRATE: &str = "importedCrate";

/// Whether a workspace entry is a crate an import wrote ([`IMPORTED_CRATE`]).
pub fn is_imported_crate(entry: &serde_json::Value) -> bool {
    entry.get(IMPORTED_CRATE) == Some(&serde_json::Value::Bool(true))
}

/// Whether the crate at `dir` may have its Cargo.toml read as built here ([`built_here`]): only when marked imported.
/// Without the mark (legacy Bit writes .bitmap entries back without it) a crate is read as it is - never guessed from
/// its recorded Cargo.toml: a standalone nested crate of a repository's own (cargo-fuzz's `fuzz/`, an empty
/// `[workspace]` opting out) records `[workspace]` too, and a user's edit to it must read as one. An imported crate whose
/// mark was lost reads modified until it's imported again with bitx.
pub fn may_be_built_here(entry: &serde_json::Value, _recorded: &[u8], _dir: &str) -> bool {
    is_imported_crate(entry)
}

/// A crate's recorded Cargo.toml (`recorded`) as it builds at `dir` in this workspace (`crate_dirs`: each tracked
/// crate's name and folder), derived from it alone - what an import writes, and what status and snap compare with:
/// its own `[workspace]` tables out when it isn't this workspace's root (it's a member of the root's), and each path
/// dependency pointed at its crate's folder here when it points elsewhere. Text edits only; the rest as written. With
/// what was rewritten, for a note.
pub fn built_here(recorded: &str, dir: &str, crate_dirs: &[(String, String)]) -> (String, Vec<String>) {
    let Ok(own) = toml::from_str::<toml::Table>(recorded) else { return (recorded.to_string(), Vec::new()) };
    let mut text = recorded.to_string();
    let mut rewrote = Vec::new();
    let is_root = crate::core_envs::normalize(dir) == ".";
    if own.contains_key("workspace") && !is_root {
        text = without_workspace_tables(&text);
        rewrote.push("its own [workspace] (it's a member of this one)".to_string());
    }
    for (krate, old, new) in repointed(&own, dir, crate_dirs) {
        text = with_path(&text, &old, &new);
        rewrote.push(format!("the path of {krate}"));
    }
    (text, rewrote)
}

/// The path dependencies of a manifest at `dir` pointing where their crate isn't here: (crate, its path, the path to
/// its folder here).
fn repointed(own: &toml::Table, dir: &str, crate_dirs: &[(String, String)]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for (krate, path) in crate::import_native::path_deps(own) {
        let Some((_, target)) = crate_dirs.iter().find(|(n, _)| *n == krate) else { continue };
        if crate::import_native::join_relative(dir, &path).as_deref() == Some(target.as_str()) || out.iter().any(|(_, o, _): &(String, String, String)| *o == path) {
            continue;
        }
        out.push((krate, path, crate::import_native::relative(dir, target)));
    }
    out
}

/// Whether a crate's Cargo.toml here (`fs`) is exactly its recorded one built here ([`built_here`]) - nothing else
/// changed, a comment or formatting neither: not a modification of the crate.
pub fn is_built_here(recorded: &[u8], fs: &[u8], dir: &str, crate_dirs: &[(String, String)]) -> bool {
    let (Ok(rec), Ok(here)) = (std::str::from_utf8(recorded), std::str::from_utf8(fs)) else { return false };
    let eol = |s: &str| s.replace("\r\n", "\n");
    let (expected, rewrote) = built_here(rec, dir, crate_dirs);
    !rewrote.is_empty() && eol(&expected) == eol(here)
}

/// A crate's Cargo.toml edited here (`fs`) as its repository would have it, for a snap to record: what [`built_here`]
/// rewrote of its recorded one (`recorded`) undone - each path dependency pointed back where it was, its `[workspace]`
/// tables back (at the end) when it has none here - its edits kept.
pub fn as_recorded(fs: &str, recorded: &str, dir: &str, crate_dirs: &[(String, String)]) -> String {
    let Ok(own) = toml::from_str::<toml::Table>(recorded) else { return fs.to_string() };
    let mut text = fs.to_string();
    for (_, old, new) in repointed(&own, dir, crate_dirs) {
        text = with_path(&text, &new, &old);
    }
    let here_has_workspace = toml::from_str::<toml::Table>(fs).is_ok_and(|t| t.contains_key("workspace"));
    if own.contains_key("workspace") && !here_has_workspace && crate::core_envs::normalize(dir) != "." {
        let tables = workspace_tables(recorded);
        if !tables.trim().is_empty() {
            text = format!("{}\n\n{}\n", text.trim_end(), tables.trim());
        }
    }
    text
}

/// A Cargo.toml's `[workspace]` and `[workspace.*]` tables, as text.
fn workspace_tables(src: &str) -> String {
    let mut out = String::new();
    let mut keep = false;
    for line in src.split_inclusive('\n') {
        let t = line.trim_start();
        if t.starts_with('[') {
            let name = t.trim_start_matches('[').split(']').next().unwrap_or("").trim();
            keep = name == "workspace" || name.starts_with("workspace.");
        }
        if keep {
            out.push_str(line);
        }
    }
    out
}

/// A Cargo.toml without its `[workspace]` and `[workspace.*]` tables, as text (the rest as written).
pub(crate) fn without_workspace_tables(src: &str) -> String {
    let mut out = String::new();
    let mut skip = false;
    for line in src.split_inclusive('\n') {
        let t = line.trim_start();
        if t.starts_with('[') {
            let name = t.trim_start_matches('[').split(']').next().unwrap_or("").trim();
            skip = name == "workspace" || name.starts_with("workspace.");
        }
        if !skip {
            out.push_str(line);
        }
    }
    let trimmed = out.trim_end();
    format!("{trimmed}\n")
}

/// A Cargo.toml with each `path = "<old>"` set to `new`, as text.
pub(crate) fn with_path(src: &str, old: &str, new: &str) -> String {
    let mut out = src.to_string();
    for q in ['"', '\''] {
        let needle = format!("{q}{old}{q}");
        let mut from = 0;
        while let Some(i) = out[from..].find(&needle).map(|i| i + from) {
            let before = out[..i].trim_end();
            let is_path = before.strip_suffix('=').is_some_and(|b| b.trim_end().ends_with("path"));
            if is_path {
                let with = format!("{q}{new}{q}");
                out.replace_range(i..i + needle.len(), &with);
                from = i + with.len();
            } else {
                from = i + needle.len();
            }
        }
    }
    out
}

/// The Cargo version of a snap of a crate: legacy's package version of a snap, `0.0.0-<hash>` (a snap's own version is
/// its hash, which no Cargo.toml or Cargo.lock takes).
pub fn snap_version(hash: &str) -> String {
    format!("0.0.0-{hash}")
}

/// A graph's `pkg:cargo/<name>@<version>` as Cargo locks it: a workspace crate snapped on a lane, recorded at its
/// snap's hash, at [`snap_version`].
fn cargo_purl(purl: &str) -> String {
    match purl.rsplit_once('@') {
        Some((p, v)) if crate::hash::is_hash(v) => format!("{p}@{}", snap_version(v)),
        _ => purl.to_string(),
    }
}

/// A recorded manifest as a member of the generated workspace: what it inherits from its own `[workspace]` tables (a
/// root crate of its repository - ripgrep's - inherits from itself) written in, then its `[workspace]`, `[patch]`,
/// `[profile]` and `[replace]` out - a second workspace root fails every cargo command ("multiple workspace roots"),
/// and the others are the generated workspace root's (from the graph's workspace config).
fn member_of_generated_workspace(m: &mut toml::Table) {
    if let Some(ws) = m.get("workspace").and_then(|w| w.as_table()).cloned() {
        resolve_inherited(m, &ws, Path::new(""));
    }
    for k in ["workspace", "patch", "profile", "replace"] {
        m.remove(k);
    }
}

/// A Cargo.lock from graph nodes (purl → node): every package sorted by name and version; the laid-out crates
/// (`crates`: name → version) without a source; registry ones with crates.io's (or their recorded) source and
/// checksum; each dependency by name, with its version (and source) only where several are locked.
fn lockfile(packages: &BTreeMap<String, serde_json::Value>, crates: &BTreeMap<String, String>) -> String {
    let parse = |purl: &str| -> Option<(String, String)> {
        let rest = purl.strip_prefix("pkg:cargo/")?;
        let (n, v) = rest.rsplit_once('@')?;
        Some((n.to_string(), v.to_string()))
    };
    let source_of = |node: &serde_json::Value, name: &str, version: &str| -> Option<String> {
        // (a crate laid out here: a path dependency, no source)
        if crates.get(name).is_some_and(|v| v == version) {
            return None;
        }
        match (node["source"]["type"].as_str(), node["source"]["url"].as_str()) {
            (Some("git"), Some(u)) => Some(format!("git+{u}")),
            (Some(_), Some(u)) => Some(format!("registry+{u}")),
            _ => Some("registry+https://github.com/rust-lang/crates.io-index".into()),
        }
    };
    let mut entries: Vec<(String, String, &serde_json::Value)> = packages.iter().filter_map(|(p, n)| parse(p).map(|(name, v)| (name, v, n))).collect();
    entries.sort_by(|a, b| (a.0.as_str(), crate::semver::Semver::parse(&a.1)).cmp(&(b.0.as_str(), crate::semver::Semver::parse(&b.1))).then(a.1.cmp(&b.1)));
    entries.dedup_by(|b, a| a.0 == b.0 && a.1 == b.1);
    let count = |n: &str| entries.iter().filter(|(name, _, _)| name == n).count();
    let mut out = String::from("# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n");
    for (name, version, node) in &entries {
        out.push_str(&format!("\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n"));
        if let Some(src) = source_of(node, name, version) {
            out.push_str(&format!("source = \"{src}\"\n"));
            if let Some(h) = node["hashes"].as_array().and_then(|h| h.iter().find_map(|x| x.as_str()?.strip_prefix("sha256:"))) {
                out.push_str(&format!("checksum = \"{h}\"\n"));
            }
        }
        let mut deps: Vec<String> = node["dependencies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| parse(&cargo_purl(e["id"].as_str()?)))
            .map(|(n, v)| if count(&n) > 1 { format!("{n} {v}") } else { n })
            .collect();
        deps.sort();
        deps.dedup();
        if !deps.is_empty() {
            out.push_str("dependencies = [\n");
            for d in deps {
                out.push_str(&format!(" \"{d}\",\n"));
            }
            out.push_str("]\n");
        }
    }
    out
}

/// `to` (relative to the workspace root) as a path from `from` (a directory relative to the root).
fn relative_path(from: &Path, to: &Path) -> String {
    let from: Vec<String> = from.components().map(|c| c.as_os_str().to_string_lossy().to_string()).filter(|c| c != ".").collect();
    let to: Vec<String> = to.components().map(|c| c.as_os_str().to_string_lossy().to_string()).filter(|c| c != ".").collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = std::iter::repeat_n("..".to_string(), from.len() - common).collect();
    parts.extend(to[common..].iter().cloned());
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

/// Run `cargo <args>` in `root`, output to the terminal (stderr); `Ok(false)` when cargo failed.
/// `cargo <args>` in a crate laid out on its own (an isolated build), in its own `target/`: a CARGO_TARGET_DIR the
/// caller set (CI, a test harness) would send its build and package elsewhere.
pub fn run_isolated(dir: &Path, args: &[String]) -> Result<bool> {
    // (`cargo metadata`'s answer is its JSON on stdout: not for the terminal - its errors are on stderr)
    let quiet = args.first().is_some_and(|a| a == "metadata");
    let status = Command::new("cargo")
        .args(args)
        .current_dir(dir)
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .stdout(if quiet { std::process::Stdio::null() } else { std::process::Stdio::inherit() })
        .stderr(std::process::Stdio::inherit())
        .status()
        .context("running cargo (is the Rust toolchain installed?)")?;
    Ok(status.success())
}

pub fn run(root: &Path, args: &[String]) -> Result<bool> {
    let status = Command::new("cargo")
        .args(args)
        .current_dir(root)
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .context("running cargo (is the Rust toolchain installed?)")?;
    Ok(status.success())
}

// ---- isolated builds -------------------------------------------------------------------------------

use std::collections::BTreeMap;
use std::path::PathBuf;

/// Workspace-relative dirs of the crate's path dependencies.
/// Workspace-relative dirs of the path dependencies of the crate at `dir` (workspace-relative); empty when it isn't
/// a crate.
pub fn path_dep_dirs(root: &Path, dir: &str) -> Vec<String> {
    let Ok(src) = std::fs::read_to_string(root.join(dir).join("Cargo.toml")) else { return Vec::new() };
    let Ok(manifest) = src.parse::<toml::Table>() else { return Vec::new() };
    path_deps(&manifest, root, dir)
}

fn path_deps(manifest: &toml::Table, root: &Path, dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    for section in dep_sections(manifest) {
        for (_, spec) in section {
            if let Some(p) = spec.get("path").and_then(|p| p.as_str()) {
                if let Some(rel) = normalize(&root.join(dir).join(p), root) {
                    out.push(rel);
                }
            }
        }
    }
    out
}

fn dep_sections(manifest: &toml::Table) -> Vec<&toml::Table> {
    let mut v = Vec::new();
    for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(t) = manifest.get(key).and_then(|t| t.as_table()) {
            v.push(t);
        }
    }
    if let Some(targets) = manifest.get("target").and_then(|t| t.as_table()) {
        for (_, t) in targets {
            for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(t) = t.get(key).and_then(|t| t.as_table()) {
                    v.push(t);
                }
            }
        }
    }
    v
}

/// `a/b/../c` relative to `root`, when inside it.
fn normalize(p: &Path, root: &Path) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::CurDir => {}
            other => parts.push(other.as_os_str().to_string_lossy().to_string()),
        }
    }
    let abs: PathBuf = parts.iter().collect();
    let abs = if p.is_absolute() { PathBuf::from("/").join(abs) } else { abs };
    abs.strip_prefix(root).ok().map(|r| r.to_string_lossy().replace('\\', "/"))
}


/// The package's own files (no build output), as `cargo package` takes them: not a folder holding another package
/// (a crate at the root of a Cargo workspace has the other crates below it), nor `.git`, `node_modules` or the
/// output folder itself (a root crate's build lays it out inside the repository).
fn copy_package(src: &Path, dest: &Path) -> Result<()> {
    // (the output folder needn't exist yet: its parent's real path)
    let dest_abs = match (dest.parent().map(crate::platform::Canonical::canonical), dest.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        _ => dest.to_path_buf(),
    };
    let walk = ignore::WalkBuilder::new(src)
        .hidden(false)
        .git_ignore(true)
        .filter_entry(move |e| {
            if e.depth() == 0 {
                return true;
            }
            // (`.git` is a file in a worktree or a submodule)
            let name = e.file_name();
            if name == ".git" {
                return false;
            }
            if !e.file_type().is_some_and(|t| t.is_dir()) {
                return true;
            }
            if name == "node_modules" || (e.depth() == 1 && name == "target") || e.path().join("Cargo.toml").is_file() {
                return false;
            }
            !crate::platform::Canonical::canonical(e.path()).is_ok_and(|p| dest_abs.starts_with(&p) || p.starts_with(&dest_abs))
        })
        .build();
    for entry in walk.flatten() {
        let p = entry.path();
        let rel = p.strip_prefix(src).unwrap();
        if rel.as_os_str().is_empty() {
            continue;
        }
        let out = dest.join(rel);
        // (folders made for the files in them: one holding only another crate isn't made)
        if entry.file_type().is_some_and(|t| t.is_dir()) {
            continue;
        } else if entry.path_is_symlink() && !p.is_file() {
            // (a link to a folder - a packaging recipe pointing at another - or to nothing: said, and not copied)
            let msg = format!("{}: a link to a folder (or to nothing), not copied into the crate's build", p.display());
            crate::progress::log(&msg);
            eprintln!(" · {msg}");
            continue;
        } else {
            if let Some(d) = out.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::copy(p, &out)?;
        }
    }
    Ok(())
}

/// The workspace's `Cargo.lock`. A Cargo workspace with none (a new one, or a library repository that commits none -
/// Tokio): the lock cargo resolves, so a snap records each crate's graph - generated, read and removed again, the
/// repository left as it was (a library that commits no lock never gets one in a commit). Offline first (what's in
/// cargo's cache), else resolved from the registry; once per workspace per process; none when cargo can't.
fn lock_text(root: &Path) -> Option<String> {
    let file = root.join("Cargo.lock");
    match std::fs::read_to_string(&file) {
        Ok(text) => return Some(text),
        // (one that's there but unreadable is the user's: never regenerated and removed)
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return None,
        Err(_) => {}
    }
    if !root.join("Cargo.toml").is_file() {
        return None;
    }
    // only a Cargo workspace rooted here: a member of an enclosing one (bitx's workspace in `repo/tools`) has its lock
    // there - resolving would rewrite the repository's committed Cargo.lock
    if !workspace_rooted_here(root) {
        return None;
    }
    generated_lock(root).ok()
}

/// A Cargo.lock resolved for a workspace rooted at `root` that commits none (`cargo generate-lockfile`, offline first,
/// else from the registry and git, each run time-limited), not kept; or why cargo couldn't (its error line). Cached
/// per workspace and per state of its manifests: a dependency changed since is resolved again.
fn generated_lock(root: &Path) -> Result<String, String> {
    let file = root.join("Cargo.lock");
    static GENERATED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<(std::path::PathBuf, u64), Result<String, String>>>> = std::sync::OnceLock::new();
    let key = (root.to_path_buf(), manifests_state(root));
    let mut cache = GENERATED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    cache
        .entry(key)
        .or_insert_with(|| {
            let limit = lock_refresh_timeout();
            let mut failure = String::new();
            for args in [&["generate-lockfile", "--offline"][..], &["generate-lockfile"][..]] {
                let mut cmd = Command::new("cargo");
                cmd.args(args).current_dir(root).stdin(std::process::Stdio::null());
                let ran = crate::package_script::output_within(&mut cmd, Some(limit));
                let text = std::fs::read_to_string(&file).ok();
                // (removed only while it's still the one generated: a lock a cargo build wrote meanwhile stays)
                if text.is_some() && std::fs::read_to_string(&file).ok() == text {
                    let _ = std::fs::remove_file(&file);
                }
                match ran {
                    Ok((Some(st), _, _)) if st.success() && text.is_some() => {
                        crate::progress::log(&format!("cargo: resolved a Cargo.lock for the snap ({}), not kept", args.join(" ")));
                        return Ok(text.unwrap_or_default());
                    }
                    Ok((Some(_), _, err)) => failure = String::from_utf8_lossy(&err).trim().to_string(),
                    Ok((None, _, _)) => failure = format!("cargo {} ran past {} s (BITX_CARGO_LOCK_TIMEOUT)", args.join(" "), limit.as_secs()),
                    Err(e) => {
                        failure = format!("{e:#}");
                        break;
                    }
                }
            }
            Err(cargo_error_line(&failure))
        })
        .clone()
}

/// Cargo's own error line of its stderr, else its last line.
fn cargo_error_line(stderr: &str) -> String {
    stderr.lines().find(|l| l.trim_start().starts_with("error")).or_else(|| stderr.lines().rev().find(|l| !l.trim().is_empty())).unwrap_or("").trim().to_string()
}

/// The state of a Cargo workspace's manifests - every Cargo.toml under `root` (not in `target`, hidden folders or
/// node_modules), by path, size and modification time - as one number.
fn manifests_state(root: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut stack = vec![root.to_path_buf()];
    let mut found: Vec<(std::path::PathBuf, u64, Option<std::time::SystemTime>)> = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if !name.starts_with('.') && name != "target" && name != "node_modules" {
                    stack.push(e.path());
                }
            } else if name == "Cargo.toml" {
                let md = e.metadata().ok();
                found.push((e.path(), md.as_ref().map_or(0, |m| m.len()), md.and_then(|m| m.modified().ok())));
            }
        }
    }
    found.sort();
    found.hash(&mut h);
    h.finish()
}

/// Whether `root`'s Cargo.toml is the root of its Cargo workspace: false for a member of an enclosing workspace
/// (bitx's workspace in `repo/tools`), whose lock is the enclosing one's, or when cargo can't tell.
fn workspace_rooted_here(root: &Path) -> bool {
    let located = Command::new("cargo").args(["locate-project", "--workspace", "--message-format", "plain"]).current_dir(root).stderr(std::process::Stdio::null()).output().ok().filter(|o| o.status.success()).map(|o| std::path::PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()));
    let here = root.join("Cargo.toml").canonicalize().ok();
    here.is_some() && located.and_then(|l| l.canonicalize().ok()) == here
}

/// How long one `cargo metadata` that brings the lock up to the workspace may take before it's stopped (a blocked
/// network never hangs a tag): `BITX_CARGO_LOCK_TIMEOUT` seconds, default 120.
fn lock_refresh_timeout() -> std::time::Duration {
    std::time::Duration::from_secs(std::env::var("BITX_CARGO_LOCK_TIMEOUT").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|s| *s > 0).unwrap_or(120))
}

/// The names of the workspace's own crates `Cargo.lock`'s text lists: its source-less packages, and the `[patch]`
/// path crates cargo keeps as `[[patch.unused]]` (listed, so never a reason to resolve again).
fn locked_workspace_crates(lock: &str) -> std::collections::HashSet<String> {
    let Ok(lock) = toml::from_str::<toml::Value>(lock) else { return Default::default() };
    let packages = lock.get("package").and_then(|p| p.as_array()).into_iter().flatten().filter(|p| p.get("source").is_none());
    let unused = lock.get("patch").and_then(|p| p.get("unused")).and_then(|u| u.as_array()).into_iter().flatten();
    packages.chain(unused).filter_map(|p| p.get("name")?.as_str().map(String::from)).collect()
}

/// Brings the workspace's committed `Cargo.lock` up to its crates when it lacks one of them (a crate created or added
/// since the last cargo command): `cargo metadata` resolves the new ones and keeps what's locked, as a `cargo build`
/// would - offline first (what's in cargo's cache), else from the registry, each run time-limited. Without a lock (a
/// repository that commits none) nothing is written: `lock_text` resolves a temporary one. Nor in a member of an
/// enclosing Cargo workspace, whose lock is the enclosing one's. Best effort: when cargo can't, a warning and the lock
/// stays as it was.
/// `snapped`: the crates the snap records (named when no lock can be resolved).
pub fn ensure_lock_covers_workspace(root: &Path, snapped: &[String]) {
    let lock = match std::fs::read_to_string(root.join("Cargo.lock")) {
        Ok(lock) => lock,
        // no lock (a repository that commits none): the versions' graphs come from one resolved for the snap - said
        // when cargo can't resolve it (offline, an unreachable git dependency, a timeout), as with a lock it can't
        // bring up to date
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if root.join("Cargo.toml").is_file() && workspace_rooted_here(root) {
                if let Err(failure) = generated_lock(root) {
                    eprintln!("{}", no_lock_warning(snapped, &failure));
                }
            }
            return;
        }
        Err(_) => return,
    };
    let names: Vec<String> = crate::workspace::manifest::discover(root, None)
        .unwrap_or_default()
        .into_iter()
        .filter(|d| d.source == "cargo")
        .filter_map(|d| crate_name(&root.join(&d.path)))
        .collect();
    let locked = locked_workspace_crates(&lock);
    let missing: Vec<&String> = names.iter().filter(|n| !locked.contains(*n)).collect();
    if missing.is_empty() || !workspace_rooted_here(root) {
        return;
    }
    let limit = lock_refresh_timeout();
    let mut failure = String::new();
    for offline in [true, false] {
        let mut cmd = Command::new("cargo");
        cmd.args(["metadata", "--format-version", "1"]).current_dir(root).stdin(std::process::Stdio::null());
        if offline {
            cmd.arg("--offline");
        }
        match crate::package_script::output_within(&mut cmd, Some(limit)) {
            Ok((Some(st), _, _)) if st.success() => {
                crate::progress::log(&format!("cargo: Cargo.lock brought up to the workspace's crates ({}){}", missing.iter().map(|n| n.as_str()).collect::<Vec<_>>().join(", "), if offline { ", offline" } else { "" }));
                return;
            }
            Ok((Some(_), _, err)) => failure = String::from_utf8_lossy(&err).trim().to_string(),
            Ok((None, _, _)) => failure = format!("cargo metadata{} ran past {} s (BITX_CARGO_LOCK_TIMEOUT)", if offline { " --offline" } else { "" }, limit.as_secs()),
            Err(e) => {
                failure = format!("{e:#}");
                break;
            }
        }
    }
    // (cargo's own error line, else its last one)
    let failure = cargo_error_line(&failure);
    eprintln!("warning: Cargo.lock doesn't list {} and cargo couldn't add {}: their versions record no dependency graph ({failure})", missing.iter().map(|n| n.as_str()).collect::<Vec<_>>().join(", "), if missing.len() == 1 { "it" } else { "them" });
}

/// The warning a snap gives when a workspace without a Cargo.lock can't have one resolved (`failure`: cargo's error).
fn no_lock_warning(crates: &[String], failure: &str) -> String {
    let list = if crates.is_empty() { "the crates".to_string() } else { crates.join(", ") };
    format!("warning: no Cargo.lock, and cargo couldn't resolve one: the versions of {list} record no dependency graph - an import brings the crates they depend on from their recorded dependencies ({failure})")
}

/// The workspace's resolved crates from its `Cargo.lock`, by package URL: `roots` (each workspace crate's name → its
/// purl) and `packages` (purl → `hashes` (the registry checksum), `source` (git or a registry other than crates.io),
/// `workspace: true` for the workspace's own crates, `dependencies`: `{ id, kind?, target? }` - a workspace crate's
/// dev and build dependencies and platform-specific ones annotated from its Cargo.toml). None without a Cargo.lock.
pub fn lock_graph(root: &Path) -> Option<serde_json::Value> {
    use serde_json::json;
    let lock: toml::Value = toml::from_str(&lock_text(root)?).ok()?;
    let packages = lock.get("package")?.as_array()?;
    let mut versions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in packages {
        if let (Some(n), Some(v)) = (p.get("name").and_then(|x| x.as_str()), p.get("version").and_then(|x| x.as_str())) {
            versions.entry(n.to_string()).or_default().push(v.to_string());
        }
    }
    // workspace crates' own manifests: dependency name → (kind, target), from their dev-/build-/target tables
    let mut annotations: BTreeMap<String, BTreeMap<String, (Option<&'static str>, Option<String>)>> = BTreeMap::new();
    for d in crate::workspace::manifest::discover(root, None).unwrap_or_default().into_iter().filter(|d| d.source == "cargo") {
        let Some(m) = std::fs::read_to_string(root.join(&d.path).join("Cargo.toml")).ok().and_then(|s| toml::from_str::<toml::Value>(&s).ok()) else { continue };
        let Some(name) = m.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str()) else { continue };
        let mut a = BTreeMap::new();
        let mut note = |table: Option<&toml::Value>, kind: Option<&'static str>, target: Option<String>| {
            for (dep, spec) in table.and_then(|t| t.as_table()).into_iter().flatten() {
                // (a renamed dependency's crate: `package = "…"`)
                let krate = spec.get("package").and_then(|p| p.as_str()).unwrap_or(dep).to_string();
                a.entry(krate).or_insert((kind, target.clone()));
            }
        };
        note(m.get("dev-dependencies"), Some("dev"), None);
        note(m.get("build-dependencies"), Some("build"), None);
        for (cfg, t) in m.get("target").and_then(|t| t.as_table()).into_iter().flatten() {
            note(t.get("dependencies"), None, Some(cfg.clone()));
            note(t.get("dev-dependencies"), Some("dev"), Some(cfg.clone()));
            note(t.get("build-dependencies"), Some("build"), Some(cfg.clone()));
        }
        annotations.insert(name.to_string(), a);
    }
    let mut out = serde_json::Map::new();
    let mut roots = serde_json::Map::new();
    for p in packages {
        let (Some(name), Some(version)) = (p.get("name").and_then(|x| x.as_str()), p.get("version").and_then(|x| x.as_str())) else { continue };
        let id = format!("pkg:cargo/{name}@{version}");
        let source = p.get("source").and_then(|s| s.as_str());
        let mut node = serde_json::Map::new();
        match source {
            None => {
                node.insert("workspace".into(), json!(true));
                roots.insert(name.to_string(), json!(id));
            }
            Some(s) if s.starts_with("git+") => {
                node.insert("source".into(), json!({ "type": "git", "url": s.trim_start_matches("git+") }));
            }
            Some(s) if !s.starts_with("registry+https://github.com/rust-lang/crates.io-index") && !s.starts_with("sparse+https://index.crates.io") => {
                node.insert("source".into(), json!({ "type": "registry", "url": s.trim_start_matches("registry+").trim_start_matches("sparse+") }));
            }
            Some(_) => {}
        }
        if let Some(c) = p.get("checksum").and_then(|c| c.as_str()) {
            node.insert("hashes".into(), json!([format!("sha256:{c}")]));
        }
        let own = annotations.get(name);
        // `dependencies = ["serde", "syn 2.0.90", "foo 0.1.0 (git+…)"]`: a version only when several are locked
        let mut deps: Vec<serde_json::Value> = p
            .get("dependencies")
            .and_then(|d| d.as_array())
            .into_iter()
            .flatten()
            .filter_map(|d| {
                let mut parts = d.as_str()?.split_whitespace();
                let n = parts.next()?.to_string();
                let v = parts.next().map(String::from).or_else(|| versions.get(&n).and_then(|vs| (vs.len() == 1).then(|| vs[0].clone())))?;
                let mut e = serde_json::Map::new();
                e.insert("id".into(), json!(format!("pkg:cargo/{n}@{v}")));
                if let Some((kind, target)) = own.and_then(|a| a.get(&n)) {
                    if let Some(k) = kind {
                        e.insert("kind".into(), json!(k));
                    }
                    if let Some(t) = target {
                        e.insert("target".into(), json!(t));
                    }
                }
                Some(serde_json::Value::Object(e))
            })
            .collect();
        crate::toolchain::sort_edges(&mut deps);
        if !deps.is_empty() {
            node.insert("dependencies".into(), json!(deps));
        }
        out.insert(id, serde_json::Value::Object(node));
    }
    Some(json!({ "roots": roots, "packages": out }))
}

/// The Rust compiler the workspace builds with (`1.83.0`), when it runs.
pub fn rustc_version(root: &Path) -> Option<String> {
    // (asked once per workspace a run: every crate's graph records it)
    static CACHE: std::sync::OnceLock<std::sync::Mutex<BTreeMap<PathBuf, Option<String>>>> = std::sync::OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap();
    cache
        .entry(root.to_path_buf())
        .or_insert_with(|| {
            let out = Command::new("rustc").arg("--version").current_dir(root).output().ok()?;
            String::from_utf8_lossy(&out.stdout).split_whitespace().nth(1).map(String::from)
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::{as_recorded, built_here, cargo_error_line, cargo_purl, generated_lock, is_built_here, locked_workspace_crates, no_lock_warning, snap_version};

    /// a workspace without a Cargo.lock whose dependency cargo can't reach: no lock resolved, cargo's error line said,
    /// and the workspace left without a Cargo.lock
    #[test]
    fn an_unresolvable_workspace_without_a_lock_says_why() {
        if std::process::Command::new("cargo").arg("--version").output().is_err() {
            return;
        }
        let d = std::env::temp_dir().join(format!("bitx-no-lock-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("app/src")).unwrap();
        std::fs::write(d.join("Cargo.toml"), "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n").unwrap();
        std::fs::write(d.join("app/Cargo.toml"), "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ngone = { git = \"file:///nonexistent/bitx/gone\" }\n").unwrap();
        std::fs::write(d.join("app/src/lib.rs"), "").unwrap();
        let failure = generated_lock(&d).expect_err("unresolvable");
        assert!(!failure.is_empty() && !d.join("Cargo.lock").exists(), "{failure}");
        let w = no_lock_warning(&["app".into()], &failure);
        assert!(w.starts_with("warning: no Cargo.lock") && w.contains("app") && w.contains(&failure), "{w}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cargos_error_line_is_the_reason() {
        assert_eq!(cargo_error_line("    Updating git\nerror: failed to get `gone`\n\nCaused by:\n  x\n"), "error: failed to get `gone`");
        assert_eq!(cargo_error_line("something\nlast line\n\n"), "last line");
    }

    #[test]
    fn a_patch_crate_cargo_keeps_unused_counts_as_locked() {
        let lock = "version = 4\n\n[[package]]\nname = \"cli\"\nversion = \"1.0.0\"\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[patch.unused]]\nname = \"shim\"\nversion = \"0.1.0\"\n";
        let locked = locked_workspace_crates(lock);
        assert!(locked.contains("cli") && locked.contains("shim"), "{locked:?}");
        // (a registry crate isn't one of the workspace's)
        assert!(!locked.contains("serde"), "{locked:?}");
        assert!(locked_workspace_crates("not toml [").is_empty());
    }

    #[test]
    fn a_manifest_built_here_is_derived_from_the_recorded_one_alone() {
        let recorded = "[package]\nname = \"rg\"\n\n[dependencies]\ngrep = { version = \"0.3\", path = \"crates/grep\" }\n\n[workspace]\nmembers = [\"crates/grep\"]\n";
        let here = "[package]\nname = \"rg\"\n\n[dependencies]\ngrep = { version = \"0.3\", path = \"../grep\" }\n";
        let dirs = vec![("rg".to_string(), "s/rg".to_string()), ("grep".to_string(), "s/grep".to_string())];
        assert!(is_built_here(recorded.as_bytes(), here.as_bytes(), "s/rg", &dirs));
        // any other edit (a comment, a requirement) is a change; the same file in its own repository is no rewrite
        assert!(!is_built_here(recorded.as_bytes(), format!("# mine\n{here}").as_bytes(), "s/rg", &dirs));
        assert!(!is_built_here(recorded.as_bytes(), here.replace("0.3", "0.4").as_bytes(), "s/rg", &dirs));
        let repo_dirs = vec![("rg".to_string(), ".".to_string()), ("grep".to_string(), "crates/grep".to_string())];
        assert_eq!(built_here(recorded, ".", &repo_dirs), (recorded.to_string(), Vec::new()));
        // an edit here, back as its repository has it: the path where it was, its [workspace] back
        let edited = here.replace("0.3", "0.4");
        let back = as_recorded(&edited, recorded, "s/rg", &dirs);
        assert!(back.contains("grep = { version = \"0.4\", path = \"crates/grep\" }") && back.contains("[workspace]\nmembers = [\"crates/grep\"]"), "{back}");
        assert_eq!(as_recorded(recorded, recorded, ".", &repo_dirs), recorded);
    }

    #[test]
    fn a_crate_without_its_mark_is_read_as_it_is() {
        use super::{may_be_built_here, IMPORTED_CRATE};
        let root_crate = b"[package]\nname = \"rg\"\n\n[workspace]\nmembers = [\"crates/grep\"]\n";
        let fuzz = b"[package]\nname = \"rg-fuzz\"\npublish = false\n\n[dependencies]\nlibfuzzer-sys = \"0.4\"\n\n[workspace]\nmembers = [\".\"]\n";
        let member = b"[package]\nname = \"app\"\n\n[dependencies]\nutil = { path = \"../crates/util\" }\n";
        let none = serde_json::json!({});
        // marked: always
        assert!(may_be_built_here(&serde_json::json!({ IMPORTED_CRATE: true }), member, "app"));
        // unmarked: never - a cargo-fuzz crate's own [workspace] in its folder is the user's, an edit removing it a change
        assert!(!may_be_built_here(&none, fuzz, "fuzz"));
        assert!(!may_be_built_here(&none, root_crate, "remote/rg"));
        assert!(!may_be_built_here(&none, root_crate, "."));
        assert!(!may_be_built_here(&none, member, "app"));
    }

    #[test]
    fn a_root_crate_is_a_member_of_the_generated_workspace() {
        let mut m: toml::Table = toml::from_str("[package]\nname = \"ripgrep\"\nversion = \"14.1.0\"\nedition.workspace = true\n\n[dependencies]\ngrep = { workspace = true, features = [\"pcre2\"] }\n\n[workspace]\nmembers = [\"crates/grep\"]\n\n[workspace.package]\nedition = \"2021\"\n\n[workspace.dependencies]\ngrep = { version = \"0.3\", path = \"crates/grep\" }\n\n[profile.release]\ndebug = 1\n\n[patch.crates-io]\nx = { path = \"x\" }\n").unwrap();
        super::member_of_generated_workspace(&mut m);
        assert!(!m.contains_key("workspace") && !m.contains_key("profile") && !m.contains_key("patch"), "{m}");
        assert_eq!(m["package"]["edition"].as_str(), Some("2021"));
        assert_eq!(m["dependencies"]["grep"]["path"].as_str(), Some("crates/grep"));
        assert_eq!(m["dependencies"]["grep"]["features"].as_array().map(|a| a.len()), Some(1));
    }

    #[test]
    fn a_snaps_crate_version_is_a_valid_cargo_version() {
        let h = "6e1c5b0f9a2d4c3b8e7f6a5d4c3b2a1f0e9d8c7b";
        assert_eq!(cargo_purl(&format!("pkg:cargo/core@{h}")), format!("pkg:cargo/core@0.0.0-{h}"));
        assert_eq!(cargo_purl("pkg:cargo/serde@1.0.200"), "pkg:cargo/serde@1.0.200");
        assert!(crate::semver::Semver::parse(&snap_version(h)).is_some());
    }

    #[test]
    fn a_crates_description_and_keywords_with_what_it_inherits() {
        let d = std::env::temp_dir().join(format!("bitx-cargo-about-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("crates/a")).unwrap();
        std::fs::create_dir_all(d.join("crates/b")).unwrap();
        std::fs::write(d.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\ndescription = \"shared\"\nkeywords = [\"ws\"]\n").unwrap();
        std::fs::write(d.join("crates/a/Cargo.toml"), "[package]\nname = \"a\"\nversion = \"0.1.0\"\ndescription = \"  Parses ledgers.\\n \"\nkeywords = [\"ledger\", \"\", \"parser\"]\n").unwrap();
        std::fs::write(d.join("crates/b/Cargo.toml"), "[package]\nname = \"b\"\nversion = \"0.1.0\"\ndescription.workspace = true\nkeywords.workspace = true\n").unwrap();
        let a = super::crate_about(&d, &d.join("crates/a"));
        assert_eq!(a.description.as_deref(), Some("Parses ledgers."));
        assert_eq!(a.keywords, vec!["ledger", "parser"]);
        let b = super::crate_about(&d, &d.join("crates/b"));
        assert_eq!((b.description.as_deref(), b.keywords), (Some("shared"), vec!["ws".to_string()]));
        // a Cargo workspace below the Bit workspace's root (rust/Cargo.toml): what its crates inherit is its
        std::fs::create_dir_all(d.join("rust/crates/c")).unwrap();
        std::fs::write(d.join("rust/Cargo.toml"), "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\ndescription = \"nested\"\nkeywords = [\"inner\"]\n").unwrap();
        std::fs::write(d.join("rust/crates/c/Cargo.toml"), "[package]\nname = \"c\"\nversion = \"0.1.0\"\ndescription.workspace = true\nkeywords.workspace = true\n").unwrap();
        assert_eq!(super::cargo_workspace_root(&d.join("rust/crates/c")), Some(d.join("rust")));
        let c = super::crate_about(&d, &d.join("rust/crates/c"));
        assert_eq!((c.description.as_deref(), c.keywords), (Some("nested"), vec!["inner".to_string()]));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_dependency_changed_is_a_new_manifests_state() {
        let d = std::env::temp_dir().join(format!("bitx-cargo-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("crates/a")).unwrap();
        std::fs::create_dir_all(d.join("target/x")).unwrap();
        std::fs::write(d.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/*\"]\n").unwrap();
        std::fs::write(d.join("crates/a/Cargo.toml"), "[package]\nname = \"a\"\nversion = \"0.1.0\"\n").unwrap();
        let before = super::manifests_state(&d);
        assert_eq!(super::manifests_state(&d), before);
        // (target is cargo's: not a manifest)
        std::fs::write(d.join("target/x/Cargo.toml"), "x").unwrap();
        assert_eq!(super::manifests_state(&d), before);
        std::fs::write(d.join("crates/a/Cargo.toml"), "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"1\"\n").unwrap();
        assert_ne!(super::manifests_state(&d), before, "a member's dependency added");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_crates_manifest_resolves_what_it_inherits() {
        let d = std::env::temp_dir().join(format!("bitx-cargo-resolve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("crates/core")).unwrap();
        std::fs::write(d.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nedition = \"2024\"\nlicense = \"MIT\"\n\n[workspace.dependencies]\nmemchr = { version = \"2.7\", default-features = false }\nutil = { path = \"crates/util\", version = \"0.1.0\" }\n\n[workspace.lints.rust]\nunsafe_code = \"warn\"\n").unwrap();
        std::fs::write(d.join("crates/core/Cargo.toml"), "[package]\nname = \"core\"\nversion = \"0.3.0\"\nedition.workspace = true\nlicense.workspace = true\n\n[dependencies]\nmemchr = { workspace = true, features = [\"std\"] }\nutil = { workspace = true }\nserde = \"1\"\n\n[lints]\nworkspace = true\n").unwrap();
        let out = super::resolved_manifest(&d, &d.join("crates/core")).unwrap();
        let v: toml::Table = toml::from_str(&out).unwrap();
        assert_eq!(v["package"]["edition"].as_str(), Some("2024"), "{out}");
        assert_eq!(v["package"]["license"].as_str(), Some("MIT"), "{out}");
        assert_eq!(v["dependencies"]["memchr"]["version"].as_str(), Some("2.7"), "{out}");
        assert_eq!(v["dependencies"]["memchr"]["features"].as_array().map(|a| a.len()), Some(1), "{out}");
        assert_eq!(v["dependencies"]["util"]["path"].as_str(), Some("../util"), "{out}");
        assert_eq!(v["dependencies"]["serde"].as_str(), Some("1"), "{out}");
        assert_eq!(v["lints"]["rust"]["unsafe_code"].as_str(), Some("warn"), "{out}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_root_crate_lays_out_without_the_other_crates_or_its_own_output() {
        // a binary crate at the root of a Cargo workspace, its build output laid out inside the repository
        let d = std::env::temp_dir().join(format!("bitx-cargo-root-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("crates/core/src")).unwrap();
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::create_dir_all(d.join("tests")).unwrap();
        std::fs::write(d.join("Cargo.toml"), "[package]\nname = \"app\"\nversion = \"1.0.0\"\n\n[dependencies]\ncore = { path = \"crates/core\" }\n\n[workspace]\nmembers = [\"crates/core\"]\n").unwrap();
        std::fs::write(d.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(d.join("tests/cli.rs"), "#[test]\nfn t() {}\n").unwrap();
        std::fs::write(d.join("crates/core/Cargo.toml"), "[package]\nname = \"core\"\nversion = \"0.1.0\"\n").unwrap();
        std::fs::write(d.join("crates/core/src/lib.rs"), "pub fn f() {}\n").unwrap();
        // a link to a folder (a packaging recipe pointing at another)
        #[cfg(unix)]
        std::os::unix::fs::symlink("crates", d.join("Formula")).unwrap();
        // a fuzz crate with its own workspace (cargo-fuzz's), a worktree's `.git` file, a node_modules folder
        std::fs::create_dir_all(d.join("fuzz")).unwrap();
        std::fs::write(d.join("fuzz/Cargo.toml"), "[package]\nname = \"app-fuzz\"\nversion = \"0.0.0\"\n\n[workspace]\nmembers = [\".\"]\n").unwrap();
        std::fs::write(d.join(".git"), "gitdir: /elsewhere/.git/worktrees/app\n").unwrap();
        std::fs::create_dir_all(d.join("node_modules/x")).unwrap();
        std::fs::write(d.join("node_modules/x/index.js"), "").unwrap();
        // the output inside the repository, where `--dir` can put it (a folder nothing else skips)
        let out = d.join("out/build/.cargo-workspace");
        super::lay_out_from_tree(&d, &[".".to_string()], &out).unwrap();
        // twice: the first layout is under the repository now, and isn't copied into the second
        super::lay_out_from_tree(&d, &[".".to_string()], &out).unwrap();
        assert!(out.join("app/src/main.rs").is_file());
        assert!(out.join("app/tests/cli.rs").is_file());
        assert!(!out.join("app/node_modules").exists());
        assert!(!out.join("app/out").exists(), "its own output isn't copied into it");
        assert!(!out.join("app/.git").exists());
        assert!(!out.join("app/fuzz").exists(), "a folder with a crate of its own is that crate's");
        assert!(!out.join("app/crates").exists(), "the other crate is laid out on its own");
        assert!(out.join("core/src/lib.rs").is_file());
        let m: toml::Table = toml::from_str(&std::fs::read_to_string(out.join("app/Cargo.toml")).unwrap()).unwrap();
        assert_eq!(m["dependencies"]["core"]["path"].as_str(), Some("../core"));
        assert!(!m.contains_key("workspace"), "a member of the laid-out workspace, not a second root");
        // a laid-out crate with a workspace table of its own joins the laid-out workspace too
        super::lay_out_from_tree(&d, &["fuzz".to_string()], &d.join("out/fuzz")).unwrap();
        let f: toml::Table = toml::from_str(&std::fs::read_to_string(d.join("out/fuzz/app-fuzz/Cargo.toml")).unwrap()).unwrap();
        assert!(!f.contains_key("workspace"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cargo_lock_becomes_the_graph() {
        let d = std::env::temp_dir().join(format!("bitx-cargo-lock-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(d.join("crates/cli")).unwrap();
        std::fs::write(d.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/*\"]\n").unwrap();
        std::fs::write(d.join("crates/cli/Cargo.toml"), "[package]\nname = \"cli\"\nversion = \"1.0.0\"\n\n[dependencies]\nserde = \"1\"\n\n[dev-dependencies]\nforked = { git = \"https://github.com/acme/forked\" }\n\n[target.'cfg(windows)'.dependencies]\nwinapi = \"0.3\"\n").unwrap();
        std::fs::write(d.join("Cargo.lock"), r#"version = 4

[[package]]
name = "cli"
version = "1.0.0"
dependencies = [
 "forked",
 "serde",
 "winapi",
]

[[package]]
name = "serde"
version = "1.0.215"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "6513c1ad0b11a9376da888e3e0baa0077f1aed55c17f50e7b2397136129fb88f"

[[package]]
name = "forked"
version = "0.1.0"
source = "git+https://github.com/acme/forked?rev=abc#abc"

[[package]]
name = "winapi"
version = "0.3.9"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "5c839a674fcd7a98952e593242ea400abe93992746761e38641405d28b00f419"
"#).unwrap();
        let g = super::lock_graph(&d).unwrap();
        assert_eq!(g["roots"], serde_json::json!({ "cli": "pkg:cargo/cli@1.0.0" }));
        assert_eq!(
            g["packages"]["pkg:cargo/cli@1.0.0"],
            serde_json::json!({ "workspace": true, "dependencies": [
                { "id": "pkg:cargo/forked@0.1.0", "kind": "dev" },
                { "id": "pkg:cargo/serde@1.0.215" },
                { "id": "pkg:cargo/winapi@0.3.9", "target": "cfg(windows)" },
            ] })
        );
        assert_eq!(g["packages"]["pkg:cargo/serde@1.0.215"]["hashes"], serde_json::json!(["sha256:6513c1ad0b11a9376da888e3e0baa0077f1aed55c17f50e7b2397136129fb88f"]));
        assert_eq!(g["packages"]["pkg:cargo/forked@0.1.0"]["source"], serde_json::json!({ "type": "git", "url": "https://github.com/acme/forked?rev=abc#abc" }));
    }
}

