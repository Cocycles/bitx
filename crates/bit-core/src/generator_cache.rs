//! The generator host's template lists, kept across `bitx templates` runs: listing them starts Node and loads every
//! configured env's code (seconds on a slow machine), and the answer only changes when something it was made from
//! does. A list is kept under a key of all of that - this bitx (its version and executable, the host script), Bit's
//! runtime and the core templates' versions, the host's job (the envs and the files they load from), each env's
//! package.json (its exact version) and, for an env that is a workspace component, the files of its dist and of the
//! workspace components it imports, the workspace's generator config and its install graph - so a hit is the list the
//! host would answer now. In a workspace: node_modules/.cache/bitx/templates-<key>.json; outside one (the starters):
//! ~/.bitx/cache/templates/templates-<key>.json. `BITX_NO_TEMPLATES_CACHE=1` (or `BITX_NO_CACHE=1`) skips it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// A workspace env's dist files looked at, at most (a key past them is the stamp of what was looked at)
const MAX_DIST_FILES: usize = 20_000;
/// A cached list no run has written for this long is removed when another one is written
const STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(14 * 24 * 60 * 60);

/// `BITX_NO_TEMPLATES_CACHE=1` / `BITX_NO_CACHE=1`: the lists are made by the host each time, neither read nor written
pub fn disabled() -> bool {
    std::env::var_os("BITX_NO_TEMPLATES_CACHE").is_some_and(|v| !v.is_empty() && v != "0") || crate::workspace::stat_cache::no_cache()
}

/// Where the lists are kept: the workspace's node_modules/.cache/bitx (a workspace without node_modules yet: the
/// global one, the workspace's path in the key), else ~/.bitx/cache/templates
pub fn dir(ws_root: Option<&Path>) -> PathBuf {
    match ws_root.map(|r| r.join("node_modules")).filter(|nm| nm.is_dir()) {
        Some(nm) => nm.join(".cache").join("bitx"),
        None => crate::platform::bitx_dir().join("cache").join("templates"),
    }
}

/// The key of a list: sha1 of everything it is made from (see the module's docs). `bitx` is this bitx's identity,
/// `runtime` the runtimes' versions, `job` what the host is asked (its sources), `envs` [`env_stamp`] of each of
/// its envs, `generator_config` workspace.jsonc's `teambit.generator/generator`, `install` the install graph's stamp
/// and `ws_root` the workspace (outside one: none).
pub fn key(bitx: &str, runtime: &str, job: &Value, envs: &[String], generator_config: &Value, install: &str, ws_root: Option<&Path>) -> String {
    let input = json!({
        "v": 1,
        "bitx": bitx,
        "runtime": runtime,
        "job": job,
        "envs": envs,
        "generatorConfig": generator_config,
        "install": install,
        "workspace": ws_root.map(|r| r.display().to_string()),
    });
    crate::hash::sha1_hex(input.to_string().as_bytes())
}

/// This bitx: its build (version and executable) and the host script it runs
pub fn bitx_identity(host_script: &str) -> String {
    format!("{}|{}", crate::workspace::stat_cache::build_stamp(), crate::hash::sha1_hex(host_script.as_bytes()))
}

/// A file's size and modification time
fn stamp(p: &Path) -> String {
    std::fs::metadata(p)
        .ok()
        .map(|m| format!("{}-{}", m.len(), m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0)))
        .unwrap_or_default()
}

/// The install graph's stamp (an install that resolved other packages changes it), "" without one
pub fn install_stamp(ws_root: &Path) -> String {
    stamp(&ws_root.join("node_modules").join(crate::install::GRAPH_FILE))
}

/// The package directory an env's main file is in: the nearest directory above it with a package.json
fn package_dir(main: &Path) -> Option<PathBuf> {
    main.ancestors().skip(1).find(|d| d.join("package.json").is_file()).map(Path::to_path_buf)
}

