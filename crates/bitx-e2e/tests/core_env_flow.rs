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
    let out = e.bit(&format!("tag {} {} {} {} --skip-build -m envs", at("env"), at("python"), at("java"), at("rust")));
    // (tagged at the versions given: nothing bumped, no first-tag warning)
    assert!(!out.contains("bumped as a patch"), "{out}");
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
        // on Bit's empty env, which adds nothing to it: legacy computes no packages for it either (the Node env a crate
        // falls back to adds its `@types/jest`, `@types/node`, so legacy would read it modified)
        assert_eq!(env, "teambit.harmony/empty-env", "cocycles.envs/{c}'s env");
        // with the empty env's own extension entry: Ripple's legacy (before 2.2.164, where the empty env isn't a core
        // env) fails a component whose env has no entry of its own (EnvNotConfiguredForComponent)
        let own = v["extensions"].as_array().unwrap().iter().find(|x| {
            let i = &x["extensionId"];
            x["name"] == "teambit.harmony/empty-env" || (i["scope"] == "teambit.harmony" && i["name"] == "empty-env")
        });
        assert!(own.is_some(), "cocycles.envs/{c} records no teambit.harmony/empty-env entry: {}", v["extensions"]);
        for k in ["packageDependencies", "devPackageDependencies", "peerPackageDependencies"] {
            assert!(v[k].as_object().is_none_or(|m| m.is_empty()), "cocycles.envs/{c} records {k}: {}", v[k]);
        }
        // the python, java and rust envs depend on the contract they build on (by path in Cargo): a component dependency
        // at its version, and the dependency policy legacy computes that dependency from
        let contract = v["dependencies"].as_array().unwrap().iter().find(|d| d["id"]["scope"] == "cocycles.envs" && d["id"]["name"] == "env").map(|d| d["id"]["version"].clone());
        let dr = v["extensions"].as_array().unwrap().iter().find(|x| x["name"] == "teambit.dependencies/dependency-resolver").unwrap();
        if c == "env" {
            assert!(contract.is_none(), "the contract depends on no env: {}", v["dependencies"]);
        } else {
            assert_eq!(contract, Some(Value::from(ver("env"))), "cocycles.envs/{c} depends on cocycles.envs/env: {}", v["dependencies"]);
            assert_eq!(dr["config"]["policy"]["dependencies"]["@cocycles/envs.env"], ver("env"), "cocycles.envs/{c}'s policy: {}", dr["config"]);
        }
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
    if common::require("cargo", common::has("cargo")) {
        h.bit("create rust-app ledger-cli");
        apps.push(("ledger-cli", "rust"));
    }
    if common::require("mvn", common::has("mvn")) && common::require("java", common::has("java")) {
        h.bit("create java-app pricing-cli");
        apps.push(("pricing-cli", "java"));
    }
    if common::require("python", common::has_python()) {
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

/// A Cargo repository whose root package is its workspace too (ripgrep's layout): `tag --build` lays the crates out
/// as members of one workspace - the root crate's own `[workspace]` and `[profile]` not a second root - and builds,
/// tests and keeps them.
#[test]
fn a_root_package_that_is_its_cargo_workspace_builds_with_its_tag() {
    if !common::require("cargo", common::has("cargo")) {
        return;
    }
    let h = Helper::new();
    git(&h, &["init", "-q"]);
    h.remove(".bitmap");
    if h.path("package.json").exists() {
        h.remove("package.json");
    }
    h.write("Cargo.toml", "[package]\nname = \"app\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\ncore = { path = \"crates/core\", version = \"0.1.0\" }\n\n[workspace]\nmembers = [\"crates/core\"]\n\n[profile.release]\ndebug = 1\n");
    h.write("src/main.rs", "fn main() { println!(\"{}\", core::answer()); }\n");
    h.write("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    h.write("crates/core/src/lib.rs", "pub fn answer() -> u32 { 42 }\n\n#[test]\nfn answers() { assert_eq!(answer(), 42); }\n");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    let out = h.bit("tag --build -m first");
    assert!(!out.contains("multiple workspace roots") && !out.contains("✗"), "{out}");
    assert!(out.contains("built 2 components"), "{out}");
    assert!(out.contains("my-scope/app  1.0.0 → 1.0.1"), "{out}");
}

/// The very env version a component records has to be on the env's scope: an older tag of it doesn't do, nor a head
/// that's a snap (its hash names no version).
#[test]
fn the_env_version_recorded_has_to_be_on_its_scope() {
    if !common::require("python", common::has_python()) {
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

/// A later version of the env on its scope doesn't stand in for the one recorded: the very version has to be there.
#[test]
fn a_later_env_version_on_the_scope_doesnt_do() {
    if !common::require("python", common::has_python()) {
        return;
    }
    let h = Helper::with_remote("my-scope");
    h.remote("cocycles.envs");
    h.bit("create python-app shop-cli");
    h.bit("tag --skip-build -m first");
    release_envs_at(&h, &|_| "2.0.0".to_string());
    let out = h.fails("export");
    assert!(out.contains(&format!("my-scope/shop-cli (cocycles.envs/python@{})", env_version("python"))), "{out}");
}

/// The env version recorded, deleted on its scope (`delete --range`): no longer one to build with - the export waits.
#[test]
fn an_env_version_deleted_on_its_scope_doesnt_do() {
    if !common::require("python", common::has_python()) {
        return;
    }
    let h = Helper::with_remote("my-scope");
    h.remote("cocycles.envs");
    h.bit("create python-app shop-cli");
    h.bit("tag --skip-build -m first");
    release_envs(&h);
    // (deleted from a workspace that imports it)
    let d = h.another_workspace("deleter", "cocycles.envs");
    d.bit("import cocycles.envs/python");
    d.bit(&format!("delete cocycles.envs/python --silent --range {}", env_version("python")));
    d.bit("snap --skip-build -m drop");
    d.bit("export");
    let out = h.fails("export");
    assert!(out.contains(&format!("my-scope/shop-cli (cocycles.envs/python@{})", env_version("python"))), "{out}");
}

/// Manifest mode (a bit.lock workspace): a variant aimed at a new Python project gives it its env - neither the implied
/// core env nor the bare core id written over it - and its version records that env.
#[test]
fn a_variant_aimed_at_a_manifest_component_keeps_its_env() {
    if !common::require("python", common::has_python()) {
        return;
    }
    let h = Helper::new();
    h.remove(".bitmap");
    h.bit("create python-lib money");
    h.bit("create python-lib bills");
    let ws = h.read("workspace.jsonc");
    let variants = "\"teambit.workspace/variants\": {\n    \"my-scope/bills\": { \"teambit.envs/envs\": { \"env\": \"teambit.harmony/node\" } }\n  },\n  ";
    let at = ws.find("\"teambit.workspace/workspace\"").unwrap();
    h.write("workspace.jsonc", &format!("{}{variants}{}", &ws[..at], &ws[at..]));
    let list = h.json("list");
    let env = |name: &str| list.as_array().unwrap().iter().find(|c| c["id"].as_str().is_some_and(|i| i.ends_with(&format!("/{name}")))).map(|c| c["env"].as_str().unwrap_or_default().to_string()).unwrap_or_default();
    assert_eq!(env("bills"), "teambit.harmony/node", "{list}");
    assert_eq!(env("money"), "cocycles.envs/python", "{list}");
    h.bit("tag --skip-build -m first");
    assert_eq!(envs_aspect_env(&head_version(&h, "my-scope/bills")), "teambit.harmony/node");
    assert_eq!(recorded_env(&h, "my-scope/money"), format!("cocycles.envs/python@{}", env_version("python")));
}

/// `env set` to one of bitx's envs records it at a version (this bitx's), not a bare id no scope can be checked for.
#[test]
fn env_set_to_a_bitx_env_records_its_version() {
    if !common::require("python", common::has_python()) {
        return;
    }
    let h = Helper::new();
    h.bit("create python-lib money");
    h.bit("env set my-scope/money teambit.harmony/node");
    h.bit("env set my-scope/money cocycles.envs/python");
    h.bit("tag --skip-build -m first");
    assert_eq!(recorded_env(&h, "my-scope/money"), format!("cocycles.envs/python@{}", env_version("python")));
}

/// A component recorded with a core env newer than this bitx's: status warns that it's built with this bitx's own (the
/// warning didn't block its tag).
#[test]
fn a_newer_core_env_than_this_bitxs_is_a_status_warning() {
    if !common::require("python", common::has_python()) {
        return;
    }
    let h = Helper::new();
    h.bit("create python-lib money");
    // (tagged by a bitx whose Python env is 99.0.0: this bitx records only the version it ships)
    let r = h.run_with("tag --skip-build -m first", &[("BITX_TEST_CORE_ENV_VERSION", "99.0.0")]);
    assert!(r.ok, "{}", r.out);
    assert_eq!(recorded_env(&h, "my-scope/money"), "cocycles.envs/python@99.0.0");
    let v = h.json("status");
    assert!(v.to_string().contains("NewerCoreEnv"), "{v}");
    let out = h.bit("status");
    assert!(out.contains("newer env than this bitx's"), "{out}");
}

/// A crate on the Node env (tagged before core envs had versions, or a variant setting it) takes none of the Node env's
/// npm dev packages (`@types/jest`, `@types/node`): its next tag isn't blocked on packages it never uses.
#[test]
fn a_crate_on_the_node_env_takes_no_npm_dev_packages() {
    if !common::require("cargo", common::has("cargo")) {
        return;
    }
    let h = Helper::new();
    h.remove(".bitmap");
    git(&h, &["init", "-q"]);
    h.bit("create rust-app ledger-cli");
    // (the issue the case workspaces ignore - the default env's forced packages aren't installed in them - is the one
    // this is about)
    let ws = h.read("workspace.jsonc").replace("\n  \"teambit.component/issues\": { \"ignoreIssues\": [\"MissingManuallyConfiguredPackages\"] },", "");
    assert!(!ws.contains("MissingManuallyConfiguredPackages"));
    let variants = "\"teambit.workspace/variants\": {\n    \"my-scope/ledger-cli\": { \"teambit.envs/envs\": { \"env\": \"teambit.harmony/node\" } }\n  },\n  ";
    let at = ws.find("\"teambit.workspace/workspace\"").unwrap();
    h.write("workspace.jsonc", &format!("{}{variants}{}", &ws[..at], &ws[at..]));
    h.bit("tag --skip-build -m first");
    assert_eq!(envs_aspect_env(&head_version(&h, "my-scope/ledger-cli")), "teambit.harmony/node");
    let main = "my-scope/ledger-cli/src/main.rs";
    let src = h.read(main);
    h.write(main, &format!("{src}\n// an edit\n"));
    let status = h.bit("status");
    assert!(!status.contains("configured packages not installed") && !status.contains("@types/jest"), "{status}");
    h.bit("tag --skip-build -m second");
}

/// `ci pr --dry-run` says what the real run's export would refuse: components whose env isn't on its scope.
#[test]
fn ci_pr_dry_run_checks_the_env_is_on_its_scope() {
    if !common::require("python", common::has_python()) {
        return;
    }
    let h = Helper::with_remote("my-scope");
    h.remote("cocycles.envs");
    let bare = h.root.join("origin.git");
    let out = Command::new("git").args(["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()]).output().unwrap();
    assert!(out.status.success());
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["remote", "add", "origin", bare.to_str().unwrap()]);
    h.remove(".bitmap");
    h.write(".gitignore", "node_modules/\n.bit/\n");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    git(&h, &["push", "-q", "origin", "main"]);
    git(&h, &["checkout", "-q", "-b", "add-shop"]);
    h.bit("create python-app shop-cli");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "add shop-cli"]);
    let out = h.fails("ci pr --dry-run");
    assert!(out.contains("their env isn't on its scope") && out.contains("shop-cli (cocycles.envs/python@"), "{out}");
    release_envs(&h);
    let out = h.bit("ci pr --dry-run");
    assert!(out.contains("every env the export needs is on its scope"), "{out}");
}

/// A component never versioned gets its core env unless something configures another for it: a variant aimed at it
/// keeps its env; the catch-all `*` (the JavaScript default) doesn't override a Python project's core env.
#[test]
fn a_variant_aimed_at_a_component_keeps_its_env() {
    if !common::require("python", common::has_python()) {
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
    if !common::require("cargo", common::has("cargo")) {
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

/// An aspect's data on a Version.
fn aspect_data<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == name).map(|e| &e["data"]).unwrap_or(&Value::Null)
}

/// What Bit Cloud shows of a language component with a plain tag: its env's badge - the envs data legacy records from
/// an env's descriptor (type, id, name, icon, description) - and the description and labels its manifest gives, as doc
/// props (its README's frontmatter first; the manifest is the doc when there's no README). Nothing reads modified, and
/// the next tag records them again.
#[test]
fn language_components_record_their_envs_badge_and_manifest_description() {
    let h = Helper::new();
    // (name, env, manifest, description, keywords)
    let mut comps: Vec<(&str, &str, &str, &str, Vec<&str>)> = Vec::new();
    if common::require("python", common::has_python()) {
        h.bit("create python-lib money");
        let p = h.read("my-scope/money/pyproject.toml").replacen("description = \"\"", "description = \"Money for shops\"\nkeywords = [\"money\", \"shop\"]", 1);
        h.write("my-scope/money/pyproject.toml", &p);
        comps.push(("money", "python", "pyproject.toml", "Money for shops", vec!["money", "shop"]));
    }
    if common::require("cargo", common::has("cargo")) {
        h.bit("create rust-lib ledger");
        let c = h.read("my-scope/ledger/Cargo.toml").replacen("[package]\n", "[package]\ndescription = \"Double-entry ledgers\"\nkeywords = [\"ledger\"]\n", 1);
        h.write("my-scope/ledger/Cargo.toml", &c);
        // no README: the manifest is the doc
        h.remove("my-scope/ledger/README.md");
        comps.push(("ledger", "rust", "Cargo.toml", "Double-entry ledgers", vec!["ledger"]));
    }
    if common::require("mvn", common::has("mvn")) && common::require("java", common::has("java")) {
        h.bit("create java-lib invoices");
        let at = h.read("my-scope/invoices/pom.xml");
        let i = at.rfind("</project>").unwrap();
        h.write("my-scope/invoices/pom.xml", &format!("{}  <description>\n    Invoices and\n    taxes\n  </description>\n{}", &at[..i], &at[i..]));
        comps.push(("invoices", "java", "pom.xml", "Invoices and taxes", vec![]));
    }
    h.bit("tag --skip-build -m first");
    let check = |h: &Helper, readme_description: Option<&str>| {
        for (name, lang, manifest, description, keywords) in &comps {
            let v = head_version(h, &format!("my-scope/{name}"));
            let envs = aspect_data(&v, "teambit.envs/envs");
            assert_eq!(envs["type"], *lang, "{name}: {envs}");
            assert_eq!(envs["id"], format!("cocycles.envs/{lang}"), "{name}: {envs}");
            assert!(envs["name"].as_str().is_some_and(|n| !n.is_empty()) && envs["description"].as_str().is_some_and(|n| !n.is_empty()), "{name}: {envs}");
            // (Rust's own colored icon: the plain rust.svg renders black, invisible on a dark theme)
            let icon = if *lang == "rust" { "rust-lang" } else { lang };
            assert_eq!(envs["icon"], format!("https://static.bit.dev/extensions-icons/{icon}.svg"), "{name}: {envs}");
            let doc = &aspect_data(&v, "teambit.docs/docs")["doc"];
            let has_readme = h.ws.join(format!("my-scope/{name}/README.md")).is_file();
            assert_eq!(doc["filePath"], if has_readme { "README.md" } else { *manifest }, "{name}: {doc}");
            let prop = |p: &str| doc["props"].as_array().unwrap().iter().find(|x| x["name"] == p).map(|x| x["value"].clone());
            let want = if *name == "money" { readme_description.unwrap_or(description) } else { description };
            assert_eq!(prop("description"), Some(Value::from(want)), "{name}: {doc}");
            assert_eq!(prop("labels"), (!keywords.is_empty()).then(|| Value::from(keywords.clone())), "{name}: {doc}");
        }
        let status = h.bit("status");
        assert!(!status.contains("modified") && !status.contains('●'), "{status}");
    };
    check(&h, None);
    if comps.is_empty() {
        return;
    }
    // the README's frontmatter description wins over the manifest's; its labels still come from the manifest
    if comps.iter().any(|c| c.0 == "money") {
        h.write("my-scope/money/README.md", "---\ndescription: From the README\n---\n# money\n");
    }
    h.bit("tag --unmodified --skip-build -m again");
    check(&h, Some("From the README"));
}

/// A component whose env changes in a tag records the new env's data, never the old core env's badge: off the Python
/// env to Node (Node's type and icon, no Python name or description), and back to Python - by `env set`, then again by
/// `env replace` - which stays configured on the versioned component and is what its next tag records.
#[test]
fn an_env_change_records_the_new_envs_badge() {
    if !common::require("python", common::has_python()) {
        return;
    }
    let h = Helper::new();
    h.bit("create python-lib money");
    h.bit("tag --skip-build -m first");
    assert_eq!(aspect_data(&head_version(&h, "my-scope/money"), "teambit.envs/envs")["type"], "python");
    for back in ["env set my-scope/money cocycles.envs/python", "env replace teambit.harmony/node cocycles.envs/python"] {
        h.bit("env set my-scope/money teambit.harmony/node");
        h.bit("tag --skip-build --ignore-issues * -m node");
        let envs = aspect_data(&head_version(&h, "my-scope/money"), "teambit.envs/envs").clone();
        assert_eq!(envs["id"], "teambit.harmony/node", "{envs}");
        assert_eq!(envs["type"], "node", "{envs}");
        assert_eq!(envs["icon"], "https://static.bit.dev/extensions-icons/nodejs.svg", "{envs}");
        assert!(envs.get("name").is_none() && envs.get("description").is_none(), "{envs}");
        h.bit(back);
        let list = h.json("list");
        assert_eq!(list[0]["env"], "cocycles.envs/python", "{back}: {list}");
        let status = h.bit("status");
        assert!(status.contains("changed") || status.contains("modified"), "{back}: the env change is a change to tag: {status}");
        h.bit("tag --skip-build --ignore-issues * -m back");
        let envs = aspect_data(&head_version(&h, "my-scope/money"), "teambit.envs/envs").clone();
        assert_eq!((envs["id"].as_str(), envs["type"].as_str(), envs["name"].as_str()), (Some("cocycles.envs/python"), Some("python"), Some("Python")), "{back}: {envs}");
        assert_eq!(envs["icon"], "https://static.bit.dev/extensions-icons/python.svg", "{envs}");
        assert_eq!(recorded_env(&h, "my-scope/money"), format!("cocycles.envs/python@{}", env_version("python")));
        let status = h.bit("status");
        assert!(!status.contains("modified") && !status.contains('●'), "{back}: {status}");
    }
}

/// Manifest mode (a bit.lock workspace): a versioned Python project set to another env stays on it across its tag - the
/// choice stays in bit.lock, over the core env its manifest implies - and nothing reads modified; set back to Python,
/// bit.lock configures nothing again and its next tag records the Python env and its badge.
#[test]
fn a_manifest_component_tagged_on_another_env_stays_on_it() {
    if !common::require("python", common::has_python()) {
        return;
    }
    let h = Helper::new();
    h.remove(".bitmap");
    h.bit("create python-lib money");
    h.bit("create python-lib bills");
    h.bit("tag --skip-build -m first");
    let env_of = |h: &Helper, name: &str| {
        let list = h.json("list");
        list.as_array().unwrap().iter().find(|c| c["id"].as_str().is_some_and(|i| i.ends_with(&format!("/{name}")))).map(|c| c["env"].as_str().unwrap_or_default().to_string()).unwrap_or_default()
    };
    let clean = |h: &Helper, when: &str| {
        let status = h.bit("status");
        assert!(!status.contains("modified") && !status.contains('●'), "{when}: {status}");
    };
    clean(&h, "after the first tag");
    h.bit("env set my-scope/money teambit.harmony/node");
    h.bit("tag --skip-build --ignore-issues * -m node");
    assert_eq!(aspect_data(&head_version(&h, "my-scope/money"), "teambit.envs/envs")["type"], "node");
    assert_eq!(env_of(&h, "money"), "teambit.harmony/node");
    // (an unchanged versioned project still resolves to its core env)
    assert_eq!(env_of(&h, "bills"), "cocycles.envs/python");
    clean(&h, "after the Node tag");
    h.bit("env set my-scope/money cocycles.envs/python");
    assert_eq!(env_of(&h, "money"), "cocycles.envs/python");
    h.bit("tag --skip-build --ignore-issues * -m back");
    let envs = aspect_data(&head_version(&h, "my-scope/money"), "teambit.envs/envs").clone();
    assert_eq!((envs["id"].as_str(), envs["type"].as_str(), envs["icon"].as_str()), (Some("cocycles.envs/python"), Some("python"), Some("https://static.bit.dev/extensions-icons/python.svg")), "{envs}");
    assert_eq!(recorded_env(&h, "my-scope/money"), format!("cocycles.envs/python@{}", env_version("python")));
    assert_eq!(env_of(&h, "money"), "cocycles.envs/python");
    clean(&h, "after the Python tag");
    assert!(!h.read("bit.lock").contains("teambit.harmony/node"), "{}", h.read("bit.lock"));
}

/// Manifest mode: a versioned Python project set to a custom env at a version (not a core env) keeps it in bit.lock
/// across its tag - its next tag is on that env again, not back on its core env.
#[test]
fn a_manifest_component_set_to_a_custom_env_keeps_it_across_tags() {
    if !common::require("python", common::has_python()) {
        return;
    }
    let h = Helper::new();
    h.remove(".bitmap");
    h.bit("create python-lib greeter");
    h.bit("tag --skip-build -m first");
    h.bit("env set my-scope/greeter some-org.envs/python@1.0.0");
    // (an env that isn't installed here: its issue is ignored, the choice is what's checked)
    h.bit("tag --skip-build --ignore-issues NonLoadedEnv -m custom");
    let lock = h.read("bit.lock");
    let lock: Value = serde_json::from_str(&lock[lock.find('{').unwrap()..]).unwrap();
    let config = &lock["components"]["my-scope/greeter"]["config"];
    assert_eq!(config["teambit.envs/envs"]["env"], "some-org.envs/python", "{lock}");
    assert!(config.get("some-org.envs/python@1.0.0").is_some(), "{lock}");
    assert_eq!(recorded_env(&h, "my-scope/greeter"), "some-org.envs/python@1.0.0");
    let list = h.json("list");
    let env = list.as_array().unwrap().iter().find(|c| c["id"].as_str().is_some_and(|i| i.ends_with("/greeter"))).map(|c| c["env"].clone());
    assert_eq!(env, Some(Value::from("some-org.envs/python")), "{list}");
    // its next tag is on it again (the version records the env it's configured with, not the core env it was on)
    h.bit("tag --skip-build --unmodified --ignore-issues NonLoadedEnv -m again");
    assert_eq!(recorded_env(&h, "my-scope/greeter"), "some-org.envs/python@1.0.0");
}

/// The upgrade path, manifest mode: a versioned Python project whose version records the Node env (an earlier bitx's
/// default for it) with nothing configured in bit.lock moves to its core env - its next tag records the Python env.
#[test]
fn a_manifest_component_recorded_on_node_moves_to_its_core_env() {
    if !common::require("python", common::has_python()) {
        return;
    }
    let h = Helper::with_remote("my-scope");
    h.remote("cocycles.envs");
    h.remove(".bitmap");
    h.bit("create python-lib money");
    h.bit("env set my-scope/money teambit.harmony/node");
    h.bit("tag --skip-build --ignore-issues * -m node");
    assert_eq!(aspect_data(&head_version(&h, "my-scope/money"), "teambit.envs/envs")["id"], "teambit.harmony/node");
    // (as an earlier bitx left it: the version on Node, bit.lock configuring no env)
    let lock = h.read("bit.lock");
    let at = lock.find('{').unwrap();
    let mut v: Value = serde_json::from_str(&lock[at..]).unwrap();
    for (_, c) in v["components"].as_object_mut().unwrap() {
        c.as_object_mut().unwrap().remove("config");
    }
    h.write("bit.lock", &format!("{}{}\n", &lock[..at], serde_json::to_string_pretty(&v).unwrap()));
    let list = h.json("list");
    assert_eq!(list[0]["env"], "cocycles.envs/python", "{list}");
    h.bit("tag --skip-build --ignore-issues * --unmodified -m upgrade");
    let envs = aspect_data(&head_version(&h, "my-scope/money"), "teambit.envs/envs").clone();
    assert_eq!((envs["id"].as_str(), envs["type"].as_str()), (Some("cocycles.envs/python"), Some("python")), "{envs}");
    // pinned at the version this bitx ships, as a new component records it
    assert_eq!(recorded_env(&h, "my-scope/money"), format!("cocycles.envs/python@{}", env_version("python")));
    let status = h.bit("status");
    assert!(!status.contains("modified") && !status.contains('●'), "{status}");
    // an unchanged re-tag records the same env, pinned the same
    h.bit("tag --skip-build --ignore-issues * --unmodified -m again");
    assert_eq!(recorded_env(&h, "my-scope/money"), format!("cocycles.envs/python@{}", env_version("python")));
    let status = h.bit("status");
    assert!(!status.contains("modified") && !status.contains('●'), "{status}");
    // the export checks that very env version (a dry run checks it too): refused while its scope lacks it, through
    // once it has it
    let out = h.fails("export --dry-run");
    assert!(out.contains(&format!("my-scope/money (cocycles.envs/python@{})", env_version("python"))), "{out}");
    release_envs(&h);
    h.bit("export --dry-run");
}

/// A bitx upgrade (its Python env shipped at a later version) never marks a versioned component modified: the env
/// version its Version records stays - even where the model's config doesn't propagate (a variant with `propagate:
/// false`) - in a .bitmap and a manifest-mode workspace; a re-tag records the same pin.
#[test]
fn a_bitx_upgrade_keeps_the_recorded_env_version() {
    if !common::require("python", common::has_python()) {
        return;
    }
    let upgraded = [("BITX_TEST_CORE_ENV_VERSION", "99.0.0")];
    for manifest_mode in [false, true] {
        let h = Helper::new();
        if manifest_mode {
            h.remove(".bitmap");
        }
        h.bit("create python-lib money");
        // (a variant that doesn't propagate: the model's non-specific config - the env's pinned entry - is skipped)
        let ws = h.read("workspace.jsonc");
        let variants = "\"teambit.workspace/variants\": {\n    \"my-scope/money\": { \"propagate\": false, \"teambit.envs/envs\": { \"env\": \"cocycles.envs/python\" } }\n  },\n  ";
        let at = ws.find("\"teambit.workspace/workspace\"").unwrap();
        h.write("workspace.jsonc", &format!("{}{variants}{}", &ws[..at], &ws[at..]));
        h.bit("tag --skip-build -m first");
        let pinned = format!("cocycles.envs/python@{}", env_version("python"));
        assert_eq!(recorded_env(&h, "my-scope/money"), pinned);
        let r = h.run_with("status", &upgraded);
        assert!(r.ok && !r.out.contains("modified") && !r.out.contains('●'), "manifest mode {manifest_mode}: {}", r.out);
        let r = h.run_with("tag --skip-build --unmodified -m again", &upgraded);
        assert!(r.ok, "{}", r.out);
        assert_eq!(recorded_env(&h, "my-scope/money"), pinned, "manifest mode {manifest_mode}");
    }
}

/// A Python env version asked for explicitly that this bitx doesn't ship - a variant's `env: cocycles.envs/python@0.9.0`,
/// `env set` to a pinned version - is told, and the version this bitx runs is the one recorded.
#[test]
fn an_unshipped_core_env_version_is_told_and_the_shipped_one_recorded() {
    if !common::require("python", common::has_python()) {
        return;
    }
    let pinned = format!("cocycles.envs/python@{}", env_version("python"));
    let told = format!("cocycles.envs/python@0.9.0 is configured, but this bitx runs {pinned}");
    let h = Helper::new();
    h.bit("create python-lib money");
    h.bit("create python-lib bills");
    let ws = h.read("workspace.jsonc");
    let variants = "\"teambit.workspace/variants\": {\n    \"my-scope/money\": { \"teambit.envs/envs\": { \"env\": \"cocycles.envs/python@0.9.0\" } }\n  },\n  ";
    let at = ws.find("\"teambit.workspace/workspace\"").unwrap();
    h.write("workspace.jsonc", &format!("{}{variants}{}", &ws[..at], &ws[at..]));
    let out = h.bit("tag --skip-build -m first");
    assert!(out.contains(&told), "{out}");
    assert_eq!(out.matches(&told).count(), 1, "told once: {out}");
    assert_eq!(recorded_env(&h, "my-scope/money"), pinned);
    // a versioned component set to the version explicitly
    h.bit("env set my-scope/bills cocycles.envs/python@0.9.0");
    let out = h.bit("tag --skip-build -m pinned");
    assert!(out.contains(&told), "{out}");
    assert_eq!(recorded_env(&h, "my-scope/bills"), pinned);
}

/// bitx's env components imported into another workspace: an env brings the contract it depends on along, at the
/// version it records - its dependency, on Bit's empty env like it.
#[test]
fn an_imported_env_brings_its_contract() {
    let h = Helper::with_remote("my-scope");
    h.remote("cocycles.envs");
    let _e = release_envs_at(&h, &env_version);
    let b = h.another_workspace("consumer", "acme.consumer");
    b.bit("import cocycles.envs/python -x");
    let list = b.json("list");
    let find = |name: &str| list.as_array().unwrap().iter().find(|c| c["id"].as_str().is_some_and(|i| i.starts_with(&format!("cocycles.envs/{name}")))).cloned();
    let python = find("python").unwrap_or_else(|| panic!("{list}"));
    let contract = find("env").unwrap_or_else(|| panic!("the contract came along: {list}"));
    assert_eq!(contract["localVersion"], env_version("env"), "{list}");
    for c in [&python, &contract] {
        assert_eq!(c["env"], "teambit.harmony/empty-env", "{list}");
    }
    let v = head_version(&b, "cocycles.envs/python");
    assert!(v["dependencies"].as_array().unwrap().iter().any(|d| d["id"]["name"] == "env" && d["id"]["version"] == env_version("env").as_str()), "{}", v["dependencies"]);
}

/// A contract release the python env is re-tagged on: its dependency and the policy legacy computes it from both move
/// to the contract's new version (the policy its first version recorded isn't kept).
#[test]
fn an_env_retagged_on_a_new_contract_records_the_new_version() {
    let h = Helper::with_remote("my-scope");
    h.remote("cocycles.envs");
    let e = release_envs_at(&h, &env_version);
    let (old, new) = (env_version("env"), "0.2.0");
    assert_ne!(old, new);
    let contract = e.read("envs/env/Cargo.toml").replacen(&format!("version = \"{old}\""), &format!("version = \"{new}\""), 1);
    e.write("envs/env/Cargo.toml", &contract);
    let python = e.read("envs/python/Cargo.toml").replace(&format!("path = \"../env\", version = \"{old}\""), &format!("path = \"../env\", version = \"{new}\""));
    e.write("envs/python/Cargo.toml", &python);
    git(&e, &["commit", "-qam", "contract 0.2.0"]);
    e.bit(&format!("tag cocycles.envs/env@{new} cocycles.envs/python@1.0.1 --skip-build -m contract"));
    let v = head_version(&e, "cocycles.envs/python");
    let dep = v["dependencies"].as_array().unwrap().iter().find(|d| d["id"]["name"] == "env").map(|d| d["id"]["version"].clone());
    assert_eq!(dep, Some(Value::from(new)), "{}", v["dependencies"]);
    let dr = v["extensions"].as_array().unwrap().iter().find(|x| x["name"] == "teambit.dependencies/dependency-resolver").unwrap();
    assert_eq!(dr["config"]["policy"]["dependencies"]["@cocycles/envs.env"], new, "{}", dr["config"]);
    assert_eq!(envs_aspect_env(&v), "teambit.harmony/empty-env");
    // the re-tagged ones read unmodified (java and rust, left on the old contract, read the move to the new one)
    let status = e.json("status");
    let modified: Vec<&str> = status["modifiedComponents"].as_array().unwrap().iter().filter_map(|c| c.as_str()).collect();
    for id in ["cocycles.envs/env", "cocycles.envs/python"] {
        assert!(!modified.contains(&id), "{id}: {status}");
    }
    assert!(modified.contains(&"cocycles.envs/java"), "{status}");
}

/// bitx's env crates tagged with `--build`, as their release does (no Ripple): each version built by its crates' own
/// pipeline, the contract too - though the other envs depend on it - and each with its own crate as its artifact.
#[test]
fn the_env_crates_build_locally_each_with_its_own_crate() {
    if !common::require("cargo", common::has("cargo")) {
        return;
    }
    let h = Helper::with_remote("my-scope");
    let e = h.another_workspace("envs", "cocycles.envs");
    e.remove(".bitmap");
    for c in ["env", "python", "java", "rust"] {
        copy_dir(&envs_dir().join(c), &e.ws.join("envs").join(c));
    }
    e.write("Cargo.toml", "[workspace]\nresolver = \"2\"\nmembers = [\"envs/env\", \"envs/python\", \"envs/java\", \"envs/rust\"]\n\n[workspace.package]\nedition = \"2021\"\nlicense = \"Apache-2.0\"\n");
    e.write("bit.lock", "{\n  \"lockfileVersion\": 1,\n  \"components\": {\n    \"envs/env\": { \"id\": \"cocycles.envs/env\", \"version\": \"\" },\n    \"envs/java\": { \"id\": \"cocycles.envs/java\", \"version\": \"\" },\n    \"envs/python\": { \"id\": \"cocycles.envs/python\", \"version\": \"\" },\n    \"envs/rust\": { \"id\": \"cocycles.envs/rust\", \"version\": \"\" }\n  }\n}\n");
    // (the lock the bitx repository has: a version's graph is its crates' lock)
    let lock = std::process::Command::new("cargo").args(["generate-lockfile", "--offline"]).current_dir(&e.ws).output().unwrap();
    assert!(lock.status.success(), "{}", String::from_utf8_lossy(&lock.stderr));
    git(&e, &["init", "-q"]);
    git(&e, &["add", "-A"]);
    git(&e, &["commit", "-qm", "envs"]);
    let at = |lang: &str| format!("cocycles.envs/{lang}@{}", env_version(lang));
    e.bit(&format!("tag {} {} {} {} --build -m envs", at("env"), at("python"), at("java"), at("rust")));
    for c in ["env", "python", "java", "rust"] {
        let v = head_version(&e, &format!("cocycles.envs/{c}"));
        assert_eq!(v["buildStatus"], "succeed", "cocycles.envs/{c}");
        let builder = v["extensions"].as_array().unwrap().iter().find(|x| x["name"] == "teambit.pipelines/builder").unwrap_or_else(|| panic!("cocycles.envs/{c}: no build data"));
        let tasks: Vec<&str> = builder["data"]["pipeline"].as_array().unwrap().iter().filter_map(|t| t["taskName"].as_str()).collect();
        // (the crate's own tasks, then the API schema and the overview every core env component's build records;
        // its artifacts: the crate, its tests' JUnit report, the schema, the API model and the overview page)
        assert_eq!(tasks, ["fetch", "build", "test", "crate", "ExtractSchema", "ExtractApi", "GeneratePreview"], "cocycles.envs/{c}");
        let files: Vec<&str> = builder["data"]["artifacts"].as_array().unwrap().iter().flat_map(|a| a["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str())).collect();
        let krate = if c == "env" { "bitx-env".to_string() } else { format!("bitx-env-{c}") };
        assert_eq!(files, [format!("crate/{krate}-{}.crate", env_version(c)), "artifacts/__bit_junit.xml".to_string(), "artifacts/schema.json".to_string(), "artifacts/api.json".to_string(), "artifacts/preview/index.html".to_string()], "cocycles.envs/{c}'s artifacts");
    }
}
