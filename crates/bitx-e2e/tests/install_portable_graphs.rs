//! A component's stored dependency graph is installed on other machines - wherever the component is imported. One saved
//! where the component was snapped behind a private registry mirror can record that mirror's copy of a package (its
//! `_external` copy of a repository, under the package's published name and version) with that copy's tarball URL and
//! integrity: a host the importer can't reach, bytes the registry doesn't serve under that name and version.
//!
//! - Importing such a graph resolves that package again from the importer's registry, as a fresh install resolves it,
//!   keeps the rest of the graph, and says so. Nothing the importer's own workspace recorded vouches for those bytes.
//! - The same pin in the workspace's own bit.lock still fails: what a workspace locked is never replaced by other bytes
//!   under the name (a private package's public namesake, as like as not).
//! - A snap records no such source: the graph keeps the package by name and version, without the mirror's tarball URL
//!   or integrity, and the snap says which.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

const R: &str = "org.portable";
const PKG: &str = "pg-dep";
/// an integrity no tarball has: the mirror's copy
const MIRROR_INTEGRITY: &str = "sha512-rbjkfo2g96LfZu27yDrB/JXQUxj/zl9cpxSkhTzaE21MxmYAlc27AiyKrkIWS8l0DJZOon/tNneDe0BI3EKPmg==";
/// the mirror's copy of a repository's branch, on a host that doesn't resolve (RFC 2606's `.invalid`)
const MIRROR_TARBALL: &str = "http://mirror.invalid/api/npm/npm-remote/_external/owner-pg-dep-master.tar.gz";

/// Each object in the scope directory `objects` as (path, header, body).
fn objects(objects: &Path) -> Vec<(std::path::PathBuf, String, String)> {
    let mut out = Vec::new();
    for dir in fs::read_dir(objects).unwrap().flatten() {
        for f in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let mut plain = Vec::new();
            if flate2::read::ZlibDecoder::new(fs::File::open(f.path()).unwrap()).read_to_end(&mut plain).is_err() {
                continue;
            }
            let Some(nul) = plain.iter().position(|b| *b == 0) else { continue };
            out.push((f.path(), String::from_utf8_lossy(&plain[..nul]).to_string(), String::from_utf8_lossy(&plain[nul + 1..]).to_string()));
        }
    }
    out
}

/// Every object in `objects` containing `from`, rewritten with `to` in its place (header length updated, same
/// hash/path); how many.
fn replace_in_objects(objects_dir: &Path, from: &str, to: &str) -> usize {
    let mut n = 0;
    for (path, header, body) in objects(objects_dir) {
        if !body.contains(from) {
            continue;
        }
        let body = body.replace(from, to);
        let prefix = header.rsplit_once(' ').unwrap().0;
        let mut out = format!("{prefix} {}\0", body.len()).into_bytes();
        out.extend_from_slice(body.as_bytes());
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(&out).unwrap();
        fs::write(path, e.finish().unwrap()).unwrap();
        n += 1;
    }
    n
}

/// The stored dependency graphs in `objects` that record `PKG`.
fn graphs_with_pkg(objects_dir: &Path) -> Vec<Value> {
    objects(objects_dir)
        .into_iter()
        .filter(|(_, _, body)| body.contains("\"schemaVersion\":\"2.0\"") && body.contains(&format!("\"{PKG}@1.0.0\"")))
        .filter_map(|(_, _, body)| serde_json::from_str(&body).ok())
        .collect()
}

/// comp1, requiring `PKG`, installed from a registry that serves `PKG@1.0.0` (and the default env's types) and tagged:
/// its graph recorded. The registry's integrity of `PKG@1.0.0`.
fn tagged() -> (Helper, String) {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&[]);
    reg.route_all(&h);
    reg.publish_default_env_types(&h);
    reg.publish(&h, &Package::new(PKG, "1.0.0").file("index.js", "module.exports = 'published';\n"));
    let published = reg.packument(PKG).unwrap()["versions"]["1.0.0"]["dist"]["integrity"].as_str().unwrap().to_string();
    h.keep(reg);
    h.write("comp1/index.js", &format!("module.exports = require('{PKG}');\n"));
    h.bit("add comp1");
    h.bit(&format!("install {PKG}"));
    h.bit("tag -m first");
    (h, published)
}

