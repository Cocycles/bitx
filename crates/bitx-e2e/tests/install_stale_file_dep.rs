//! A workspace component is linked into its dependents as a directory (`file:<its dir>`). Dependency graphs saved by
//! older Bit versions can keep that `file:` reference for a component dependency (legacy's `dropOrphanFilePkgs`
//! recovers such graphs). Once that component leaves the workspace - a switch to a lane without it, a removed .bitmap
//! entry, its directory deleted - the reference is stale: install never asks a registry for a `file:` version. It
//! drops the stale entry and installs the version the dependent records (its Version object) from the registry, as
//! legacy's install does; while the component is in the workspace, it's linked as before.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::io::{Read, Write};

const R: &str = "acme.ws";
const DR: &str = "teambit.dependencies/dependency-resolver";
const PKG: &str = "@acme/ws.templates.component";
const DIR: &str = "ws/templates/component";

fn set_lockfile_pnpm(h: &Helper) {
    let src = h.read("workspace.jsonc");
    let at = src.find(&format!("\"{DR}\": {{")).unwrap_or_else(|| panic!("no {DR}: {src}")) + DR.len() + 5;
    h.write("workspace.jsonc", &format!("{}\n    \"lockfile\": \"pnpm\",{}", &src[..at], &src[at..]));
}

/// Every scope object containing `from`, rewritten with `to` in its place (header length updated, same hash/path);
/// how many.
fn replace_in_objects(h: &Helper, from: &str, to: &str) -> usize {
    let mut n = 0;
    for dir in fs::read_dir(h.path(".bit/objects")).unwrap().flatten() {
        for f in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let mut plain = Vec::new();
            if flate2::read::ZlibDecoder::new(fs::File::open(f.path()).unwrap()).read_to_end(&mut plain).is_err() {
                continue;
            }
            let Some(nul) = plain.iter().position(|b| *b == 0) else { continue };
            let body = String::from_utf8_lossy(&plain[nul + 1..]).to_string();
            if !body.contains(from) {
                continue;
            }
            let header = String::from_utf8_lossy(&plain[..nul]).to_string();
            let body = body.replace(from, to);
            let prefix = header.rsplit_once(' ').unwrap().0;
            let mut out = format!("{prefix} {}\0", body.len()).into_bytes();
            out.extend_from_slice(body.as_bytes());
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(&out).unwrap();
            fs::write(f.path(), e.finish().unwrap()).unwrap();
            n += 1;
        }
    }
    n
}

/// `templates/component` (at `ws/templates/component`) and `app`, which requires it, tagged; the registry serves the
/// templates component's package at its tag. Installed with `"lockfile": "pnpm"` (pnpm-lock.yaml injects the
/// templates component as `file:ws/templates/component`), and app's stored dependency graph made one an older Bit
/// saved: the templates component at `file:ws/templates/component`, not at its version.
fn workspace() -> Helper {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&[]);
    reg.route_all(&h);
    reg.publish_default_env_types(&h);
    let component_id = json!({ "componentId": { "scope": R, "name": "templates/component", "version": "0.0.1" } });
    reg.publish(&h, &Package::new(PKG, "0.0.1").manifest(component_id).file("index.js", "module.exports = 'published';\n"));
    h.keep(reg);
    h.write(&format!("{DIR}/index.js"), "module.exports = 'local';\n");
    h.write("ws/app/index.js", &format!("module.exports = require('{PKG}');\n"));
    h.bit(&format!("add {DIR} --id templates/component"));
    h.bit("add ws/app --id app");
    set_lockfile_pnpm(&h);
    h.bit("install");
    h.bit("tag -m first");
    h.bit("install");
    let lock = h.read("pnpm-lock.yaml");
    assert!(lock.contains(&format!("'{PKG}@file:{DIR}'")), "the templates component is injected: {lock}");
    let n = replace_in_objects(&h, &format!("\"{PKG}@0.0.1\""), &format!("\"{PKG}@file:{DIR}\""));
    assert!(n >= 1, "no stored graph records {PKG}@0.0.1");
    h
}

/// .bitmap without the templates component (what a switch to a lane without it leaves).
fn drop_from_bitmap(h: &Helper) {
    let text = h.read(".bitmap");
    let at = text.find('{').unwrap();
    let mut bitmap: Value = serde_json::from_str(&text[at..]).unwrap();
    bitmap.as_object_mut().unwrap().shift_remove("templates/component").unwrap_or_else(|| panic!("no templates/component: {bitmap}"));
    h.write(".bitmap", &format!("{}{}\n", &text[..at], serde_json::to_string_pretty(&bitmap).unwrap()));
}

/// What `require('@acme/ws.templates.component')` loads from app's directory: its index.js.
fn installed_index(h: &Helper) -> String {
    h.read(&format!("node_modules/{PKG}/index.js"))
}

fn installed_version(h: &Helper) -> String {
    let v: Value = serde_json::from_str(&h.read(&format!("node_modules/{PKG}/package.json"))).unwrap();
    v["version"].as_str().unwrap().to_string()
}

#[test]
fn a_component_that_left_the_workspace_is_installed_at_its_recorded_version() {
    let h = workspace();
    // (its directory still there)
    drop_from_bitmap(&h);
    let out = h.run("install");
    assert!(out.ok, "{}", out.out);
    assert!(!out.out.contains("file:"), "{}", out.out);
    assert_eq!(installed_version(&h), "0.0.1");
    assert!(installed_index(&h).contains("published"), "{}", installed_index(&h));
    // nothing local recorded for it
    assert!(!h.read("bit.lock").contains("file:"), "{}", h.read("bit.lock"));
    assert!(!h.read("pnpm-lock.yaml").contains(&format!("{PKG}@file:")), "{}", h.read("pnpm-lock.yaml"));
}

#[test]
fn a_component_whose_directory_is_gone_is_installed_at_its_recorded_version() {
    let h = workspace();
    drop_from_bitmap(&h);
    fs::remove_dir_all(h.path(DIR)).unwrap();
    let out = h.run("install");
    assert!(out.ok, "{}", out.out);
    assert_eq!(installed_version(&h), "0.0.1");
}

#[test]
fn a_component_that_left_is_installed_from_a_legacy_pnpm_lock_too() {
    let h = workspace();
    drop_from_bitmap(&h);
    // (no bit.lock: the versions come from pnpm-lock.yaml, as a legacy Bit install wrote it)
    h.remove("bit.lock");
    fs::remove_dir_all(h.path("node_modules")).unwrap();
    let out = h.run("install");
    assert!(out.ok, "{}", out.out);
    assert_eq!(installed_version(&h), "0.0.1");
}

#[test]
fn a_component_still_in_the_workspace_stays_linked() {
    let h = workspace();
    fs::remove_dir_all(h.path("node_modules")).unwrap();
    let out = h.run("install");
    assert!(out.ok, "{}", out.out);
    assert!(installed_index(&h).contains("local"), "{}", installed_index(&h));
}
