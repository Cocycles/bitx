//! bitx's core envs as components, end to end through local scopes: a Python, a Java and a Rust app record their env
//! at its version (`cocycles.envs/python@1.0.0`), export once the env is on its scope - bitx's own env crates tagged
//! into a local `cocycles.envs`, as the bitx repository releases them - and run in the workspace that imports them.

use crate::common;

use common::Helper;
use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn git(h: &Helper, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(&h.ws).env("GIT_AUTHOR_NAME", "dev").env("GIT_AUTHOR_EMAIL", "dev@example.com").env("GIT_COMMITTER_NAME", "dev").env("GIT_COMMITTER_EMAIL", "dev@example.com").output().unwrap();
    assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
}

fn has(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok_and(|o| o.status.success())
}

/// bitx's env crates (crates/envs), the sources this bitx was built from.
fn envs_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("envs")
}

/// The version a core env's crate declares (what this bitx records).
fn env_version(lang: &str) -> String {
    let src = std::fs::read_to_string(envs_dir().join(lang).join("Cargo.toml")).unwrap();
    src.lines().find_map(|l| l.strip_prefix("version = \"").and_then(|v| v.strip_suffix('"'))).unwrap().to_string()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            if e.file_name() != "target" {
                copy_dir(&p, &to.join(e.file_name()));
            }
        } else {
            std::fs::copy(&p, to.join(e.file_name())).unwrap();
        }
    }
}

/// The env components released into the case's `cocycles.envs` scope, as the bitx repository does: its env crates,
/// each tagged at the version its crate declares, and exported.
fn release_envs(h: &Helper) {
    release_envs_at(h, &env_version);
}

/// bitx's env crates tagged at `ver(<lang>)` into `cocycles.envs`, exported: the workspace they're tagged in.
fn release_envs_at(h: &Helper, ver: &dyn Fn(&str) -> String) -> Helper {
    let e = h.another_workspace("envs", "cocycles.envs");
    e.remove(".bitmap");
    for c in ["env", "python", "java", "rust"] {
        copy_dir(&envs_dir().join(c), &e.ws.join("envs").join(c));
    }
    e.write("Cargo.toml", "[workspace]\nresolver = \"2\"\nmembers = [\"envs/env\", \"envs/python\", \"envs/java\", \"envs/rust\"]\n\n[workspace.package]\nedition = \"2021\"\nlicense = \"Apache-2.0\"\n");
    // (their ids, as the bitx repository's bit.lock pins them)
    e.write("bit.lock", "{\n  \"lockfileVersion\": 1,\n  \"components\": {\n    \"envs/env\": { \"id\": \"cocycles.envs/env\", \"version\": \"\" },\n    \"envs/java\": { \"id\": \"cocycles.envs/java\", \"version\": \"\" },\n    \"envs/python\": { \"id\": \"cocycles.envs/python\", \"version\": \"\" },\n    \"envs/rust\": { \"id\": \"cocycles.envs/rust\", \"version\": \"\" }\n  }\n}\n");
    git(&e, &["init", "-q"]);
    git(&e, &["add", "-A"]);
    git(&e, &["commit", "-qm", "envs"]);
    let at = |lang: &str| format!("cocycles.envs/{lang}@{}", ver(lang));
    e.bit(&format!("tag {} {} {} {} --skip-build -m envs", at("env"), at("python"), at("java"), at("rust")));
    for c in ["env", "python", "java", "rust"] {
        let v = head_version(&e, &format!("cocycles.envs/{c}"));
        // an env isn't its own env (nor the contract the rust env's, and the rust env the contract's: a cycle) - a
        // version recording itself is one Bit Cloud refuses
        let env = envs_aspect_env(&v);
        assert!(!env.starts_with("cocycles.envs/"), "cocycles.envs/{c} records {env} as its env");
        let flattened: Vec<String> = v["flattenedDependencies"].as_array().into_iter().flatten().map(|d| format!("{}/{}", d["scope"].as_str().unwrap_or(""), d["name"].as_str().unwrap_or(""))).collect();
        assert!(!flattened.contains(&format!("cocycles.envs/{c}")), "cocycles.envs/{c} depends on itself: {flattened:?}");
        if c == "env" {
            assert!(!flattened.iter().any(|f| f.starts_with("cocycles.envs/")), "the contract depends on no env: {flattened:?}");
        }
        // its package is its Bit name, as every component's - never its crate's, never published to crates.io
        let dr = v["extensions"].as_array().unwrap().iter().find(|x| x["name"] == "teambit.dependencies/dependency-resolver").unwrap();
        assert_eq!(dr["data"]["packageName"], format!("@cocycles/envs.{c}"), "cocycles.envs/{c}'s package name");
        assert!(dr["data"]["package"].is_null(), "cocycles.envs/{c} records no crate package: {}", dr["data"]["package"]);
    }
    e.bit("export");
    e
}

