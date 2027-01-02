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
    // pins the other dom library
    all.push(Package::new("oldbar", "1.0.0").manifest(json!({ "dependencies": { "domish": "8.0.0" } })).file("index.js", "module.exports = require('domish');\n"));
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
    let h = tagged("", COMPS.map(|(_, _, styled)| styled));
    for (_, env, styled) in COMPS {
        write_env(&h, env, "18.2.0", styled, "13.0.0", &[]);
    }
    h
}

/// ...the envs as they were there, with these `styled` versions, and `extra` packages the components depend on.
fn tagged(extra: &str, styled: [&str; 2]) -> Helper {
    tagged_in(Helper::new(), extra, styled, false)
}

/// ...in `h`, exported to its remote when asked (before the graphs are rewritten: an export checks its objects).
fn tagged_in(h: Helper, extra: &str, styled: [&str; 2], export: bool) -> Helper {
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
    for ((_, env, _), styled) in COMPS.into_iter().zip(styled) {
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
        h.bit(&format!("deps set {c} kit@9.0.0 illustrations@1.0.0 topbar@3.0.0 theme@1.0.0 {extra}"));
    }
    h.bit("install");
    h.bit("tag --skip-build -m first");
    if export {
        h.bit("export");
    }
    for (from, to) in [("\"reactish\":\">=16.8.0\"", "\"reactish\":\"18.3.1\""), ("\"reactish\":\"^17.0.0 || ^18.0.0\"", "\"reactish\":\"18.3.1\""), ("\"domish\":\">=7.0.0\"", "\"domish\":\"10.0.0\""), ("\"domish\":\"^10.0.0\"", "\"domish\":\"10.0.0\"")] {
        assert!(replace_in_objects(&h, from, to) >= 1, "no stored graph records {from}");
    }
    h.write("workspace.jsonc", &config);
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

/// bit.lock as an install from before the graphs were judged left it: what the packages ask for isn't in it.
fn without_testing_12(h: &Helper) -> String {
    let src = h.read("bit.lock");
    let (header, body) = src.split_at(src.find('{').unwrap());
    let mut lock: Value = serde_json::from_str(body).unwrap();
    assert!(lock["packages"]["resolved"].as_object_mut().unwrap().remove("testing@12.0.0").is_some(), "{src}");
    let lock = format!("{header}{}\n", serde_json::to_string_pretty(&lock).unwrap());
    h.write("bit.lock", &lock);
    lock
}

/// No registry to ask for the version a package pins: the install goes on with the graph's, as one that didn't look, and
/// says so; the next one with a registry asks again.
#[test]
fn offline_the_recorded_version_stays_until_a_registry_answers() {
    let h = tagged_with_overrides();
    h.bit("install");
    without_testing_12(&h);
    let npmrc = h.root.join("home").join(".npmrc");
    let online = fs::read_to_string(&npmrc).unwrap();
    // (nothing listens on the discard port)
    fs::write(&npmrc, "registry=http://127.0.0.1:9/\n").unwrap();
    for step in ["offline", "offline again"] {
        let out = h.bit("install");
        check_stack(&h, step, &out);
        assert_eq!(node(&h, "comp1", "require('topbar')"), "16.0.0", "({step}) the graph's:\n{out}");
        assert!(out.contains("testing@12.0.0 kept at the version a component's dependency graph recorded"), "({step}) {out}");
        assert!(!h.read("bit.lock").contains("\"testing@12.0.0\""), "({step}) {out}");
    }
    fs::write(&npmrc, online).unwrap();
    let out = h.bit("install");
    check(&h, "online", &out);
    assert!(h.read("bit.lock").contains("\"testing@12.0.0\""), "{out}");
}

/// --frozen with a bit.lock that hasn't what the packages ask for: what the graphs recorded, all of it - not the changes
/// that need no registry alone, a layout no install makes.
#[test]
fn frozen_with_an_older_lock_installs_what_the_graphs_recorded() {
    // (the envs as they were, asking for the same peers: else --frozen wants those resolved whatever the lock has, #279)
    let h = tagged("oldbar@1.0.0", ["11.1.0"; 2]);
    let versions = |out: &str| COMPS.map(|(c, _, _)| (node(&h, c, "require('topbar')"), node(&h, c, "require('oldbar')"), out.contains("bit.lock has no testing@12.0.0")));
    h.bit("install");
    h.remove("node_modules");
    let out = h.bit("install --frozen");
    let asked = ("12.0.0".to_string(), "8.0.0".to_string(), false);
    assert_eq!(versions(&out), [asked.clone(), asked], "{out}");
    // (it still has the domish oldbar pins)
    let lock = without_testing_12(&h);
    h.remove("node_modules");
    let out = h.bit("install --frozen");
    let recorded = ("16.0.0".to_string(), "10.0.0".to_string(), true);
    assert_eq!(versions(&out), [recorded.clone(), recorded], "{out}");
    assert_eq!(h.read("bit.lock"), lock, "{out}");
}

/// An env's `"override": true` peer is the version every package gets, as legacy hands it to pnpm's `overrides`: a
/// package pinning another isn't given its own.
#[test]
fn an_envs_override_peer_decides_over_what_a_package_pins() {
    for (version, topbar) in [("16.0.0", "16.0.0"), ("13.0.0", "13.0.0")] {
        let h = tagged_with_overrides();
        for (_, env, _) in COMPS {
            let mut env_jsonc: Value = serde_json::from_str(&h.read(&format!("{env}/env.jsonc"))).unwrap();
            env_jsonc["policy"]["dev"].as_array_mut().unwrap().retain(|p| p["name"] != "testing");
            env_jsonc["policy"]["peers"].as_array_mut().unwrap().push(json!({ "name": "testing", "version": version, "supportedRange": version, "override": true }));
            h.write(&format!("{env}/env.jsonc"), &serde_json::to_string_pretty(&env_jsonc).unwrap());
        }
        let out = h.bit("install --verbose");
        check_stack(&h, version, &out);
        for (c, _, _) in COMPS {
            assert_eq!(node(&h, c, "require('topbar')"), topbar, "({version}) {c}:\n{out}");
        }
        assert!(!h.read("bit.lock").contains("\"testing@12.0.0\""), "({version}) {out}");
    }
}

/// The packages (their package.json) under `dir`.
fn packages_in(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.path().is_dir() {
            out.extend(packages_in(&e.path()));
        } else if e.file_name() == "package.json" {
            out.push(e.path().display().to_string());
        }
    }
    out
}