/// The graph of an exported component recorded `PKG@1.0.0` as a private registry mirror's copy (its unreachable tarball
/// URL, an integrity the registry doesn't serve); a fresh workspace imports the component: `PKG` is resolved again from
/// the registry, installed, recorded in bit.lock with the registry's integrity, and the install says so.
#[test]
fn a_stored_graph_entry_the_mirror_served_is_resolved_again_from_the_registry() {
    let (h, published) = tagged();
    h.bit("export");
    let n = replace_in_objects(&h.remote(R).join("objects"), &format!("{{\"integrity\":\"{published}\"}}"), &format!("{{\"tarball\":\"{MIRROR_TARBALL}\",\"integrity\":\"{MIRROR_INTEGRITY}\"}}"));
    assert!(n >= 1, "no exported graph records {PKG}'s integrity");
    let h2 = h.another_workspace("importer", R);
    let out = h2.bit(&format!("import {R}/comp1"));
    assert!(out.contains("resolved again from the registry"), "{out}");
    assert!(out.contains(&format!("{PKG}@1.0.0 (mirror.invalid doesn't resolve")), "{out}");
    assert!(!out.contains("not installed in its place"), "{out}");
    let pj: Value = serde_json::from_str(&h2.read(&format!("node_modules/{PKG}/package.json"))).unwrap();
    assert_eq!(pj["version"], "1.0.0");
    let lock = h2.read("bit.lock");
    assert!(lock.contains(&published) && !lock.contains(MIRROR_INTEGRITY) && !lock.contains("mirror.invalid"), "{lock}");
    // installed as resolved: the next install has nothing to resolve again
    let again = h2.bit("install");
    assert!(!again.contains("resolved again from the registry"), "{again}");
}

/// The same pin in the workspace's own bit.lock: strict - the registry's other bytes are never installed in its place.
#[test]
fn the_same_pin_in_the_workspace_lock_still_fails() {
    let (h, published) = tagged();
    let lock = h.read("bit.lock");
    let (head, body): (Vec<&str>, Vec<&str>) = lock.lines().partition(|l| l.starts_with('#'));
    let mut v: Value = serde_json::from_str(&body.join("\n")).unwrap();
    let mut pinned = 0;
    for (id, p) in v["packages"]["resolved"].as_object_mut().unwrap() {
        if id.starts_with(&format!("{PKG}@1.0.0")) {
            assert_eq!(p["integrity"], published.as_str(), "{lock}");
            p["integrity"] = MIRROR_INTEGRITY.into();
            p["tarball"] = MIRROR_TARBALL.into();
            pinned += 1;
        }
    }
    assert_eq!(pinned, 1, "{lock}");
    h.write("bit.lock", &format!("{}\n{}\n", head.join("\n"), serde_json::to_string_pretty(&v).unwrap()));
    fs::remove_dir_all(h.path("node_modules")).unwrap();
    let out = h.fails("install");
    assert!(out.contains("not installed in its place"), "{out}");
    assert!(!out.contains("resolved again from the registry"), "{out}");
}

/// A snap of a workspace whose bit.lock pins `PKG` to the mirror's copy: its graph records `PKG@1.0.0` by name and
/// version only - no tarball URL, no integrity - and the snap says so.
#[test]
fn a_snap_records_no_private_mirror_source() {
    let (h, published) = tagged();
    let lock = h.read("bit.lock");
    let (head, body): (Vec<&str>, Vec<&str>) = lock.lines().partition(|l| l.starts_with('#'));
    let mut v: Value = serde_json::from_str(&body.join("\n")).unwrap();
    for (id, p) in v["packages"]["resolved"].as_object_mut().unwrap() {
        if id.starts_with(&format!("{PKG}@1.0.0")) {
            p["tarball"] = MIRROR_TARBALL.into();
        }
    }
    h.write("bit.lock", &format!("{}\n{}\n", head.join("\n"), serde_json::to_string_pretty(&v).unwrap()));
    h.write("comp1/index.js", &format!("module.exports = require('{PKG}') + '!';\n"));
    let out = h.bit("tag -m second");
    assert!(out.contains("dependency graphs recorded without these packages' source"), "{out}");
    assert!(out.contains(&format!("{PKG}@1.0.0 (its tarball is a private registry mirror's `_external` copy")), "{out}");
    let graphs = graphs_with_pkg(&h.path(".bit/objects"));
    assert!(graphs.len() >= 2, "both tags' graphs: {graphs:?}");
    let latest: Vec<&Value> = graphs.iter().filter(|g| g["packages"][format!("{PKG}@1.0.0")].get("resolution").is_none()).collect();
    assert_eq!(latest.len(), 1, "one graph records {PKG} without a resolution: {graphs:?}");
    let text = serde_json::to_string(latest[0]).unwrap();
    assert!(!text.contains("mirror.invalid") && !text.contains(&published), "{text}");
    // its dependents still name it
    assert!(latest[0]["edges"].as_array().unwrap().iter().any(|e| e["neighbours"].as_array().is_some_and(|n| n.iter().any(|n| n["id"] == format!("{PKG}@1.0.0")))), "{text}");
}