/// A component's head Version object.
fn head_version(h: &Helper, id: &str) -> Value {
    let out = h.bit(&format!("cat-component {id}"));
    let comp: Value = serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap();
    let head = comp["head"].as_str().unwrap().to_string();
    let out = h.bit(&format!("cat-object {head}"));
    serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap()
}

fn envs_aspect_env(v: &Value) -> String {
    v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.envs/envs").and_then(|e| e["data"]["id"].as_str()).unwrap_or_default().to_string()
}

/// The env a component's head version records: `cocycles.envs/python@1.0.0`.
fn recorded_env(h: &Helper, id: &str) -> String {
    let v = head_version(h, id);
    let exts = v["extensions"].as_array().unwrap();
    let env = envs_aspect_env(&v);
    let ver = exts.iter().find_map(|e| {
        let x = &e["extensionId"];
        (format!("{}/{}", x["scope"].as_str()?, x["name"].as_str()?) == env).then(|| x["version"].as_str().map(String::from)).flatten()
    });
    format!("{env}@{}", ver.unwrap_or_default())
}

#[test]
fn core_env_apps_through_local_scopes() {
    let h = Helper::with_remote("my-scope");
    h.remote("cocycles.envs");
    git(&h, &["init", "-q"]);
    h.remove(".bitmap");
    let mut apps: Vec<(&str, &str)> = Vec::new();
    if has("cargo") {
        h.bit("create rust-app ledger-cli");
        apps.push(("ledger-cli", "rust"));
    }
    if has("mvn") && has("java") {
        h.bit("create java-app pricing-cli");
        apps.push(("pricing-cli", "java"));
    }
    if has("python3") {
        h.bit("create python-app shop-cli");
        apps.push(("shop-cli", "python"));
    }
    h.bit("tag --skip-build -m first");
    for (app, lang) in &apps {
        assert_eq!(recorded_env(&h, &format!("my-scope/{app}")), format!("cocycles.envs/{lang}@{}", env_version(lang)), "{app}'s version records its env at this bitx's version");
    }
    // the env isn't on its scope yet: the export waits for it, saying which
    let out = h.fails("export");
    assert!(out.contains("their env isn't on its scope"), "{out}");
    for (app, lang) in &apps {
        assert!(out.contains(&format!("my-scope/{app} (cocycles.envs/{lang}@")), "{out}");
    }
    release_envs(&h);
    h.bit("export");
    // another workspace imports them: their env comes with them, nothing reads modified, and each runs
    let b = h.another_workspace("consumer", "acme.consumer");
    let ids: Vec<String> = apps.iter().map(|(a, _)| format!("my-scope/{a}")).collect();
    b.bit(&format!("import {} -x", ids.join(" ")));
    let list = b.json("list");
    for (app, lang) in &apps {
        let c = list.as_array().unwrap().iter().find(|c| c["id"].as_str().is_some_and(|i| i.ends_with(&format!("/{app}")))).unwrap_or_else(|| panic!("{app}: {list}"));
        assert_eq!(c["env"], format!("cocycles.envs/{lang}"), "{list}");
        assert_eq!(recorded_env(&b, &format!("my-scope/{app}")), format!("cocycles.envs/{lang}@{}", env_version(lang)));
    }
    // the crate - snapped in a workspace with no Cargo.lock: one resolved for the snap, its graph recorded, the
    // repository left as it was - joins the importing workspace's Cargo build
    if apps.iter().any(|(a, _)| *a == "ledger-cli") {
        assert!(!h.path("Cargo.lock").exists(), "the snap leaves no Cargo.lock in the repository");
        assert!(b.read("Cargo.toml").contains("my-scope/ledger-cli"), "{}", b.read("Cargo.toml"));
    }
    let status = b.bit("status");
    assert!(!status.contains("modified") && !status.contains('●') && !status.contains("issue"), "{status}");
    for (app, _) in &apps {
        let out = b.bit(&format!("run {app}"));
        assert!(out.contains("Hello, world!"), "bitx run {app} in the importing workspace:\n{out}");
    }
}

