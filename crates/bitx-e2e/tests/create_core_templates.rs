//! `bitx create` from the core envs' templates (Python, Rust, Java): written as the repository writes its other
//! components, registered with the language's own tool, tracked - in bitmap and manifest mode - with no Bit runtime.

use crate::common;

use common::Helper;
use std::process::Command;

fn git(h: &Helper, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(&h.ws).env("GIT_AUTHOR_NAME", "dev").env("GIT_AUTHOR_EMAIL", "dev@example.com").env("GIT_COMMITTER_NAME", "dev").env("GIT_COMMITTER_EMAIL", "dev@example.com").output().unwrap();
    assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
}

/// The templates are listed under their env, next to the JavaScript ones.
#[test]
fn templates_lists_the_core_envs_templates() {
    let h = Helper::new();
    let list = h.json("templates");
    let names: Vec<(String, String)> = list.as_array().unwrap().iter().map(|t| (t["name"].as_str().unwrap().to_string(), t["aspectId"].as_str().unwrap().to_string())).collect();
    for (name, env) in [("python-lib", "cocycles.envs/python"), ("python-service", "cocycles.envs/python"), ("rust-lib", "cocycles.envs/rust"), ("rust-app", "cocycles.envs/rust"), ("java-lib", "cocycles.envs/java"), ("java-app", "cocycles.envs/java")] {
        assert!(names.iter().any(|(n, e)| n == name && e == env), "{name} under {env}: {names:?}");
    }
}

/// Bitmap mode: each component tracked at the workspace's default directory, with its core env; the workspace takes
/// Python and Java (opt-in) when one is created; a crate gets a root Cargo.toml listing it, a Java module a root
/// aggregator pom with it in its modules and as its parent.
#[test]
fn create_in_bitmap_mode() {
    let h = Helper::new();
    let out = h.bit("create python-lib money");
    assert!(out.contains("cocycles.envs/python"), "{out}");
    h.bit("create rust-lib ledger");
    h.bit("create java-lib invoices");
    let ws = h.read("workspace.jsonc");
    assert!(ws.contains("\"python\"") && ws.contains("\"java\""), "{ws}");
    let list = h.json("list");
    let ids: Vec<String> = list.as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap().to_string()).collect();
    for id in ["my-scope/money", "my-scope/ledger", "my-scope/invoices"] {
        assert!(ids.iter().any(|i| i.starts_with(id)), "{id} in {ids:?}");
    }
    assert!(h.ws.join("my-scope/money/src/money/__init__.py").is_file() && h.ws.join("my-scope/money/tests/test_money.py").is_file());
    let cargo = h.read("Cargo.toml");
    assert!(cargo.contains("my-scope/ledger"), "{cargo}");
    let root_pom = h.read("pom.xml");
    assert!(root_pom.contains("<packaging>pom</packaging>") && root_pom.contains("<module>my-scope/invoices</module>"), "{root_pom}");
    let pom = h.read("my-scope/invoices/pom.xml");
    assert!(pom.contains("<parent>") && pom.contains("<relativePath>../../pom.xml</relativePath>"), "{pom}");
    // the crate builds and its test passes, with nothing but cargo
    let built = Command::new("cargo").args(["test", "-q"]).current_dir(&h.ws).envs(common::toolchain_env()).output().unwrap();
    assert!(built.status.success(), "{}{}", String::from_utf8_lossy(&built.stdout), String::from_utf8_lossy(&built.stderr));
}

/// Manifest mode, in a repository with conventions: a component goes where its workspace's glob is (uv's `libs/*`,
/// Cargo's `crates/*`), a crate inherits the workspace's shared fields, a Gradle project is included in the settings,
/// and status finds them (a FastAPI project as a service).
#[test]
fn create_in_manifest_mode_follows_the_repository() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("pyproject.toml", "[tool.uv.workspace]\nmembers = [\"libs/*\"]\n");
    h.write("Cargo.toml", "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n\n[workspace.package]\nedition = \"2024\"\n");
    h.write("settings.gradle.kts", "rootProject.name = \"shop\"\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h.bit("create python-service billing-api");
    h.bit("create rust-lib ledger");
    h.bit("create java-lib invoices");
    assert!(h.ws.join("libs/billing-api/pyproject.toml").is_file() && h.ws.join("crates/ledger/Cargo.toml").is_file() && h.ws.join("invoices/build.gradle.kts").is_file());
    assert!(h.read("crates/ledger/Cargo.toml").contains("edition.workspace = true"));
    assert!(h.read("settings.gradle.kts").contains("include(\":invoices\")"));
    let status = h.json("status");
    let units = status["units"].as_array().unwrap();
    let kind = |name: &str| units.iter().find(|u| u["id"].as_str().is_some_and(|i| i.ends_with(&format!("/{name}")))).map(|u| u["kind"].as_str().unwrap_or_default().to_string());
    assert_eq!(kind("billing-api").as_deref(), Some("service"), "{status}");
    assert!(kind("ledger").is_some() && kind("invoices").is_some(), "{status}");
}