/// `--lockfile-only` writes the same bit.lock on a machine with none of the packages as on one with all of them, and
/// downloads none: the registry's metadata says what the packages declare.
#[test]
fn lockfile_only_writes_the_same_lock_with_an_empty_store() {
    let h = tagged_with_overrides();
    let installed = {
        h.bit("install");
        h.read("bit.lock")
    };
    let mut locks = Vec::new();
    for empty in [false, true] {
        h.remove("bit.lock");
        h.remove("node_modules");
        if empty {
            // (moved, never removed: it's a link to the real ~/.bitx/store)
            let bitx = h.root.join("home").join(".bitx");
            fs::rename(bitx.join("store"), bitx.join("store-before")).unwrap();
        }
        h.bit("install --lockfile-only");
        locks.push(h.read("bit.lock"));
        assert!(!h.path("node_modules/reactish").exists(), "node_modules is left as it is");
        if empty {
            assert_eq!(packages_in(&h.root.join("home/.bitx/store")), Vec::<String>::new(), "no package is downloaded");
        }
    }
    assert!(locks[0].contains("\"testing@12.0.0\"") && installed.contains("\"testing@12.0.0\""), "{}", locks[0]);
    assert_eq!(locks[0], locks[1]);
}

/// The paths asked of a registry that has nothing (its URL, and them).
fn counting_registry() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = asked.clone();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let mut lines = BufReader::new(s.try_clone().unwrap()).lines().map_while(Result::ok);
            log.lock().unwrap().extend(lines.next());
            lines.take_while(|l| !l.is_empty()).for_each(drop);
            let _ = s.write_all(b"HTTP/1.1 404 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    (url, asked)
}

