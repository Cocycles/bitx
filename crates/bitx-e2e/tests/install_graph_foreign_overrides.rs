//! Stored dependency graphs recorded in a workspace with overrides: pnpm applies them to every manifest it reads, so
//! the graph records the override's version as each package's own - `"reactish": "18.3.1"` for a peer the package
//! declares as `>=16`, testing 16 for a package pinning testing 12. Those are that workspace's, not the packages': an
//! install in a workspace without the overrides goes by what the packages' published manifests declare, as legacy's
//! does. Before: every package "rejected" the workspace's reactish 18.2.0, so some were built against 18.3.1 beside it
//! (two Reacts in one test: "Invalid hook call"), and the events library got another copy of the dom library than the
//! testing library's (its events never reached the rendered tree).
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

/// The workspace's env `name` (its env.jsonc): its components get `reactish` and `styled` as peers, and the testing and
/// events libraries, and `dev`.
fn write_env(h: &Helper, name: &str, reactish: &str, styled: &str, testing: &str, dev: &[(&str, &str)]) {
    let mut env_jsonc = json!({ "policy": {
        "peers": [{ "name": "reactish", "version": reactish, "supportedRange": reactish }, { "name": "styled", "version": styled, "supportedRange": styled }],
        "dev": [{ "name": "testing", "version": testing }, { "name": "user-events", "version": "12.0.0" }]
    } });
    env_jsonc["policy"]["dev"].as_array_mut().unwrap().extend(dev.iter().map(|(n, v)| json!({ "name": n, "version": v })));
    h.write(&format!("{name}/env.jsonc"), &serde_json::to_string_pretty(&env_jsonc).unwrap());
}

fn packages() -> Vec<Package> {
    let version = "module.exports = require('./package.json').version;\n";
    let mut all = vec![Package::new("@types/jest", "26.0.20"), Package::new("@types/node", "22.10.5")];
    for v in ["18.2.0", "18.3.1"] {
        all.push(Package::new("reactish", v).file("index.js", version));
    }
    for v in ["8.0.0", "10.0.0"] {
        all.push(Package::new("domish", v).file("index.js", version));
    }
    // (16 has its domish as a peer, as @testing-library/react 16 does)
    for (v, field, dom) in [("12.0.0", "dependencies", "^8.0.0"), ("13.0.0", "dependencies", "^8.0.0"), ("16.0.0", "peerDependencies", "^10.0.0")] {
        all.push(Package::new("testing", v).manifest(json!({ field: { "domish": dom } })).file("index.js", "module.exports = { version: require('./package.json').version, dom: require('domish') };\n"));
    }
    all.push(Package::new("user-events", "12.0.0").manifest(json!({ "peerDependencies": { "domish": ">=7.0.0" } })).file("index.js", "module.exports = { dom: require('domish') };\n"));
    for v in ["11.0.0", "11.1.0"] {
        all.push(Package::new("styled", v).manifest(json!({ "peerDependencies": { "reactish": ">=16.8.0" } })).file("index.js", "module.exports = { version: require('./package.json').version, reactish: require('reactish') };\n"));
    }
    // the kit: built on styled, its optional peer
    all.push(
        Package::new("kit", "9.0.0")
            .manifest(json!({ "peerDependencies": { "reactish": "^17.0.0 || ^18.0.0", "styled": "^11.0.0" }, "peerDependenciesMeta": { "styled": { "optional": true } } }))
            .file("index.js", "module.exports = { reactish: require('reactish'), styled: require('styled') };\n"),
    );
    // brings a reactish of its own, and peers on the kit
    all.push(
        Package::new("illustrations", "1.0.0")
            .manifest(json!({ "dependencies": { "reactish": "18.3.1" }, "peerDependencies": { "kit": "^9.0.0" } }))
            .file("index.js", "module.exports = { reactish: require('reactish'), kit: require('kit') };\n"),
    );
    // peers on the testing library: the graphs link it to the other workspace's
    all.push(Package::new("theme", "1.0.0").manifest(json!({ "peerDependencies": { "testing": ">=12.0.0" } })).file("index.js", "module.exports = require('testing').version;\n"));
    // pins the testing library
    all.push(Package::new("topbar", "3.0.0").manifest(json!({ "dependencies": { "testing": "12.0.0" } })).file("index.js", "module.exports = require('testing').version;\n"));
    all
}