fn read_json(p: &Path) -> Option<Value> {
    std::fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

/// What an env's templates are made from, as a string that changes when they may: its main file's real path (an
/// installed package's path names its version), its package.json (its exact version, its dependencies) and - an env
/// that is a workspace component (`_bit_local`), whose files change without its version doing - its dist files and
/// those of the workspace components its dist imports, by size and modification time.
pub fn env_stamp(ws_root: &Path, main: &Path) -> String {
    let real = crate::platform::canonicalize(main).unwrap_or_else(|_| main.to_path_buf());
    let Some(pkg) = package_dir(main) else { return format!("{}|{}", real.display(), stamp(main)) };
    let pj_bytes = std::fs::read(pkg.join("package.json")).unwrap_or_default();
    let mut out = format!("{}|{}", real.display(), crate::hash::sha1_hex(&pj_bytes));
    let local = serde_json::from_slice::<Value>(&pj_bytes).ok().is_some_and(|v| v["_bit_local"] == true);
    if local {
        let mut seen = HashSet::new();
        let mut files = Vec::new();
        local_closure(&ws_root.join("node_modules"), &pkg, &mut seen, &mut files);
        files.sort();
        out.push('|');
        out.push_str(&crate::hash::sha1_hex(files.join("\n").as_bytes()));
    }
    out
}

/// `pkg`'s dist files (`<pkg>|<relative path>|<stamp>`), then those of the workspace components its dist files name
/// (`@scope/name` packages whose node_modules package is a workspace component's), each package once
fn local_closure(nm: &Path, pkg: &Path, seen: &mut HashSet<PathBuf>, files: &mut Vec<String>) {
    let real = crate::platform::canonicalize(pkg).unwrap_or_else(|_| pkg.to_path_buf());
    if !seen.insert(real) || files.len() >= MAX_DIST_FILES {
        return;
    }
    let dist = pkg.join("dist");
    let mut stack = vec![dist.clone()];
    let mut imports: HashSet<String> = HashSet::new();
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if e.file_name() != "node_modules" {
                    stack.push(p);
                }
                continue;
            }
            if files.len() >= MAX_DIST_FILES {
                return;
            }
            let rel = p.strip_prefix(&dist).unwrap_or(&p).to_string_lossy().replace('\\', "/");
            files.push(format!("{}|{rel}|{}", pkg.display(), stamp(&p)));
            if rel.ends_with(".js") || rel.ends_with(".cjs") || rel.ends_with(".mjs") {
                if let Ok(src) = std::fs::read_to_string(&p) {
                    imports.extend(scoped_specifiers(&src));
                }
            }
        }
    }
    let mut imports: Vec<String> = imports.into_iter().collect();
    imports.sort();
    for name in imports {
        let dep = nm.join(&name);
        if read_json(&dep.join("package.json")).is_some_and(|v| v["_bit_local"] == true) {
            local_closure(nm, &dep, seen, files);
        }
    }
}

/// The `@scope/name` packages a JavaScript file names in quotes (its imports and requires, subpaths dropped)
fn scoped_specifiers(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    while let Some(at) = src[i..].find("@").map(|n| n + i) {
        i = at + 1;
        let Some(&q) = at.checked_sub(1).and_then(|p| bytes.get(p)) else { continue };
        if !matches!(q, b'"' | b'\'' | b'`') {
            continue;
        }
        let rest = &src[at..];
        let Some(end) = rest.find(q as char) else { continue };
        let spec = &rest[..end];
        let mut parts = spec.splitn(3, '/');
        let (Some(scope), Some(name)) = (parts.next(), parts.next()) else { continue };
        let ok = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'));
        if ok(&scope[1..]) && ok(name) {
            out.push(format!("{scope}/{name}"));
        }
    }
    out
}

/// The list kept under `key`, when there is one
pub fn read(dir: &Path, key: &str) -> Option<Value> {
    let v = read_json(&dir.join(format!("templates-{key}.json")))?;
    (v["key"] == key && v["templates"].as_array().is_some_and(|a| !a.is_empty())).then_some(v)
}

