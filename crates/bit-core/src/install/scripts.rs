//! Dependency lifecycle scripts (`preinstall`, `install`, `postinstall`), as legacy runs them through pnpm 10: blocked
//! unless allowed. Workspace.jsonc's dependency-resolver config decides - `allowScripts` (`true` runs, `false` blocks,
//! `"warn"` reports), `dangerouslyAllowAllScripts` (every package), `neverBuiltDependencies` (never) - and the
//! `BIT_ALLOW_SCRIPTS` env variable (a JSON object, like `allowScripts`) adds to it, its entries winning, for one run
//! without editing the config (legacy getAllowedScripts). A package with a `binding.gyp` and no `install` script gets npm's implicit `node-gyp rebuild`.
//!
//! The store is content-addressed and shared: an installed package's files are hard links into it. Before a script
//! runs, the package's files become its own copies, so a script that rewrites a file can never change the store other
//! workspaces link from. A built package is marked, so the next install doesn't build it again.

use crate::platform::Canonical;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use super::{node_dir, parse_node_id};

const BUILT_MARKER: &str = ".bitx-built";
const LIFECYCLE: [&str; 3] = ["preinstall", "install", "postinstall"];

/// What the script policy says about one package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Run,
    Warn,
    Block,
}

#[derive(Debug, Default)]
pub struct Policy {
    allow: BTreeMap<String, Value>,
    all: bool,
    never: HashSet<String>,
}

impl Policy {
    /// From the dependency-resolver config, `BIT_ALLOW_SCRIPTS` replacing its `allowScripts`.
    pub fn load(dr: &Value) -> Result<Self> {
        // legacy getAllowedScripts: the env variable's entries over the config's
        let mut allow: BTreeMap<String, Value> = dr["allowScripts"]
            .as_object()
            .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        if let Some(env) = std::env::var("BIT_ALLOW_SCRIPTS")
            .ok()
            .filter(|v| !v.is_empty())
        {
            let v: Value = serde_json::from_str(&env).map_err(|_| {
                anyhow::anyhow!(
                    "Failed to parse the JSON object in the BIT_ALLOW_SCRIPTS environment variable"
                )
            })?;
            let obj = v
                .as_object()
                .ok_or_else(|| anyhow::anyhow!("BIT_ALLOW_SCRIPTS must be a JSON object"))?;
            for (k, val) in obj {
                allow.insert(k.clone(), val.clone());
            }
        }
        Ok(Policy {
            allow,
            all: dr["dangerouslyAllowAllScripts"] == true,
            never: dr["neverBuiltDependencies"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(String::from))
                .collect(),
        })
    }

    /// `name` at `version`: an `allowScripts` key is a name, or `name@version` for one version.
    pub fn verdict(&self, name: &str, version: &str) -> Verdict {
        if self.never.contains(name) {
            return Verdict::Block;
        }
        let entry = self
            .allow
            .get(&format!("{name}@{version}"))
            .or_else(|| self.allow.get(name));
        match entry {
            Some(Value::Bool(true)) => Verdict::Run,
            Some(Value::Bool(false)) => Verdict::Block,
            Some(Value::String(s)) if s == "warn" => Verdict::Warn,
            Some(_) => Verdict::Block,
            None if self.all => Verdict::Run,
            None => Verdict::Block,
        }
    }

    /// Whether anything could run (else the step is skipped without reading a package.json).
    pub fn can_run_any(&self) -> bool {
        self.all || self.allow.values().any(|v| *v == Value::Bool(true))
    }
}

/// What the step did: built packages, those with scripts that weren't allowed (pnpm's "ignored build scripts"), and
/// the `warn` ones.
#[derive(Debug, Default)]
pub struct ScriptsReport {
    pub built: Vec<String>,
    pub ignored: Vec<String>,
    pub warned: Vec<String>,
}

/// The lifecycle scripts a package runs, in order: its own, or npm's implicit `node-gyp rebuild` for a package with a
/// `binding.gyp` and no `install`/`preinstall` script.
pub fn lifecycle_scripts(pkg_dir: &Path) -> Vec<(String, String)> {
    let Ok(src) = fs::read(pkg_dir.join("package.json")) else {
        return Vec::new();
    };
    let Ok(pj) = serde_json::from_slice::<Value>(&src) else {
        return Vec::new();
    };
    let mut out: Vec<(String, String)> = LIFECYCLE
        .iter()
        .filter_map(|ev| {
            pj["scripts"][*ev]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(|s| (ev.to_string(), s.to_string()))
        })
        .collect();
    let has_install = out
        .iter()
        .any(|(ev, _)| ev == "install" || ev == "preinstall");
    if !has_install && pkg_dir.join("binding.gyp").is_file() {
        out.insert(
            out.iter()
                .position(|(ev, _)| ev == "postinstall")
                .unwrap_or(out.len()),
            ("install".into(), "node-gyp rebuild".into()),
        );
    }
    out
}