/// What `code` prints in `comp`'s directory (Node's resolution, through every link).
fn node(h: &Helper, comp: &str, code: &str) -> String {
    let out = std::process::Command::new("node").current_dir(h.path(comp)).args(["-p", code]).output().unwrap();
    assert!(out.status.success(), "{comp}: {code}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

const DR: &str = "\"teambit.dependencies/dependency-resolver\": {";
const COMPS: [(&str, &str, &str); 2] = [("comp1", "ui-env", "11.1.0"), ("comp2", "old-env", "11.0.0")];

/// comp1 and comp2, tagged in a workspace overriding reactish, testing and domish, their graphs recorded as legacy's
/// pnpm records them (the overrides in the packages' own peer ranges) - then moved to a workspace without the
/// overrides, whose envs give reactish 18.2.0 and testing 13.
fn tagged_with_overrides() -> Helper {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    for p in packages() {
        reg.publish(&h, &p);
    }
    reg.route_all(&h);
    h.keep(reg);
    let config = h.read("workspace.jsonc");
    assert!(config.contains(DR), "{config}");
    let config = config.replacen(DR, &format!("{DR}\n    \"rootComponents\": true,"), 1);
    h.write("workspace.jsonc", &config.replacen(DR, &format!("{DR}\n    \"overrides\": {{ \"reactish\": \"18.3.1\", \"testing\": \"16.0.0\", \"domish\": \"10.0.0\" }},"), 1));
    for (_, env, styled) in COMPS {
        h.write(&format!("{env}/{env}.bit-env.ts"), "export class UiEnv {}\nexport default new UiEnv();\n");
        h.write(&format!("{env}/index.ts"), &format!("export {{ UiEnv }} from './{env}.bit-env';\n"));
        // (its domish a direct dependency there, so the graphs record it as one)
        write_env(&h, env, "18.3.1", styled, "16.0.0", &[("domish", "10.0.0")]);
        h.bit(&format!("add {env}"));
    }
    for (c, env, _) in COMPS {
        h.write(&format!("{c}/index.js"), "module.exports = [require('reactish'), require('styled'), require('kit'), require('illustrations'), require('topbar'), require('theme')];\n");
        h.write(&format!("{c}/index.spec.js"), "require('testing');\nrequire('user-events');\n");
        h.bit(&format!("add {c}"));
        h.bit(&format!("envs set {c} {env}"));
        h.bit(&format!("deps set {c} kit@9.0.0 illustrations@1.0.0 topbar@3.0.0 theme@1.0.0"));
    }
    h.bit("install");
    h.bit("tag --skip-build -m first");
    for (from, to) in [("\"reactish\":\">=16.8.0\"", "\"reactish\":\"18.3.1\""), ("\"reactish\":\"^17.0.0 || ^18.0.0\"", "\"reactish\":\"18.3.1\""), ("\"domish\":\">=7.0.0\"", "\"domish\":\"10.0.0\""), ("\"domish\":\"^10.0.0\"", "\"domish\":\"10.0.0\"")] {
        assert!(replace_in_objects(&h, from, to) >= 1, "no stored graph records {from}");
    }
    h.write("workspace.jsonc", &config);
    for (_, env, styled) in COMPS {
        write_env(&h, env, "18.2.0", styled, "13.0.0", &[]);
    }
    h.remove("bit.lock");
    h.remove("node_modules");
    h
}

/// The kit (and what it's built on) on one reactish, the workspace's, for each component - also as a package bringing
/// its own reactish gets it.
fn check_stack(h: &Helper, step: &str, out: &str) {
    for (c, _, styled) in COMPS {
        let kit = format!("{{\"reactish\":\"18.2.0\",\"styled\":{{\"version\":\"{styled}\",\"reactish\":\"18.2.0\"}}}}");
        assert_eq!(node(h, c, "require('reactish')"), "18.2.0", "({step}) {c}: the env's reactish:\n{out}");
        assert_eq!(node(h, c, "JSON.stringify(require('styled'))"), format!("{{\"version\":\"{styled}\",\"reactish\":\"18.2.0\"}}"), "({step}) {c}:\n{out}");
        assert_eq!(node(h, c, "JSON.stringify(require('kit'))"), kit, "({step}) {c}: one reactish for the kit and what it's built on:\n{out}");
        assert_eq!(node(h, c, "JSON.stringify(require('illustrations'))"), format!("{{\"reactish\":\"18.3.1\",\"kit\":{kit}}}"), "({step}) {c}: its own reactish, the workspace's kit:\n{out}");
    }
}

fn check(h: &Helper, step: &str, out: &str) {
    check_stack(h, step, out);
    for (c, _, _) in COMPS {
        assert_eq!(node(h, c, "require('topbar')"), "12.0.0", "({step}) {c}: the testing library topbar pins:\n{out}");
        assert_eq!(node(h, c, "JSON.stringify(require('testing'))"), "{\"version\":\"13.0.0\",\"dom\":\"8.0.0\"}", "({step}) {c}:\n{out}");
        assert_eq!(node(h, c, "require('theme')"), "13.0.0", "({step}) {c}: the workspace's testing library:\n{out}");
        assert_eq!(node(h, c, "require('user-events').dom"), "8.0.0", "({step}) {c}: the events library shares the testing library's domish:\n{out}");
    }
}

#[test]
fn another_workspaces_overrides_recorded_in_a_graph_are_not_the_packages_own() {
    let h = tagged_with_overrides();
    let out = h.bit("install --verbose");
    check(&h, "first", &out);
    // the lock has what was resolved: the next installs change nothing, one from the lock alone included
    let lock = h.read("bit.lock");
    let out = h.bit("install --verbose");
    check(&h, "again", &out);
    assert_eq!(h.read("bit.lock"), lock, "{out}");
    h.bit("install --lockfile-only");
    assert!(h.read("bit.lock").contains("\"testing@12.0.0\""), "--lockfile-only:\n{}", h.read("bit.lock"));
    h.write("bit.lock", &lock);
    h.remove("node_modules");
    let out = h.bit("install --verbose");
    check(&h, "from the lock", &out);
    assert!(!out.contains("resolving testing@12.0.0"), "the lock has it:\n{out}");
}

/// The workspace's own overrides still decide: what the graph records is then this workspace's choice too.
#[test]
fn the_workspaces_own_overrides_still_apply() {
    let h = tagged_with_overrides();
    let config = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &config.replacen(DR, &format!("{DR}\n    \"overrides\": {{ \"testing\": \"16.0.0\" }},"), 1));
    let out = h.bit("install --verbose");
    check_stack(&h, "own override", &out);
    assert_eq!(node(&h, "comp1", "require('topbar')"), "16.0.0", "{out}");
}