/// The very env version a component records has to be on the env's scope: an older tag of it doesn't do, nor a head
/// that's a snap (its hash names no version).
#[test]
fn the_env_version_recorded_has_to_be_on_its_scope() {
    if !has("python3") {
        return;
    }
    let h = Helper::with_remote("my-scope");
    h.remote("cocycles.envs");
    h.bit("create python-app shop-cli");
    h.bit("tag --skip-build -m first");
    let e = release_envs_at(&h, &|_| "0.0.1".to_string());
    e.write("envs/python/README.md", "a later snap\n");
    e.bit("snap cocycles.envs/python --skip-build -m later");
    e.bit("export");
    let out = h.fails("export");
    assert!(out.contains(&format!("my-scope/shop-cli (cocycles.envs/python@{})", env_version("python"))), "{out}");
    // the version tagged, then a snap on top: the tag is on the scope - the export goes
    e.bit(&format!("tag cocycles.envs/python@{} --skip-build -m release", env_version("python")));
    e.write("envs/python/README.md", "a snap after the release\n");
    e.bit("snap cocycles.envs/python --skip-build -m after");
    e.bit("export");
    h.bit("export");
}

/// A component never versioned gets its core env unless something configures another for it: a variant aimed at it
/// keeps its env; the catch-all `*` (the JavaScript default) doesn't override a Python project's core env.
#[test]
fn a_variant_aimed_at_a_component_keeps_its_env() {
    if !has("python3") {
        return;
    }
    let h = Helper::new();
    h.bit("create python-lib money");
    h.bit("create python-lib bills");
    let ws = h.read("workspace.jsonc");
    let variants = "\"teambit.workspace/variants\": {\n    \"*\": { \"teambit.envs/envs\": { \"env\": \"teambit.react/react\" } },\n    \"my-scope/money\": { \"teambit.envs/envs\": { \"env\": \"teambit.harmony/node\" } }\n  },\n  ";
    let at = ws.find("\"teambit.workspace/workspace\"").unwrap();
    h.write("workspace.jsonc", &format!("{}{variants}{}", &ws[..at], &ws[at..]));
    let list = h.json("list");
    let env = |name: &str| list.as_array().unwrap().iter().find(|c| c["id"].as_str().is_some_and(|i| i.ends_with(&format!("/{name}")))).map(|c| c["env"].as_str().unwrap_or_default().to_string()).unwrap_or_default();
    assert_eq!(env("money"), "teambit.harmony/node", "{list}");
    assert_eq!(env("bills"), "cocycles.envs/python", "{list}");
    assert!(!h.read(".bitmap").contains("cocycles.envs"), "the implied env isn't written to .bitmap");
}

/// A workspace whose Cargo.toml is a member of an enclosing Cargo workspace (bitx's workspace in `repo/tools`): no lock
/// is resolved for its snap - the repository's committed Cargo.lock stays as it is.
#[test]
fn a_snap_never_rewrites_an_enclosing_cargo_workspace_lock() {
    if !has("cargo") {
        return;
    }
    let h = Helper::new();
    h.remove(".bitmap");
    let name = h.ws.file_name().unwrap().to_string_lossy().to_string();
    let outer = h.root.clone();
    std::fs::write(outer.join("Cargo.toml"), format!("[workspace]\nresolver = \"2\"\nmembers = [\"{name}\"]\n")).unwrap();
    let sentinel = "# committed by the repository\nversion = 4\n";
    std::fs::write(outer.join("Cargo.lock"), sentinel).unwrap();
    h.write("Cargo.toml", "[package]\nname = \"inner\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    h.write("src/lib.rs", "pub fn f() {}\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h.bit("tag --skip-build -m first");
    assert_eq!(std::fs::read_to_string(outer.join("Cargo.lock")).unwrap(), sentinel, "the enclosing workspace's lock is untouched");
    assert!(!h.path("Cargo.lock").exists());
}