/// Run the allowed packages' lifecycle scripts, dependencies first. `location` gives a node's installed directory
/// (None: not laid out). An allowed script that fails fails the step (the install reports it).
pub fn run(
    nm: &Path,
    policy: &Policy,
    nodes: &BTreeSet<String>,
    edges: &BTreeMap<String, BTreeSet<String>>,
    location: &dyn Fn(&str) -> Vec<PathBuf>,
) -> Result<ScriptsReport> {
    let mut report = ScriptsReport::default();
    // the packages with scripts, and what the policy says
    let mut to_build: Vec<(String, PathBuf, Vec<(String, String)>)> = Vec::new();
    // every installed copy (the hoisted layout can place one version in several directories), once: peer variants
    // share one directory
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut candidates: Vec<(&String, PathBuf)> = Vec::new();
    for n in nodes {
        for dir in location(n) {
            if seen_dirs.insert(dir.clone()) {
                candidates.push((n, dir));
            }
        }
    }
    // each package.json read in parallel: a workspace has thousands, and on a network filesystem (a CI cache volume)
    // each read is a round trip
    use rayon::prelude::*;
    let found: Vec<(&String, PathBuf, Vec<(String, String)>)> = candidates
        .into_par_iter()
        .filter_map(|(n, dir)| {
            let scripts = lifecycle_scripts(&dir);
            (!scripts.is_empty()).then_some((n, dir, scripts))
        })
        .collect();
    for (n, dir, scripts) in found {
        let Some((name, version)) = parse_node_id(n) else {
            continue;
        };
        let label = format!("{name}@{version}");
        match policy.verdict(&name, &version) {
            Verdict::Run if dir.join(BUILT_MARKER).exists() => {}
            Verdict::Run => to_build.push((n.clone(), dir, scripts)),
            Verdict::Warn => report.warned.push(label),
            Verdict::Block => report.ignored.push(label),
        }
    }
    report.ignored.sort();
    report.ignored.dedup();
    report.warned.sort();
    report.warned.dedup();
    if to_build.is_empty() {
        return Ok(report);
    }
    // dependencies before dependents (a package's install script may use what its dependencies built)
    let building: HashSet<&str> = to_build.iter().map(|(n, _, _)| n.as_str()).collect();
    let mut unique: Vec<String> = to_build.iter().map(|(n, _, _)| n.clone()).collect();
    unique.dedup();
    let order = dependency_order(&unique, edges, &building);
    let mut by_node: HashMap<&str, Vec<&(String, PathBuf, Vec<(String, String)>)>> = HashMap::new();
    for t in &to_build {
        by_node.entry(t.0.as_str()).or_default().push(t);
    }
    let ws_root = nm.parent().unwrap_or(nm);
    let node_gyp = node_gyp_bin(nm);
    for (node, dir, scripts) in order
        .iter()
        .flat_map(|n| by_node.get(n.as_str()).cloned().unwrap_or_default())
    {
        let (name, version) = parse_node_id(node).unwrap_or_default();
        // a package directory that is a link out of the workspace (the global virtual store) becomes the workspace's
        // own directory first: its scripts must never write where other workspaces read
        private_dir(dir, nm)
            .with_context(|| format!("preparing {name}@{version} for its install scripts"))?;
        own_copy(dir)
            .with_context(|| format!("preparing {name}@{version} for its install scripts"))?;
        for (event, script) in scripts {
            run_script(dir, nm, ws_root, &name, &version, event, script, node_gyp.as_deref(), super::lifecycle::timeout())
                .with_context(|| format!("{name}@{version}: its {event} script failed (`{script}`) - block it with allowScripts: {{\"{name}\": false}}"))?;
        }
        fs::write(dir.join(BUILT_MARKER), "")?;
        report.built.push(format!("{name}@{version}"));
    }
    Ok(report)
}

