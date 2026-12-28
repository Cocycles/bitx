//! A workspace with no bit.lock and no pnpm-lock.yaml installs what the components' stored dependency graphs record,
//! and every package it lays out has its own dependencies linked next to it - as an install from a lockfile does.
//! A package only a stored graph describes (a graph records it as a peer variant, `bundler@5.0.0(minifier@1.0.0)`)
//! that a package resolved now from the registry depends on was laid out bare: none of its dependencies linked, so
//! Node found whatever was hoisted in their place - an old major without the named export it calls ("validate is not
//! a function").
//!
//! Offline: the packages are the case's own, from its local npm registry.

use crate::common;

use common::*;
use std::fs;
use std::io::{Read, Write};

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

fn pkg(name: &str, version: &str, manifest: Value) -> Package {
    Package::new(name, version).manifest(manifest)
}

/// `schema` 1 has no `validate`; 2 does. `bundler` declares `schema@^2` (and an optional peer, so a graph records it
/// as a peer variant); two older packages pin `schema@1`, so 1 is what's hoisted. `preview`, outside every graph,
/// depends on `bundler` and `dev-server`, which depends on `bundler` too.
fn packages() -> Vec<Package> {
    vec![
        pkg("schema", "1.0.0", json!({})).file("index.js", "module.exports = function legacy() { return 'v1'; };\n"),
        pkg("schema", "2.0.0", json!({})).file("index.js", "exports.validate = () => 'v2';\n"),
        pkg("bundler-helper", "1.0.0", json!({})).file("index.js", "module.exports = 'helper';\n"),
        pkg("minifier", "1.0.0", json!({})).file("index.js", "module.exports = 'min';\n"),
        pkg(
            "bundler",
            "5.0.0",
            json!({
                "dependencies": { "schema": "^2.0.0", "bundler-helper": "^1.0.0" },
                "peerDependencies": { "minifier": "*" },
                "peerDependenciesMeta": { "minifier": { "optional": true } }
            }),
        )
        .file("index.js", "const { validate } = require('schema');\nrequire('bundler-helper');\nmodule.exports = () => validate();\n"),
        // the component's way to bundler: next to the minifier its optional peer takes (the root has none)
        pkg("kit", "1.0.0", json!({ "dependencies": { "bundler": "^5.0.0", "minifier": "^1.0.0" } })).file("index.js", "module.exports = require('bundler');\n"),
        pkg("dev-server", "4.0.0", json!({ "dependencies": { "schema": "^2.0.0" }, "peerDependencies": { "bundler": "^5.0.0" } }))
            .file("index.js", "const { validate } = require('schema');\nmodule.exports = () => validate() + require('bundler')();\n"),
        pkg("old-a", "1.0.0", json!({ "dependencies": { "schema": "1.0.0" } })).file("index.js", "module.exports = require('schema')();\n"),
        pkg("old-b", "1.0.0", json!({ "dependencies": { "schema": "1.0.0" } })).file("index.js", "module.exports = require('schema')();\n"),
        pkg("old-c", "1.0.0", json!({ "dependencies": { "schema": "1.0.0" } })).file("index.js", "module.exports = require('schema')();\n"),
        pkg("preview", "1.0.0", json!({ "dependencies": { "bundler": "^5.0.0", "dev-server": "^4.0.0" } }))
            .file("index.js", "module.exports = () => [require('bundler')(), require('dev-server')()].join(',');\n"),
        pkg("extra", "1.0.0", json!({})).file("index.js", "module.exports = 'extra';\n"),
        // the default env's dev packages: a component's graph is recorded only when its whole tree is installed
        Package::new("@types/jest", "26.0.20"),
        Package::new("@types/node", "22.10.5"),
    ]
}

/// Every `.pnpm` node's package with each dependency its package.json declares (not optional, not a peer) linked next
/// to it. The nodes missing some, with what they miss.
fn nodes_missing_declared_dependencies(h: &Helper) -> Vec<String> {
    let pnpm = h.path("node_modules/.pnpm");
    let mut bad = Vec::new();
    for dir in fs::read_dir(&pnpm).unwrap().flatten().filter(|e| e.file_name() != "node_modules") {
        let nm = dir.path().join("node_modules");
        // the node's own package: the one real directory (its dependencies are links)
        let mut own = Vec::new();
        for e in fs::read_dir(&nm).into_iter().flatten().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('@') {
                for s in fs::read_dir(&p).into_iter().flatten().flatten() {
                    if !s.file_type().unwrap().is_symlink() {
                        own.push(s.path());
                    }
                }
            } else if !e.file_type().unwrap().is_symlink() && name != ".bin" {
                own.push(p);
            }
        }
        for pkg_dir in own {
            let Ok(text) = fs::read_to_string(pkg_dir.join("package.json")) else { continue };
            let m: Value = serde_json::from_str(&text).unwrap();
            for (dep, _) in m["dependencies"].as_object().into_iter().flatten() {
                if m["peerDependencies"].get(dep).is_some() || m["optionalDependencies"].get(dep).is_some() {
                    continue;
                }
                if fs::symlink_metadata(nm.join(dep)).is_err() {
                    bad.push(format!("{}: {dep}", dir.file_name().to_string_lossy()));
                }
            }
        }
    }
    bad.sort();
    bad
}