/// Keeps the host's answer `v` under `key`: a list with templates only (a failed host's answer is never kept), written
/// whole then renamed (a run reading it beside this one never reads half of it); lists not written for weeks go.
pub fn write(dir: &Path, key: &str, v: &Value) {
    if !v["templates"].as_array().is_some_and(|a| !a.is_empty()) || v.get("error").is_some_and(|e| !e.is_null()) {
        return;
    }
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let path = dir.join(format!("templates-{key}.json"));
    let tmp = dir.join(format!("templates-{key}.json.{}", std::process::id()));
    let body = json!({ "key": key, "templates": v["templates"] });
    if serde_json::to_vec(&body).is_ok_and(|b| std::fs::write(&tmp, b).is_ok()) && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.starts_with("templates-") && n.contains(".json") && e.path() != path {
            let old = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|a| a > STALE_AFTER);
            if old {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bitx-templates-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_file(p: &Path, body: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn base_key(bitx: &str, envs: &[String], config: &Value) -> String {
        key(bitx, "generators-1|bit-2", &json!({ "mode": "list", "sources": [] }), envs, config, "", None)
    }

    #[test]
    fn the_key_changes_with_bitx_runtime_config_and_envs() {
        let cfg = json!({ "envs": ["a.b/env"] });
        let k = base_key("1.0.0", &["e@1".into()], &cfg);
        assert_eq!(k, base_key("1.0.0", &["e@1".into()], &cfg), "stable");
        assert_ne!(k, base_key("1.0.1", &["e@1".into()], &cfg), "another bitx");
        assert_ne!(k, base_key("1.0.0", &["e@2".into()], &cfg), "another env stamp");
        assert_ne!(k, base_key("1.0.0", &["e@1".into()], &json!({ "envs": ["a.b/env", "c.d/env"] })), "another generator config");
        assert_ne!(k, key("1.0.0", "generators-1|bit-3", &json!({ "mode": "list", "sources": [] }), &["e@1".into()], &cfg, "", None), "another runtime");
        assert_ne!(k, key("1.0.0", "generators-1|bit-2", &json!({ "mode": "list", "sources": [] }), &["e@1".into()], &cfg, "9-9", None), "another install");
    }

    #[test]
    fn an_installed_envs_stamp_follows_its_version() {
        let ws = tmp("installed");
        let pkg = ws.join("node_modules/@org/envs.gen");
        write_file(&pkg.join("package.json"), r#"{"name":"@org/envs.gen","version":"1.0.0"}"#);
        write_file(&pkg.join("dist/gen.bit-env.js"), "module.exports = class {}");
        let main = pkg.join("dist/gen.bit-env.js");
        let a = env_stamp(&ws, &main);
        assert_eq!(a, env_stamp(&ws, &main));
        write_file(&pkg.join("package.json"), r#"{"name":"@org/envs.gen","version":"1.0.1"}"#);
        assert_ne!(a, env_stamp(&ws, &main), "a new version");
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn a_workspace_envs_stamp_follows_its_dist_and_its_local_imports() {
        let ws = tmp("local");
        let nm = ws.join("node_modules");
        let env = nm.join("@org/envs.gen");
        let tpl = nm.join("@org/templates.react");
        write_file(&env.join("package.json"), r#"{"name":"@org/envs.gen","version":"0.0.0-abc","_bit_local":true}"#);
        write_file(&env.join("dist/gen.bit-env.js"), "const t = require(\"@org/templates.react/dist/x\"); require('@other/pkg');");
        write_file(&tpl.join("package.json"), r#"{"name":"@org/templates.react","_bit_local":true}"#);
        write_file(&tpl.join("dist/index.js"), "exports.a = 1;");
        let main = env.join("dist/gen.bit-env.js");
        let a = env_stamp(&ws, &main);
        assert_eq!(a, env_stamp(&ws, &main), "stable");
        // the env's dist rebuilt (another size)
        write_file(&env.join("dist/gen.bit-env.js"), "const t = require(\"@org/templates.react/dist/x\"); require('@other/pkg'); // rebuilt");
        let b = env_stamp(&ws, &main);
        assert_ne!(a, b, "the env's dist changed");
        // a workspace component it imports, rebuilt
        write_file(&tpl.join("dist/index.js"), "exports.a = 22;");
        let c = env_stamp(&ws, &main);
        assert_ne!(b, c, "an imported workspace component's dist changed");
        // a new dist file
        write_file(&env.join("dist/more.js"), "");
        assert_ne!(c, env_stamp(&ws, &main), "a dist file added");
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn scoped_specifiers_are_the_quoted_packages() {
        let s = scoped_specifiers(r#"import a from "@a/b"; require('@c/d/dist/e.js'); const m = "me@x.com"; `@t/u`; "@bad""#);
        assert_eq!(s, vec!["@a/b", "@c/d", "@t/u"]);
    }

    #[test]
    fn only_lists_with_templates_are_kept_and_read() {
        let d = tmp("rw");
        write(&d, "k1", &json!({ "templates": [] }));
        assert!(read(&d, "k1").is_none(), "an empty list isn't kept");
        write(&d, "k2", &json!({ "error": "boom", "templates": [{ "name": "x" }] }));
        assert!(read(&d, "k2").is_none(), "an error isn't kept");
        write(&d, "k3", &json!({ "templates": [{ "name": "x" }] }));
        assert_eq!(read(&d, "k3").unwrap()["templates"][0]["name"], "x");
        assert!(read(&d, "k4").is_none());
        // (no temp file left)
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