/// `dir` as a real directory of this workspace: a link that resolves outside `nm` (a machine-wide store) is
/// replaced by a copy of what it points to.
fn private_dir(dir: &Path, nm: &Path) -> Result<()> {
    let is_link = fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink());
    let real = dir.canonical()?;
    let nm_real = nm.canonical().unwrap_or_else(|_| nm.to_path_buf());
    if !is_link && real.starts_with(&nm_real) {
        return Ok(());
    }
    // reached through a linked parent (a global virtual store node): removing `dir` would remove the shared copy
    if !is_link
        && dir
            .parent()
            .and_then(|p| p.canonical().ok())
            .is_some_and(|p| !p.starts_with(&nm_real))
    {
        anyhow::bail!("{} is in a shared store (through a linked parent), not this workspace's: its scripts can't run there", dir.display());
    }
    if !real.starts_with(&nm_real) || is_link {
        let tmp = dir.with_extension("bitx-private");
        let _ = fs::remove_dir_all(&tmp);
        copy_tree(&real, &tmp)?;
        crate::platform::remove_link(dir);
        if dir.exists() {
            fs::remove_dir_all(dir)?;
        }
        fs::rename(&tmp, dir)?;
    }
    Ok(())
}

fn copy_tree(src: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for e in fs::read_dir(src)?.flatten() {
        let ft = e.file_type()?;
        let to = dest.join(e.file_name());
        if ft.is_dir() {
            copy_tree(&e.path(), &to)?;
        } else if ft.is_symlink() {
            let target = fs::read_link(e.path())?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, &to)?;
            #[cfg(windows)]
            {
                let _ = target;
                fs::copy(e.path(), &to)?;
            }
        } else {
            fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

/// `nodes` ordered so a node's dependencies (among `building`) come first.
fn dependency_order(
    nodes: &[String],
    edges: &BTreeMap<String, BTreeSet<String>>,
    building: &HashSet<&str>,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut state: HashMap<String, u8> = HashMap::new(); // 1 visiting, 2 done
    fn visit(
        n: &str,
        edges: &BTreeMap<String, BTreeSet<String>>,
        building: &HashSet<&str>,
        state: &mut HashMap<String, u8>,
        out: &mut Vec<String>,
    ) {
        if state.get(n).is_some() {
            return; // done, or a cycle (built in discovery order)
        }
        state.insert(n.to_string(), 1);
        for d in edges.get(n).into_iter().flatten() {
            if building.contains(d.as_str()) {
                visit(d, edges, building, state, out);
            }
        }
        state.insert(n.to_string(), 2);
        out.push(n.to_string());
    }
    for n in nodes {
        visit(n, edges, building, &mut state, &mut out);
    }
    out
}

/// The package's files as its own copies (not hard links into the shared store), so its scripts can't change it.
fn own_copy(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    for entry in walkdir(dir) {
        let meta = fs::symlink_metadata(&entry)?;
        if !meta.is_file() {
            continue;
        }
        #[cfg(unix)]
        let shared = meta.nlink() > 1;
        #[cfg(not(unix))]
        let shared = true;
        if shared {
            let bytes = fs::read(&entry)?;
            let perms = meta.permissions();
            fs::remove_file(&entry)?;
            fs::write(&entry, bytes)?;
            fs::set_permissions(&entry, perms)?;
        }
    }
    Ok(())
}

/// Every file under `dir` (not following links; skipping a nested node_modules - other packages).
fn walkdir(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if e.file_name() != "node_modules" {
                    stack.push(p);
                }
            } else if ft.is_file() {
                out.push(p);
            }
        }
    }
    out
}