#[test]
fn packages_only_stored_graphs_describe_are_laid_out_with_their_dependencies() {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    for p in packages() {
        reg.publish(&h, &p);
    }
    reg.route_all(&h);
    h.keep(reg);
    h.write("comp1/index.js", "module.exports = [require('kit'), require('old-a'), require('old-b'), require('old-c')];\n");
    h.bit("add comp1");
    h.bit("install kit@1.0.0 old-a@1.0.0 old-b@1.0.0 old-c@1.0.0 @types/jest@26.0.20 @types/node@22.10.5");
    h.bit("tag -m first");
    // as legacy's pnpm records it: the node named with the peer it resolved (bitx names a single context without it)
    assert!(replace_in_objects(&h, "\"id\":\"bundler@5.0.0\"", "\"id\":\"bundler@5.0.0(minifier@1.0.0)\"") >= 1, "no stored graph records bundler");
    // no lockfile at all: what the stored graph records, and a package outside it resolved from the registry now. (Any
    // override has bit.lock record each dependency by its package id: `bundler@5.0.0`, the graph's peer variant's base)
    h.remove("node_modules");
    h.remove("bit.lock");
    let ws = h.read("workspace.jsonc");
    let dr = "\"teambit.dependencies/dependency-resolver\": {";
    assert!(ws.contains(dr), "{ws}");
    h.write("workspace.jsonc", &ws.replacen(dr, &format!("{dr}\n    \"overrides\": {{ \"extra\": \"1.0.0\" }},"), 1));
    h.bit("install preview@1.0.0");
    let lock = h.read("bit.lock");
    let resolved = &serde_json::from_str::<Value>(&lock[lock.find('{').unwrap()..]).unwrap()["packages"]["resolved"];
    assert!(resolved.get("bundler@5.0.0").is_none(), "bundler should come from the stored graph, not the registry:\n{lock}");
    assert_eq!(nodes_missing_declared_dependencies(&h), Vec::<String>::new());
    // the next install of a package plans again from that bit.lock: its entries name `bundler@5.0.0`, which only the
    // graph describes (as its peer variant) - that node was laid out bare
    h.bit("install extra@1.0.0");
    assert_eq!(nodes_missing_declared_dependencies(&h), Vec::<String>::new());
    // ...and every install replaying that bit.lock (the same file an earlier bitx wrote: it records no edges, the plan
    // derives them): a fresh node_modules, and --force
    h.remove("node_modules");
    h.bit("install");
    assert_eq!(nodes_missing_declared_dependencies(&h), Vec::<String>::new());
    h.bit("install --force");
    assert_eq!(nodes_missing_declared_dependencies(&h), Vec::<String>::new());
    // the hoisted copy is the other major: only the links next to each package give it the one it declared
    let hoisted: Value = serde_json::from_str(&h.read("node_modules/.pnpm/node_modules/schema/package.json")).unwrap();
    assert_eq!(hoisted["version"], "1.0.0", "the case needs schema 1 hoisted");
    let out = std::process::Command::new("node").arg("-e").arg("console.log(require('preview')())").current_dir(h.path("")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "v2,v2v2", "{out:?}");
}

/// A bit.lock entry an earlier bitx recorded without some of the package's dependencies (`card`'s entry lists none of
/// the `tip@0.0.3` and `classnames` its package.json declares, and no entry describes `tip@0.0.3`): a plain install
/// resolves that package again - not only `--force` - so it's laid out with each dependency it declares, at the
/// version it declares (not the `tip@0.0.5` another package brings), and bit.lock records them from then on.
#[test]
fn a_bit_lock_entry_missing_a_declared_dependency_is_resolved_again() {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    for p in [
        pkg("tip", "0.0.3", json!({})).file("index.js", "module.exports = 'tip 3';\n"),
        pkg("tip", "0.0.5", json!({})).file("index.js", "module.exports = 'tip 5';\n"),
        pkg("classnames", "2.3.1", json!({})).file("index.js", "module.exports = () => 'cn';\n"),
        pkg("card", "0.0.67", json!({ "dependencies": { "tip": "0.0.3", "classnames": "2.3.1" } })).file("index.js", "module.exports = require('tip') + ',' + require('classnames')();\n"),
        pkg("other", "1.0.0", json!({ "dependencies": { "tip": "0.0.5" } })).file("index.js", "module.exports = require('tip');\n"),
    ] {
        reg.publish(&h, &p);
    }
    reg.publish_default_env_types(&h);
    reg.route_all(&h);
    h.keep(reg);
    h.write("comp1/index.js", "module.exports = [require('card'), require('other')];\n");
    h.bit("add comp1");
    h.bit("install card@0.0.67 other@1.0.0");
    // the entry as an earlier install recorded it: none of its dependencies, and nothing else describing tip@0.0.3
    let text = h.read("bit.lock");
    let at = text.find('{').unwrap();
    let mut lock: Value = serde_json::from_str(&text[at..]).unwrap();
    lock["packages"]["resolved"]["card@0.0.67"]["deps"] = json!([]);
    lock["packages"]["resolved"].as_object_mut().unwrap().shift_remove("tip@0.0.3");
    lock["packages"]["resolved"].as_object_mut().unwrap().shift_remove("classnames@2.3.1");
    h.write("bit.lock", &format!("{}{}\n", &text[..at], serde_json::to_string_pretty(&lock).unwrap()));
    h.remove("node_modules");
    h.bit("install");
    assert_eq!(nodes_missing_declared_dependencies(&h), Vec::<String>::new());
    let out = std::process::Command::new("node").arg("-e").arg("console.log(require('card'))").current_dir(h.path("")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "tip 3,cn", "{out:?}");
    let text = h.read("bit.lock");
    let lock: Value = serde_json::from_str(&text[text.find('{').unwrap()..]).unwrap();
    let deps = lock["packages"]["resolved"]["card@0.0.67"]["deps"].clone();
    assert!(deps.as_array().is_some_and(|d| d.contains(&json!("tip@0.0.3")) && d.contains(&json!("classnames@2.3.1"))), "{deps}");
}