/// A workspace env's own template named like a built-in one (`python-lib`) is the one `create` uses: the built-ins
/// come after the configured envs' templates, as the core aspects' do.
#[test]
fn an_env_template_named_like_a_built_in_one_wins() {
    let h = Helper::new();
    let pkg = "node_modules/@gen/generators.py-gen";
    h.write(&format!("{pkg}/package.json"), r#"{"name":"@gen/generators.py-gen","version":"0.0.1","main":"dist/gen.bit-env.js","componentId":{"scope":"gen.generators","name":"py-gen","version":"0.0.1"}}"#);
    h.write(
        &format!("{pkg}/dist/gen.bit-env.js"),
        r#"class GenEnv {
  constructor() { this.name = 'py-gen'; }
  generators() {
    return [{
      name: 'python-lib',
      description: "the workspace's own python-lib",
      env: 'teambit.harmony/node',
      generateFiles: (ctx) => [{ relativePath: 'index.ts', content: `export const ${ctx.camelCaseName || 'x'} = 1;\n`, isMain: true }],
      config: { 'teambit.envs/envs': { env: 'teambit.harmony/node' } },
    }];
  }
}
module.exports = GenEnv;
"#,
    );
    // (into the generator config `init` wrote: its envs list)
    let ws = h.read("workspace.jsonc");
    let at = ws.find("\"teambit.generator/generator\"").expect("init's generator config");
    let envs = at + ws[at..].find("\"envs\": [").expect("its envs") + "\"envs\": [".len();
    h.write("workspace.jsonc", &format!("{}\"gen.generators/py-gen\",{}", &ws[..envs], &ws[envs..]));
    let out = h.run("create python-lib money").out;
    assert!(h.path("my-scope/money/index.ts").is_file(), "the env's template:\n{out}");
    assert!(!h.path("my-scope/money/pyproject.toml").exists(), "not the built-in:\n{out}");
    assert!(!h.read("workspace.jsonc").contains("\"languages\""), "the built-in's workspace edit didn't happen");
}

/// The app templates run with `bitx run`, each with its own toolchain: `cargo run`, the project's script, the Java
/// module's main class (its package an identifier though the default scope `my-scope` isn't one); every template
/// writes a README, its docs page.
#[test]
fn the_app_templates_run_with_bitx_run() {
    // (both create and run a Java app, resolving its dependencies into ~/.m2)
    let _maven = common::maven_lock();
    let h = Helper::new();
    git(&h, &["init", "-q"]);
    h.remove(".bitmap");
    let mut apps = Vec::new();
    if common::require("cargo", common::has("cargo")) {
        h.bit("create rust-app ledger-cli");
        apps.push("ledger-cli");
    }
    if common::require("mvn", common::has("mvn")) && common::require("java", common::has("java")) {
        h.bit("create java-app pricing-cli");
        assert!(h.path("my-scope/pricing-cli/src/main/java/myscope/pricingcli/PricingCli.java").is_file(), "a Java package from my-scope");
        apps.push("pricing-cli");
    }
    if common::require("python", common::has_python()) {
        h.bit("create python-app shop-cli");
        apps.push("shop-cli");
    }
    for app in &apps {
        assert!(h.read(&format!("my-scope/{app}/README.md")).contains(&format!("bitx run {app}")));
        let out = h.bit(&format!("run {app}"));
        assert!(out.contains("Hello, world!"), "bitx run {app}:\n{out}");
    }
}

/// The apps a manifest workspace made, exported and imported into a fresh bitmap workspace that takes no Python or Java
/// yet: they land where they were (`my-scope/<name>`), the workspace takes their languages, the Java modules get the
/// parent pom they inherit from, the crate's Cargo.toml stays as recorded (not modified) - and each runs there.
#[test]
fn imported_apps_land_where_they_were_and_run() {
    // (both create and run a Java app, resolving its dependencies into ~/.m2)
    let _maven = common::maven_lock();
    let h = Helper::with_remote("my-scope");
    git(&h, &["init", "-q"]);
    h.remove(".bitmap");
    let mut apps = Vec::new();
    if common::require("cargo", common::has("cargo")) {
        h.bit("create rust-app ledger-cli");
        apps.push("ledger-cli");
    }
    if common::require("mvn", common::has("mvn")) && common::require("java", common::has("java")) {
        h.bit("create java-app pricing-cli");
        apps.push("pricing-cli");
    }
    if common::require("python", common::has_python()) {
        h.bit("create python-app shop-cli");
        apps.push("shop-cli");
    }
    h.bit("tag --skip-build -m first");
    let r = h.run_with("export", &[("BITX_EXPORT_BITX_ENVS", "1")]);
    assert!(r.ok, "{}", r.out);
    let b = h.another_workspace("consumer", "acme.consumer");
    let ids: Vec<String> = apps.iter().map(|a| format!("my-scope/{a}")).collect();
    let out = b.bit(&format!("import {} -x", ids.join(" ")));
    if apps.contains(&"pricing-cli") {
        assert!(out.contains("the workspace takes Java components now") && b.read("pom.xml").contains("<module>my-scope/pricing-cli</module>"), "{out}");
    }
    if apps.contains(&"shop-cli") {
        assert!(out.contains("the workspace takes Python components now"), "{out}");
    }
    let status = b.bit("status");
    assert!(!status.contains("modified") && !status.contains('●'), "nothing imported reads modified:\n{status}");
    for app in &apps {
        let out = b.bit(&format!("run {app}"));
        assert!(out.contains("Hello, world!"), "bitx run {app} in the importing workspace:\n{out}");
    }
}