/// A `node-gyp` the scripts can call when PATH has none: the workspace's, else the one Bit's runtime carries, else
/// the one npm bundles next to node (what npm and pnpm fall back to), exposed through a `node-gyp` bin in ~/.bitx.
fn node_gyp_bin(nm: &Path) -> Option<PathBuf> {
    let ws = nm.join(".bin").join("node-gyp");
    if ws.exists() {
        return Some(ws);
    }
    if let Some(p) = crate::platform::which("node-gyp") {
        return Some(p);
    }
    let rt = crate::platform::bitx_dir().join("runtime");
    for e in fs::read_dir(&rt).into_iter().flatten().flatten() {
        let p = e.path().join("node_modules").join(".bin").join("node-gyp");
        if p.exists() {
            return Some(p);
        }
    }
    let node = crate::platform::canonicalize(crate::platform::which("node")?).ok()?;
    let node_dir = node.parent()?;
    let js = [
        node_dir.join("../lib/node_modules/npm/node_modules/node-gyp/bin/node-gyp.js"),
        node_dir.join("node_modules/npm/node_modules/node-gyp/bin/node-gyp.js"),
    ]
    .into_iter()
    .find(|p| p.is_file())?;
    let js = crate::platform::canonicalize(js).ok()?;
    let bin_dir = crate::platform::bitx_dir().join("node-gyp-bin");
    // an absolute link: ~/.bitx may sit behind a symlinked directory (/var → /private/var), where a relative one breaks
    #[cfg(unix)]
    crate::platform::link_file(&js, &bin_dir.join("node-gyp")).ok()?;
    #[cfg(windows)]
    crate::platform::link_bin(&js, &bin_dir, "node-gyp").ok()?;
    Some(bin_dir.join("node-gyp"))
}