/// `--lockfile-only` on a fresh machine asks the registry nothing about the packages bit.lock describes.
#[test]
fn lockfile_only_asks_nothing_about_what_the_lock_has() {
    let h = Helper::new();
    let reg = h.npm_registry(&[]);
    for p in packages() {
        reg.publish(&h, &p);
    }
    reg.route_all(&h);
    h.keep(reg);
    h.write("comp1/index.js", "module.exports = [require('kit'), require('topbar'), require('illustrations')];\n");
    h.bit("add comp1");
    h.bit("install reactish@18.2.0 styled@11.0.0 kit@9.0.0 topbar@3.0.0 illustrations@1.0.0");
    let lock = h.read("bit.lock");
    assert!(lock.contains("\"topbar@3.0.0\"") && lock.contains("\"testing@12.0.0\""), "{lock}");
    h.remove("node_modules");
    // (moved, never removed: it's a link to the real ~/.bitx/store)
    let bitx = h.root.join("home").join(".bitx");
    fs::rename(bitx.join("store"), bitx.join("store-before")).unwrap();
    let (url, asked) = counting_registry();
    fs::write(h.root.join("home").join(".npmrc"), format!("registry={url}\n")).unwrap();
    let out = h.bit("install --lockfile-only");
    assert_eq!(*asked.lock().unwrap(), Vec::<String>::new(), "{out}");
    assert_eq!(h.read("bit.lock"), lock, "{out}");
}

/// A package a component imports itself, nothing declaring it, is one the workspace uses: a peer on it stays there.
#[test]
fn a_peer_a_component_imports_itself_stays_at_its_version() {
    let h = tagged_with_overrides();
    for (c, _, _) in COMPS {
        h.write(&format!("{c}/dom.js"), "require('domish');\n");
    }
    let out = h.bit("install --verbose");
    for (c, _, _) in COMPS {
        assert_eq!(node(&h, c, "require('domish')"), "10.0.0", "{c}:\n{out}");
        assert_eq!(node(&h, c, "require('user-events').dom"), "10.0.0", "{c}: one domish with the component's:\n{out}");
    }
}

/// The commands that install without the install's report say its warnings too: a merge's one line, `switch --json` (on
/// stderr, its stdout the JSON) and `--lockfile-only`.
#[test]
fn a_kept_version_is_said_by_the_commands_that_install() {
    let h = tagged_in(Helper::with_remote("remote-scope"), "", COMPS.map(|(_, _, styled)| styled), true);
    h.bit("install");
    // (the lane changes a component without the packages in question: a snap of comp1 would record what it has now,
    // testing 12 included)
    h.write("comp3/index.js", "module.exports = 1;\n");
    h.bit("add comp3");
    h.bit("tag comp3 --skip-build -m first");
    h.bit("export");
    h.bit("lane create dev");
    h.write("comp3/index.js", "module.exports = 2;\n");
    h.bit("snap comp3 -m second");
    // (each lane has its own bit.lock)
    without_testing_12(&h);
    h.bit("switch main --skip-dependency-installation");
    if h.read("bit.lock").contains("\"testing@12.0.0\"") {
        without_testing_12(&h);
    }
    fs::write(h.root.join("home").join(".npmrc"), "registry=http://127.0.0.1:9/\n").unwrap();
    let warning = "testing@12.0.0 kept at the version a component's dependency graph recorded";
    let out = h.command("switch dev --json").output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string());
    assert!(out.status.success() && stderr.contains(warning), "{stdout}\n{stderr}");
    assert!(serde_json::from_str::<Value>(&stdout).is_ok(), "{stdout}");
    h.bit("switch main --skip-dependency-installation");
    let out = h.bit("lane merge dev");
    assert!(out.contains(warning), "{out}");
    let out = h.bit("install --lockfile-only");
    assert!(out.contains(warning), "{out}");
}