/// `<package>/node_modules/.bin`: its dependencies' commands, as pnpm links them for its scripts (bufferutil's
/// `node-gyp-build`, prebuild-install…). The dependencies are its siblings in the virtual store's
/// `.pnpm/<node>/node_modules/`.
fn link_dependency_bins(dir: &Path, name: &str) {
    let deps_dir = if name.starts_with('@') {
        dir.parent().and_then(Path::parent)
    } else {
        dir.parent()
    };
    let Some(deps_dir) = deps_dir else { return };
    let bin_dir = dir.join("node_modules").join(".bin");
    let mut deps: Vec<(String, PathBuf)> = Vec::new();
    for e in fs::read_dir(deps_dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with('@') {
            for s in fs::read_dir(e.path()).into_iter().flatten().flatten() {
                deps.push((format!("{n}/{}", s.file_name().to_string_lossy()), s.path()));
            }
        } else if !n.starts_with('.') {
            deps.push((n, e.path()));
        }
    }
    for (dep, at) in deps.into_iter().filter(|(d, _)| d != name) {
        let Ok(pj) = fs::read(at.join("package.json"))
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(serde_json::from_slice::<Value>(&b)?))
        else {
            continue;
        };
        let bins: Vec<(String, String)> = match &pj["bin"] {
            Value::String(s) => vec![(
                dep.rsplit('/').next().unwrap_or(&dep).to_string(),
                s.clone(),
            )],
            Value::Object(m) => m
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                .collect(),
            _ => continue,
        };
        for (cmd, rel) in bins {
            let _ =
                crate::platform::link_bin(&at.join(rel.trim_start_matches("./")), &bin_dir, &cmd);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_script(
    dir: &Path,
    nm: &Path,
    ws_root: &Path,
    name: &str,
    version: &str,
    event: &str,
    script: &str,
    node_gyp: Option<&Path>,
    limit: std::time::Duration,
) -> Result<()> {
    link_dependency_bins(dir, name);
    // PATH: the package's own bins, the workspace's, and node-gyp's directory when one was found
    let mut path_dirs: Vec<PathBuf> = vec![dir.join("node_modules").join(".bin"), nm.join(".bin")];
    if let Some(g) = node_gyp.and_then(|g| g.parent()) {
        path_dirs.push(g.to_path_buf());
    }
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        path_dirs
            .into_iter()
            .chain(std::env::split_paths(&inherited)),
    )?;
    let mut cmd = crate::platform::shell(script);
    // Bit's own credentials stay out of third-party scripts (npm and pnpm pass the whole environment; bitx keeps its
    // tokens to itself)
    for (k, _) in std::env::vars_os() {
        let key = k.to_string_lossy().to_uppercase();
        if key.starts_with("BIT_")
            && (key.contains("TOKEN") || key.contains("PASSWORD") || key.contains("SECRET"))
        {
            cmd.env_remove(&k);
        }
    }
    cmd.current_dir(dir)
        .env("PATH", path)
        .env("npm_lifecycle_event", event)
        .env("npm_package_name", name)
        .env("npm_package_version", version)
        .env("INIT_CWD", ws_root);
    if let Some(g) = node_gyp {
        cmd.env("npm_config_node_gyp", g);
    }
    // bounded as the workspace's own lifecycle scripts are: one that never finishes (it waits on input, or starts a
    // server) is stopped with everything it started, instead of holding the install forever (`limit`:
    // BITX_LIFECYCLE_TIMEOUT)
    cmd.stdin(std::process::Stdio::null());
    let (status, _, stderr) = crate::package_script::output_within(&mut cmd, Some(limit))
        .with_context(|| format!("running {event} of {name}"))?;
    let tail: String = String::from_utf8_lossy(&stderr)
        .lines()
        .rev()
        .take(15)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    let tail = if tail.is_empty() {
        String::new()
    } else {
        format!(":\n{tail}")
    };
    match status {
        Some(st) if st.success() => Ok(()),
        Some(st) => anyhow::bail!("exit {}{tail}", st.code().map(|c| c.to_string()).unwrap_or_else(|| "signal".into())),
        None => anyhow::bail!("{name}@{version}'s {event} script didn't finish within {}s: stopped (BITX_LIFECYCLE_TIMEOUT sets the limit){tail}", limit.as_secs()),
    }
}

/// The isolated layout's directory of a node: `node_modules/.pnpm/<node>/node_modules/<name>`.
pub fn isolated_location(pnpm: &Path, node: &str) -> Vec<PathBuf> {
    parse_node_id(node)
        .map(|(name, _)| vec![pnpm.join(node_dir(node)).join("node_modules").join(name)])
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn policy_verdicts() {
        let p = Policy::load(
            &json!({ "allowScripts": { "a": true, "b": false, "c": "warn", "d@2.0.0": true } }),
        )
        .unwrap();
        assert_eq!(p.verdict("a", "1.0.0"), Verdict::Run);
        assert_eq!(p.verdict("b", "1.0.0"), Verdict::Block);
        assert_eq!(p.verdict("c", "1.0.0"), Verdict::Warn);
        assert_eq!(p.verdict("d", "2.0.0"), Verdict::Run);
        assert_eq!(p.verdict("d", "1.0.0"), Verdict::Block);
        assert_eq!(p.verdict("unlisted", "1.0.0"), Verdict::Block);
        let all = Policy::load(&json!({ "dangerouslyAllowAllScripts": true, "neverBuiltDependencies": ["x"], "allowScripts": { "y": false } })).unwrap();
        assert_eq!(all.verdict("anything", "1.0.0"), Verdict::Run);
        assert_eq!(all.verdict("x", "1.0.0"), Verdict::Block);
        assert_eq!(all.verdict("y", "1.0.0"), Verdict::Block);
    }

    #[test]
    fn implicit_node_gyp_and_own_copies() {
        let base = std::env::temp_dir().join(format!("bitx-scripts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let pkg = base.join("pkg");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{"name":"pkg","scripts":{"postinstall":"echo hi"}}"#,
        )
        .unwrap();
        fs::write(pkg.join("binding.gyp"), "{}").unwrap();
        assert_eq!(
            lifecycle_scripts(&pkg),
            vec![
                ("install".to_string(), "node-gyp rebuild".to_string()),
                ("postinstall".to_string(), "echo hi".to_string())
            ]
        );
        // a hard link into a "store" becomes the package's own copy: rewriting it leaves the store as it was
        let store = base.join("store-file");
        fs::write(&store, "original").unwrap();
        fs::hard_link(&store, pkg.join("index.js")).unwrap();
        own_copy(&pkg).unwrap();
        fs::write(pkg.join("index.js"), "changed by a script").unwrap();
        assert_eq!(fs::read_to_string(&store).unwrap(), "original");
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn a_script_that_never_finishes_is_stopped() {
        let base = std::env::temp_dir().join(format!("bitx-scripts-hang-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let pkg = base.join("node_modules").join("hangs");
        fs::create_dir_all(&pkg).unwrap();
        // a grandchild holding the pipes too: the kill takes the whole group, and the run doesn't wait on it
        let started = std::time::Instant::now();
        let e = run_script(
            &pkg,
            &base.join("node_modules"),
            &base,
            "hangs",
            "1.0.0",
            "postinstall",
            "sleep 60 & sleep 60",
            None,
            std::time::Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "took {:?}",
            started.elapsed()
        );
        let msg = format!("{e:#}");
        assert!(
            msg.contains("hangs@1.0.0's postinstall script didn't finish within 1s"),
            "{msg}"
        );
        assert!(msg.contains("BITX_LIFECYCLE_TIMEOUT"), "{msg}");
        let _ = fs::remove_dir_all(&base);
    }
}
