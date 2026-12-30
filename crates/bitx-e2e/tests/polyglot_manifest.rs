//! A manifest-mode workspace with several languages side by side: npm packages, Cargo crates, Python projects
//! (a uv workspace's members) and Java modules (Maven, Gradle). Each Python project is a component its own toolchain builds - no env: status lists
//! it with its kind and pyproject.toml version, a tag writes its version back (and the `==` / `~=` pins other
//! projects have on it), compile byte-compiles it (a syntax error fails that project only) and its generated files
//! (bytecode, an editable install's egg-info) are never its files.

use crate::common;

use common::Helper;
use serde_json::Value;
use std::process::Command;

fn git(h: &Helper, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(&h.ws)
        .env("GIT_AUTHOR_NAME", "dev")
        .env("GIT_AUTHOR_EMAIL", "dev@example.com")
        .env("GIT_COMMITTER_NAME", "dev")
        .env("GIT_COMMITTER_EMAIL", "dev@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
}

/// An npm package (`packages/ui`), a crate (`crates/core`), and two Python projects: the library `acme-money`
/// (src layout) and the service `billing` (flat layout, FastAPI) pinning it at `==1.2.0`. Committed.
fn mixed_workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    enable_languages(&h);
    h.write("package.json", r#"{ "name": "mono", "private": true, "workspaces": ["packages/*"] }"#);
    h.write("packages/ui/package.json", r#"{ "name": "ui", "version": "1.0.0", "main": "src/index.ts" }"#);
    h.write("packages/ui/src/index.ts", "export const ui = 1;\n");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n\n[workspace.dependencies]\ncore = { path = \"crates/core\" }\n");
    h.write("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.3.1\"\nedition = \"2021\"\n");
    h.write("crates/core/src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    // depends on core through the workspace's dependency table
    h.write("crates/cli/Cargo.toml", "[package]\nname = \"cli\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\ncore.workspace = true\n");
    h.write("crates/cli/src/main.rs", "fn main() { println!(\"{}\", core::add(1, 2)); }\n");
    // the uv workspace's root is virtual (no [project]): the repo's root is the npm one
    h.write("pyproject.toml", "[tool.uv.workspace]\nmembers = [\"py/*\"]\nexclude = [\"py/scratch\"]\n");
    h.write("py/money/pyproject.toml", "[project]\nname = \"acme-money\"\nversion = \"1.2.0\" # the release\n");
    h.write("py/money/src/acme_money/__init__.py", "def fmt(amount: int) -> str:\n    return f\"${amount}\"\n");
    h.write("py/billing/pyproject.toml", "[project]\nname = \"billing\"\nversion = \"0.1.0\"\ndependencies = [\n  \"acme-money==1.2.0\",\n  \"fastapi>=0.100\",\n]\n");
    h.write("py/billing/billing/__init__.py", "from acme_money import fmt\n\n\ndef invoice() -> str:\n    return fmt(3)\n");
    h.write("py/scratch/pyproject.toml", "[project]\nname = \"scratch\"\nversion = \"0.0.1\"\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h
}

/// What `bitx init` writes in a new workspace: it takes Python and Java components (an existing workspace, made
/// without the setting, takes none).
fn enable_languages(h: &Helper) {
    let ws = h.read("workspace.jsonc");
    let edited = ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\", \"java\"],", 1);
    assert_ne!(ws, edited, "no teambit.workspace/workspace in {ws}");
    h.write("workspace.jsonc", &edited);
}

fn unit<'a>(units: &'a Value, id: &str) -> &'a Value {
    units.as_array().unwrap().iter().find(|u| u["id"] == id).unwrap_or_else(|| panic!("no unit {id} in {units}"))
}

fn files(h: &Helper, id: &str) -> Vec<String> {
    let show = h.json(&format!("show {id}"));
    let files = show.as_array().unwrap().iter().find(|s| s["title"] == "files").map(|s| s["json"].clone()).unwrap_or_default();
    let mut files: Vec<String> = files.as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_string()).collect();
    files.sort();
    files
}

fn has_python() -> bool {
    common::python().arg("--version").output().is_ok_and(|o| o.status.success())
}

#[test]
fn every_language_is_a_unit_of_the_workspace() {
    let h = mixed_workspace();
    let v = h.status();
    let units = &v["units"];
    assert_eq!(units.as_array().unwrap().len(), 5, "{v}");
    let money = unit(units, "my-scope/acme-money");
    assert_eq!((money["kind"].as_str(), money["manifestType"].as_str(), money["version"].as_str()), (Some("library"), Some("project"), Some("1.2.0")), "{money}");
    let billing = unit(units, "my-scope/billing");
    assert_eq!((billing["kind"].as_str(), billing["kindReason"].as_str()), (Some("service"), Some("depends on fastapi")), "{billing}");
    assert_eq!(unit(units, "my-scope/core")["manifestType"], "crate");
    // the excluded member isn't one
    assert!(!units.to_string().contains("scratch"), "{units}");
    // dependents, from the manifests: billing requires acme-money, cli takes core from the workspace's table
    assert_eq!(money["dependents"], 1, "{money}");
    assert_eq!(unit(units, "my-scope/core")["dependents"], 1, "{units}");
    assert_eq!(unit(units, "my-scope/billing")["dependents"], 0, "{units}");
    // a project's Bit settings: [tool.bit]
    h.write("py/money/pyproject.toml", "[project]\nname = \"acme-money\"\nversion = \"1.2.0\"\n\n[tool.bit]\nname = \"finance/money\"\nkind = \"service\"\n");
    let v = h.status();
    let money = unit(&v["units"], "my-scope/finance/money");
    assert_eq!(money["kindReason"], "declared in pyproject.toml (tool.bit.kind)", "{money}");
}

#[test]
fn a_tag_writes_pyproject_versions_and_the_pins_on_them_follow() {
    let h = mixed_workspace();
    h.bit("tag -m first");
    h.write("py/money/src/acme_money/__init__.py", "def fmt(amount: int) -> str:\n    return f\"${amount}\"\n\n\ndef parse(s: str) -> int:\n    return int(s)\n");
    // a function added: a feature, read from the API (Python's own parser)
    let out = h.bit("tag -m parse");
    assert!(out.contains("1.2.1 → 1.3.0") && out.contains("`parse` function added"), "{out}");
    // (Python projects only: Ripple doesn't build them - what does, said instead)
    assert!(out.contains("Ripple doesn't build Python, Java or Rust components") && !out.contains("Ripple builds them"), "{out}");
    let money = h.read("py/money/pyproject.toml");
    assert!(money.contains("version = \"1.3.0\" # the release"), "{money}");
    let billing = h.read("py/billing/pyproject.toml");
    assert!(billing.contains("\"acme-money==1.3.0\",") && billing.contains("\"fastapi>=0.100\","), "{billing}");
    // a function removed: breaking
    h.write("py/money/src/acme_money/__init__.py", "def parse(s: str) -> int:\n    return int(s)\n");
    let out = h.bit("tag -m drop-fmt");
    assert!(out.contains("1.3.0 → 2.0.0"), "{out}");
}

#[test]
fn a_pep440_pre_release_version_is_tagged_from_not_from_scratch() {
    let h = mixed_workspace();
    // a release candidate, as Python writes it: read as 1.3.0-rc.1, not as a version that isn't one
    h.write("py/money/pyproject.toml", "[project]\nname = \"acme-money\"\nversion = \"1.3.0rc1\" # the release\n");
    git(&h, &["commit", "-qam", "rc"]);
    let v = h.status();
    assert_eq!(unit(&v["units"], "my-scope/acme-money")["version"], "1.3.0-rc.1", "{v}");
    // its first tag: the release it's a candidate for, written back
    let out = h.bit("tag -m first");
    assert!(out.contains("1.3.0") && !out.contains("0.0.1"), "{out}");
    let money = h.read("py/money/pyproject.toml");
    assert!(money.contains("version = \"1.3.0\" # the release"), "{money}");
}

#[test]
#[cfg(unix)]
fn a_python_api_read_past_its_time_limit_is_not_compared_as_an_empty_one() {
    use std::os::unix::fs::PermissionsExt;
    if !has_python() {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let h = mixed_workspace();
    // the workspace's interpreter hangs reading the edited API (`-I -B <reader> <dir> <entry>`), reads the one before
    // as it is, and runs anything else
    h.write(".venv/bin/python", "#!/bin/sh\ncase \"$*\" in *api-python.py*) grep -q 'def parse' \"$4/$5\" && exec sleep 30;; esac\nexec python3 \"$@\"\n");
    std::fs::set_permissions(h.path(".venv/bin/python"), std::fs::Permissions::from_mode(0o755)).unwrap();
    h.write("py/money/src/acme_money/__init__.py", "def parse(s: str) -> int:\n    return int(s)\n");
    let out = h.run_with("api --diff --syntax --base HEAD", &[("BITX_PYTHON_API_TIMEOUT", "1")]).out;
    // said, and nothing read as removed (an empty API compared would remove `fmt`)
    assert!(out.contains("my-scope/acme-money") && out.contains("its API wasn't read: reading it took over 1s"), "{out}");
    assert!(!out.contains("removed") && !out.contains("breaking"), "{out}");
    // impact (what ci pr reports) likewise
    let out = h.run_with("impact --base HEAD --offline", &[("BITX_PYTHON_API_TIMEOUT", "1")]).out;
    assert!(out.contains("API not compared - its API wasn't read: reading it took over 1s"), "{out}");
    assert!(!out.contains("removed") && !out.contains("breaking"), "{out}");
}

#[test]
#[cfg(unix)]
fn a_first_tag_whose_api_read_timed_out_is_not_compared_with_its_release() {
    use std::os::unix::fs::PermissionsExt;
    if !has_python() {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let h = mixed_workspace();
    // the release its manifest version names, marked by a git tag
    git(&h, &["tag", "acme-money@1.2.0"]);
    h.write(".venv/bin/python", "#!/bin/sh\ncase \"$*\" in *api-python.py*) grep -q 'def parse' \"$4/$5\" && exec sleep 30;; esac\nexec python3 \"$@\"\n");
    std::fs::set_permissions(h.path(".venv/bin/python"), std::fs::Permissions::from_mode(0o755)).unwrap();
    h.write("py/money/src/acme_money/__init__.py", "def parse(s: str) -> int:\n    return int(s)\n");
    let out = h.run_with("tag my-scope/acme-money -m first", &[("BITX_PYTHON_API_TIMEOUT", "1")]).out;
    // not "no API change": said, and `fmt` not read as removed (a major)
    assert!(out.contains("comparing with its release failed") && out.contains("its API wasn't read: reading it took over 1s"), "{out}");
    assert!(out.contains("1.2.0 → 1.2.1") && !out.contains("2.0.0"), "{out}");
}

#[test]
fn a_python_projects_generated_files_are_not_its_files() {
    let h = mixed_workspace();
    // what an editable install and running it leave behind, with no .gitignore to say so
    h.write("py/billing/billing.egg-info/PKG-INFO", "Name: billing\n");
    h.write("py/billing/billing/__pycache__/__init__.cpython-313.pyc", "bytecode");
    h.write("py/billing/.pytest_cache/v/cache/nodeids", "[]");
    h.write("py/billing/dist/billing-0.1.0-py3-none-any.whl", "wheel");
    h.bit("tag -m first");
    assert_eq!(files(&h, "my-scope/billing"), vec!["billing/__init__.py".to_string(), "pyproject.toml".to_string()]);
}

#[test]
fn compile_fails_only_the_python_project_with_a_syntax_error() {
    if !has_python() {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let h = mixed_workspace();
    h.write("py/money/src/acme_money/__init__.py", "def fmt(amount: int) -> str\n    return 1\n");
    // (the Python projects only: the crate needs Rust, the npm package its env)
    let out = h.run("compile my-scope/acme-money my-scope/billing");
    let text = out.out;
    assert!(!out.ok && text.contains("my-scope/acme-money") && !text.contains("my-scope/billing"), "{text}");
    // bytecode never goes into the sources
    assert!(!h.path("py/billing/billing/__pycache__").exists());
    h.write("py/money/src/acme_money/__init__.py", "def fmt(amount: int) -> str:\n    return f\"${amount}\"\n");
    let out = h.run("compile my-scope/acme-money my-scope/billing");
    assert!(out.ok && out.out.contains("python -m compileall") && !out.out.contains("failed"), "{}", out.out);
}

/// An npm package and a Maven build: the parent `shop` (not a component), the library `money` 0.3.1 and the
/// service `billing` (Spring Boot, version inherited from the parent) pinning money at 0.3.1. Committed.
fn maven_workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    enable_languages(&h);
    h.write("package.json", r#"{ "name": "mono", "private": true, "workspaces": ["packages/*"] }"#);
    h.write("packages/ui/package.json", r#"{ "name": "ui", "version": "1.0.0", "main": "src/index.ts" }"#);
    h.write("packages/ui/src/index.ts", "export const ui = 1;\n");
    h.write("pom.xml", "<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n  <modelVersion>4.0.0</modelVersion>\n  <groupId>com.acme</groupId>\n  <artifactId>shop</artifactId>\n  <version>1.0.0</version>\n  <packaging>pom</packaging>\n  <modules>\n    <module>libs/money</module>\n    <module>services/billing</module>\n  </modules>\n</project>\n");
    let parent = "<parent><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version><relativePath>../../pom.xml</relativePath></parent>";
    h.write("libs/money/pom.xml", &format!("<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n  <modelVersion>4.0.0</modelVersion>\n  {parent}\n  <artifactId>money</artifactId>\n  <version>0.3.1</version> <!-- the release -->\n</project>\n"));
    h.write("libs/money/src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money {\n    public static String fmt(int amount) { return \"$\" + amount; }\n}\n");
    h.write("services/billing/pom.xml", &format!("<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n  <modelVersion>4.0.0</modelVersion>\n  {parent}\n  <artifactId>billing</artifactId>\n  <dependencies>\n    <dependency><groupId>com.acme</groupId><artifactId>money</artifactId><version>0.3.1</version></dependency>\n    <dependency><groupId>org.springframework.boot</groupId><artifactId>spring-boot-starter-web</artifactId></dependency>\n  </dependencies>\n</project>\n"));
    h.write("services/billing/src/main/java/com/acme/billing/Billing.java", "package com.acme.billing;\n\npublic class Billing {\n    public static void main(String[] args) { System.out.println(com.acme.money.Money.fmt(3)); }\n}\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h
}

#[test]
fn maven_modules_are_units_and_their_parent_is_the_workspace() {
    let h = maven_workspace();
    let v = h.status();
    let units = &v["units"];
    assert_eq!(units.as_array().unwrap().len(), 3, "{v}");
    let money = unit(units, "my-scope/money");
    assert_eq!((money["kind"].as_str(), money["manifestType"].as_str(), money["version"].as_str()), (Some("library"), Some("module"), Some("0.3.1")), "{money}");
    // its version is its parent's
    let billing = unit(units, "my-scope/billing");
    assert_eq!((billing["kind"].as_str(), billing["kindReason"].as_str(), billing["version"].as_str()), (Some("service"), Some("depends on spring-boot-starter-web"), Some("1.0.0")), "{billing}");
    assert!(!units.to_string().contains("shop"), "{units}");
    // billing's <dependency> on money's artifactId
    assert_eq!(money["dependents"], 1, "{money}");
}

#[test]
fn a_tag_writes_pom_versions_and_the_pins_on_them_follow() {
    let h = maven_workspace();
    h.bit("tag -m first");
    let money = h.read("libs/money/pom.xml");
    assert!(money.contains("<version>0.3.2</version> <!-- the release -->"), "{money}");
    let billing = h.read("services/billing/pom.xml");
    assert!(billing.contains("<artifactId>money</artifactId><version>0.3.2</version>"), "{billing}");
    // billing's version is the parent's, the root component's - versioned from its pom: moved together (a lockstep
    // build), the parent's version and billing's <parent> version written
    assert!(billing.contains("<version>1.0.1</version><relativePath>") && h.read("pom.xml").contains("<version>1.0.1</version>"), "{billing}");
    git(&h, &["commit", "-qam", "tagged"]);
    // a public method removed: breaking, read from the sources (below 1.0, a minor)
    h.write("libs/money/src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money {\n    public static String format(int amount) { return \"$\" + amount; }\n}\n");
    let out = h.bit("tag -m rename");
    assert!(out.contains("my-scope/money  0.3.2 → 0.4.0") && out.contains("removed"), "{out}");
}

#[test]
fn a_java_modules_build_output_is_not_its_files() {
    let h = maven_workspace();
    h.write("libs/money/target/classes/com/acme/money/Money.class", "bytecode");
    h.write("libs/money/target/money-0.3.1.jar", "jar");
    // (a package named build under the sources is the module's own)
    h.write("libs/money/src/main/java/com/acme/money/build/Builder.java", "package com.acme.money.build;\n\npublic class Builder {}\n");
    h.bit("tag -m first");
    assert_eq!(
        files(&h, "my-scope/money"),
        vec!["pom.xml".to_string(), "src/main/java/com/acme/money/Money.java".to_string(), "src/main/java/com/acme/money/build/Builder.java".to_string()]
    );
}

#[test]
fn gradle_includes_are_units() {
    let h = Helper::new();
    h.remove(".bitmap");
    enable_languages(&h);
    h.write("settings.gradle.kts", "rootProject.name = \"shop\"\ninclude(\":libs:money\", \"app\")\n");
    h.write("build.gradle.kts", "allprojects { group = \"com.acme\" }\n");
    h.write("libs/money/build.gradle.kts", "plugins { `java-library` }\nversion = \"0.3.1\"\n");
    h.write("libs/money/src/main/kotlin/Money.kt", "fun fmt(amount: Int) = \"$$amount\"\n");
    h.write("app/build.gradle.kts", "plugins {\n    id(\"application\")\n}\nversion = \"2.0.0\"\ndependencies { implementation(project(\":libs:money\")) }\n");
    h.write("app/src/main/kotlin/Main.kt", "fun main() { println(fmt(3)) }\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    let v = h.status();
    let units = &v["units"];
    assert_eq!(units.as_array().unwrap().len(), 2, "{v}");
    assert_eq!(unit(units, "my-scope/libs/money")["version"], "0.3.1");
    // app's implementation(project(":libs:money"))
    assert_eq!(unit(units, "my-scope/libs/money")["dependents"], 1, "{units}");
    let app = unit(units, "my-scope/app");
    assert_eq!((app["kind"].as_str(), app["kindReason"].as_str()), (Some("app"), Some("applies the application plugin")), "{app}");
    h.bit("tag -m first");
    assert!(h.read("libs/money/build.gradle.kts").contains("version = \"0.3.2\""));
    git(&h, &["commit", "-qam", "tagged"]);
    // a change to money: app, depending on it, is tagged with it
    h.write("libs/money/src/main/kotlin/Money.kt", "fun fmt(amount: Int) = \"USD $amount\"\n");
    let out = h.bit("tag -m usd");
    assert!(out.contains("my-scope/libs/money  0.3.2 → 0.3.3") && out.contains("my-scope/app  2.0.1 → 2.0.2"), "{out}");
    git(&h, &["commit", "-qam", "usd"]);
    // a public Kotlin function removed: breaking, read from the sources (below 1.0, a minor)
    h.write("libs/money/src/main/kotlin/Money.kt", "fun format(amount: Int) = \"USD $amount\"\n");
    let out = h.bit("tag -m rename");
    assert!(out.contains("my-scope/libs/money  0.3.3 → 0.4.0") && out.contains("`fmt` export removed") && !out.contains("TypeScript"), "{out}");
}

#[test]
fn an_existing_workspace_takes_no_python_or_java_components_until_it_enables_them() {
    // a manifest-mode workspace made before these languages: its workspace.jsonc has no languages setting
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", r#"{ "name": "mono", "private": true, "workspaces": ["packages/*"] }"#);
    h.write("packages/ui/package.json", r#"{ "name": "ui", "version": "1.0.0", "main": "src/index.ts" }"#);
    h.write("packages/ui/src/index.ts", "export const ui = 1;\n");
    h.write("pyproject.toml", "[tool.uv.workspace]\nmembers = [\"py/*\"]\n");
    h.write("py/money/pyproject.toml", "[project]\nname = \"acme-money\"\nversion = \"1.2.0\"\n");
    h.write("py/money/acme_money/__init__.py", "def fmt(a):\n    return a\n");
    h.write("settings.gradle.kts", "include(\"app\")\n");
    h.write("app/build.gradle.kts", "version = \"2.0.0\"\n");
    let v = h.status();
    let ids: Vec<&str> = v["units"].as_array().unwrap().iter().filter_map(|u| u["id"].as_str()).collect();
    assert_eq!(ids, vec!["my-scope/ui"], "{v}");
    // enabled: they're components
    enable_languages(&h);
    let v = h.status();
    assert_eq!(v["units"].as_array().unwrap().len(), 3, "{v}");
}

#[test]
fn init_enables_python_and_java_in_a_new_workspace() {
    let dir = std::env::temp_dir().join(format!("bitx-e2e-init-langs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("py/money/acme_money")).unwrap();
    std::fs::write(dir.join("pyproject.toml"), "[tool.uv.workspace]\nmembers = [\"py/*\"]\n").unwrap();
    std::fs::write(dir.join("py/money/pyproject.toml"), "[project]\nname = \"acme-money\"\nversion = \"1.2.0\"\n").unwrap();
    std::fs::write(dir.join("py/money/acme_money/__init__.py"), "").unwrap();
    let out = Command::new(common::bin()).args(["init", "--default-scope", "acme.shop"]).current_dir(&dir).env("HOME", dir.join("home")).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && text.contains("acme.shop/acme-money"), "{text}");
    let ws = std::fs::read_to_string(dir.join("workspace.jsonc")).unwrap();
    assert!(ws.contains("\"languages\": [") && ws.contains("\"python\"") && ws.contains("\"java\""), "{ws}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_import_of_a_workspace_component_the_manifest_doesnt_declare_is_an_issue() {
    let h = mixed_workspace();
    // reports imports acme_money and billing, requiring neither
    h.write("py/reports/pyproject.toml", "[project]\nname = \"reports\"\nversion = \"0.1.0\"\n");
    h.write("py/reports/reports/__init__.py", "import billing\nfrom acme_money import fmt\n");
    // (an example in a docstring isn't an import)
    h.write("py/reports/reports/doc.py", "\"\"\"Usage:\n\nfrom acme_money import fmt\n\"\"\"\n");
    let v = h.status();
    let reports = v["componentsWithIssues"].as_array().unwrap().iter().find(|c| c["id"].as_str().is_some_and(|i| i.ends_with("/reports"))).unwrap_or_else(|| panic!("no issue for reports: {v}"));
    let text = reports.to_string();
    assert!(text.contains("UndeclaredDependencies") && text.contains("reports/__init__.py -> acme_money (my-scope/acme-money)") && text.contains("-> billing") && !text.contains("doc.py"), "{text}");
    // billing declares it: no issue
    assert!(!v["componentsWithIssues"].as_array().unwrap().iter().any(|c| c["id"] == "my-scope/billing"), "{v}");
    // it blocks a tag, like a missing npm package
    let out = h.fails("tag -m reports");
    assert!(out.contains("UndeclaredDependencies"), "{out}");
    // declared: fine - and so is acme_money through billing, which requires it (installed wherever reports is)
    h.write("py/reports/pyproject.toml", "[project]\nname = \"reports\"\nversion = \"0.1.0\"\ndependencies = [\"billing\"]\n");
    assert!(!h.status()["componentsWithIssues"].to_string().contains("/reports"));
}

#[test]
fn a_java_import_of_an_undeclared_workspace_module_is_an_issue() {
    let h = Helper::new();
    h.remove(".bitmap");
    enable_languages(&h);
    h.write("settings.gradle.kts", "include(\":libs:money\", \"app\")\n");
    h.write("libs/money/build.gradle.kts", "plugins { `java-library` }\nversion = \"0.3.1\"\n");
    h.write("libs/money/src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money { public static String fmt(int a) { return \"$\" + a; } }\n");
    h.write("app/build.gradle.kts", "plugins { id(\"application\") }\nversion = \"2.0.0\"\n");
    h.write("app/src/main/java/com/acme/app/Main.java", "package com.acme.app;\n\nimport com.acme.money.Money;\n\npublic class Main { public static void main(String[] a) { System.out.println(Money.fmt(3)); } }\n");
    let v = h.status();
    let text = v["componentsWithIssues"].to_string();
    assert!(text.contains("src/main/java/com/acme/app/Main.java -> com.acme.money.Money (my-scope/libs/money)"), "{v}");
    h.write("app/build.gradle.kts", "plugins { id(\"application\") }\nversion = \"2.0.0\"\ndependencies { implementation(project(\":libs:money\")) }\n");
    assert!(!h.status()["componentsWithIssues"].to_string().contains("UndeclaredDependencies"));
}

/// rustup's and cargo's homes as the developer has them (the helper gives bitx a scratch HOME)
fn rust_env() -> Option<Vec<(&'static str, String)>> {
    let home = std::env::var("HOME").ok()?;
    let rustup = std::env::var("RUSTUP_HOME").unwrap_or_else(|_| format!("{home}/.rustup"));
    let cargo = std::env::var("CARGO_HOME").unwrap_or_else(|_| format!("{home}/.cargo"));
    Command::new("cargo").arg("--version").env("RUSTUP_HOME", &rustup).env("CARGO_HOME", &cargo).output().ok().filter(|o| o.status.success())?;
    Some(vec![("RUSTUP_HOME", rustup), ("CARGO_HOME", cargo)])
}

#[test]
fn bitx_test_runs_a_crates_tests_with_cargo() {
    let Some(env) = rust_env() else {
        eprintln!("skipped: no Rust toolchain on this machine");
        return;
    };
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    h.write("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.3.1\"\nedition = \"2021\"\n");
    h.write("crates/core/src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() { assert_eq!(super::add(1, 2), 3); }\n}\n");
    // a crate without tests isn't run
    h.write("crates/cli/Cargo.toml", "[package]\nname = \"cli\"\nversion = \"1.0.0\"\nedition = \"2021\"\n");
    h.write("crates/cli/src/main.rs", "fn main() {}\n");
    let out = h.run_with("test -u", &env);
    assert!(out.ok && out.out.contains("cargo test") && out.out.contains("1 Rust crate"), "{}", out.out);
    h.write("crates/core/src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a - b }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() { assert_eq!(super::add(1, 2), 3); }\n}\n");
    let out = h.run_with("test -u", &env);
    assert!(!out.ok && out.out.contains("cargo test"), "{}", out.out);
}

/// `ci verify`'s build pipeline tests the JS components (its tester task); a crate's tests, which its build doesn't
/// run, still run after the build - and fail the verify.
#[test]
fn ci_verify_runs_a_crates_tests_after_the_build() {
    let Some(env) = rust_env() else {
        eprintln!("skipped: no Rust toolchain on this machine");
        return;
    };
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    h.write("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.3.1\"\nedition = \"2021\"\n");
    h.write("crates/core/src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() { assert_eq!(super::add(1, 2), 3); }\n}\n");
    let out = h.run_with("ci verify", &env);
    assert!(out.ok && out.out.contains("cargo test") && out.out.contains("1 Rust crate"), "{}", out.out);
    h.write("crates/core/src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a - b }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() { assert_eq!(super::add(1, 2), 3); }\n}\n");
    let out = h.run_with("ci verify", &env);
    assert!(!out.ok && out.out.contains("cargo test"), "{}", out.out);
}

#[test]
fn an_npm_package_with_native_rust_code_stays_an_npm_package() {
    // napi-rs's layout: an npm package whose native code is a crate in the same folder, in both workspaces
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", r#"{ "name": "mono", "private": true, "workspaces": ["packages/*"] }"#);
    h.write("Cargo.toml", "[workspace]\nmembers = [\"packages/*\", \"crates/*\"]\nresolver = \"2\"\n");
    h.write("packages/native/package.json", r#"{ "name": "native", "version": "1.0.0", "main": "index.js" }"#);
    h.write("packages/native/index.js", "module.exports = require('./native.node');\n");
    h.write("packages/native/Cargo.toml", "[package]\nname = \"native\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[lib]\ncrate-type = [\"cdylib\"]\n");
    h.write("packages/native/src/lib.rs", "#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {}\n}\n");
    // a plain crate next to it stays a crate
    h.write("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.3.1\"\nedition = \"2021\"\n");
    h.write("crates/core/src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    let v = h.status();
    assert_eq!(unit(&v["units"], "my-scope/native")["manifestType"], "package", "{v}");
    assert_eq!(unit(&v["units"], "my-scope/core")["manifestType"], "crate", "{v}");
    // its tests are its env's, not cargo's
    let out = h.run("test -u my-scope/native");
    assert!(!out.out.contains("cargo test"), "{}", out.out);
}

/// The JSON a `bitx <line>` prints (after any leading text).
fn json_out(h: &Helper, line: &str) -> Value {
    let out = h.bit(line);
    serde_json::from_str(&out[out.find(['[', '{']).unwrap_or(0)..]).unwrap_or_else(|e| panic!("bitx {line}: {e}\n{out}"))
}

/// A component's head Version, and the dependency graph it references (Null without one).
fn head_graph(h: &Helper, id: &str) -> (Value, Value) {
    let head = json_out(h, &format!("cat-component {id}"))["head"].as_str().unwrap().to_string();
    let v = json_out(h, &format!("cat-object {head}"));
    let graph = v["dependenciesGraphRef"].as_str().map(|r| json_out(h, &format!("cat-object {r}"))).unwrap_or(Value::Null);
    (v, graph)
}

#[test]
fn a_tag_records_each_crates_dependency_graph_from_cargo_lock() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    h.write("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.3.1\"\nedition = \"2021\"\n");
    h.write("crates/core/src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    h.write("crates/cli/Cargo.toml", "[package]\nname = \"cli\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\ncore = { path = \"../core\" }\nitoa = \"1\"\n\n[dev-dependencies]\nryu = \"1\"\n");
    h.write("crates/cli/src/main.rs", "fn main() {}\n");
    h.write("Cargo.lock", "version = 4\n\n[[package]]\nname = \"cli\"\nversion = \"1.0.0\"\ndependencies = [\n \"core\",\n \"itoa\",\n \"ryu\",\n]\n\n[[package]]\nname = \"core\"\nversion = \"0.3.1\"\n\n[[package]]\nname = \"itoa\"\nversion = \"1.0.19\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"3bd1574e617a9a6c1f8f8181bd7e841e1f20e4277607ef28945765188d6284d4\"\n\n[[package]]\nname = \"ryu\"\nversion = \"1.0.23\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"9774ba4a74de5f7b1c1451ed6cd5285a32eddb5cccb8cc655a4e50009e06477f\"\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h.bit("tag -m first");
    let (_, g) = head_graph(&h, "my-scope/cli");
    assert_eq!(g["schemaVersion"], "bitx/1", "{g}");
    // its own node without its version; core at the version this tag gave it
    assert_eq!(g["root"], "pkg:cargo/cli", "{g}");
    assert_eq!(g["packages"]["pkg:cargo/cli"]["component"], "my-scope/cli", "{g}");
    assert_eq!(
        g["packages"]["pkg:cargo/cli"]["dependencies"],
        serde_json::json!([{ "id": "pkg:cargo/core@0.3.2" }, { "id": "pkg:cargo/itoa@1.0.19" }, { "id": "pkg:cargo/ryu@1.0.23", "kind": "dev" }]),
        "{g}"
    );
    assert_eq!(g["packages"]["pkg:cargo/core@0.3.2"]["component"], "my-scope/core@0.3.2", "{g}");
    assert_eq!(g["packages"]["pkg:cargo/itoa@1.0.19"]["hashes"], serde_json::json!(["sha256:3bd1574e617a9a6c1f8f8181bd7e841e1f20e4277607ef28945765188d6284d4"]), "{g}");
    // the Cargo.toml it builds with outside the workspace: its own version left to the Version, its path dependency
    // pinned to the version this tag gave it
    let manifest = g["manifests"]["Cargo.toml"].as_str().unwrap_or_default();
    assert!(manifest.contains("name = \"cli\"") && !manifest.contains("1.0.0") && manifest.contains("\"=0.3.2\""), "{manifest}");
    // a change that leaves its dependencies alone: the next version shares the graph object
    let (v1, _) = head_graph(&h, "my-scope/cli");
    git(&h, &["commit", "-qam", "tagged"]);
    h.write("crates/cli/src/main.rs", "fn main() { println!(\"hi\"); }\n");
    h.bit("tag -m hi");
    let (v2, _) = head_graph(&h, "my-scope/cli");
    assert_ne!(v1["log"], v2["log"], "a new version");
    assert_eq!(v1["dependenciesGraphRef"], v2["dependenciesGraphRef"]);
}

#[test]
fn a_tag_records_each_python_projects_graph_from_uv_lock_and_js_keeps_its_own() {
    let h = mixed_workspace();
    h.write("uv.lock", "version = 1\nrequires-python = \">=3.11\"\n\n[[package]]\nname = \"acme-money\"\nversion = \"1.2.0\"\nsource = { editable = \"py/money\" }\n\n[[package]]\nname = \"billing\"\nversion = \"0.1.0\"\nsource = { editable = \"py/billing\" }\ndependencies = [\n    { name = \"acme-money\" },\n    { name = \"fastapi\" },\n    { name = \"uvloop\", marker = \"sys_platform != 'win32'\" },\n]\n\n[[package]]\nname = \"fastapi\"\nversion = \"0.115.6\"\nsource = { registry = \"https://pypi.org/simple\" }\nsdist = { url = \"https://x/fastapi.tar.gz\", hash = \"sha256:aaaa\", size = 1 }\nwheels = [{ url = \"https://x/fastapi.whl\", hash = \"sha256:bbbb\", size = 1 }]\n\n[[package]]\nname = \"uvloop\"\nversion = \"0.21.0\"\nsource = { registry = \"https://pypi.org/simple\" }\nwheels = [{ url = \"https://x/uvloop.whl\", hash = \"sha256:cccc\", size = 1 }]\n");
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "lock"]);
    h.bit("tag -m first");
    let (_, g) = head_graph(&h, "my-scope/billing");
    assert_eq!((g["schemaVersion"].as_str(), g["root"].as_str()), (Some("bitx/1"), Some("pkg:pypi/billing")), "{g}");
    assert_eq!(
        g["packages"]["pkg:pypi/billing"]["dependencies"],
        serde_json::json!([{ "id": "pkg:pypi/acme-money@1.2.1" }, { "id": "pkg:pypi/fastapi@0.115.6" }, { "id": "pkg:pypi/uvloop@0.21.0", "markers": "sys_platform != 'win32'" }]),
        "{g}"
    );
    assert_eq!(g["packages"]["pkg:pypi/fastapi@0.115.6"]["hashes"], serde_json::json!(["sha256:aaaa", "sha256:bbbb"]), "{g}");
    // the npm package: no bitx graph (its own, npm's, when install resolved it)
    let (_, ui) = head_graph(&h, "my-scope/ui");
    assert_ne!(ui["schemaVersion"], "bitx/1", "{ui}");
}

fn issues_of(v: &Value, id: &str) -> String {
    v["componentsWithIssues"].as_array().unwrap().iter().find(|c| c["id"] == id).map(|c| c["issues"].to_string()).unwrap_or_default()
}

#[test]
fn gradle_projects_follow_the_settings_and_test_only_cycles_are_allowed() {
    let h = Helper::new();
    h.remove(".bitmap");
    enable_languages(&h);
    // `core` has no build file of its own (the root configures it, Kafka-style); `old` is renamed `legacy`; the
    // Android project is included only when an SDK is around
    h.write(
        "settings.gradle",
        "include 'core',\n    'app',\n    'old'\nproject(':old').name = 'legacy'\nif (System.getenv('ANDROID_HOME') != null) {\n  include 'android'\n}\n",
    );
    h.write("build.gradle", "project(':core') {\n  apply plugin: 'java-library'\n  dependencies {\n    testImplementation project(':app')\n  }\n}\n");
    h.write("core/src/main/java/com/acme/core/Core.java", "package com.acme.core;\n\npublic class Core {}\n");
    h.write("app/build.gradle.kts", "plugins { `java-library` }\ndependencies {\n  implementation(project(\":core\"))\n  implementation(projects.legacy)\n}\ntasks.jar { from(project(\":old\").layout.buildDirectory) }\n");
    h.write("app/src/main/java/com/acme/app/App.java", "package com.acme.app;\n\nimport com.acme.core.Core;\n\npublic class App {}\n");
    h.write("old/build.gradle.kts", "plugins { `java-library` }\n");
    h.write("android/build.gradle.kts", "plugins { `java-library` }\n");
    let v = h.status();
    let mut ids: Vec<&str> = v["units"].as_array().unwrap().iter().filter_map(|u| u["id"].as_str()).collect();
    ids.sort();
    assert_eq!(ids, vec!["my-scope/app", "my-scope/core", "my-scope/legacy"], "{v}");
    assert_eq!(unit(&v["units"], "my-scope/core")["dependents"], 1, "{v}");
    assert_eq!(unit(&v["units"], "my-scope/legacy")["dependents"], 1, "{v}");
    // core's tests use app, app uses core: Gradle builds that
    assert!(!v["componentsWithIssues"].to_string().contains("CircularDependencies"), "{v}");
}

/// A module taking its parent's version: a tag can't write its own, so status shows the version it was tagged at,
/// not the parent's.
#[test]
fn a_module_taking_its_parents_version_shows_its_tag() {
    let h = maven_workspace();
    h.bit("tag --skip-build --ignore-issues \"*\" -m first");
    let lock = h.read("bit.lock");
    let lock: Value = serde_json::from_str(&lock[lock.find('{').unwrap()..]).unwrap();
    let tagged = lock["components"]["services/billing"]["version"].as_str().unwrap_or_default().to_string();
    assert_ne!(tagged, "1.0.0", "billing was tagged");
    let v = h.status();
    assert_eq!(unit(&v["units"], "my-scope/billing")["version"].as_str(), Some(tagged.as_str()), "{v}");
    // (the parent - the root component, versioned from its pom - moved with it: a lockstep build)
    assert!(h.read("pom.xml").contains(&format!("<version>{tagged}</version>")), "the parent moves with it");
}

#[test]
fn a_java_class_resolves_to_its_own_module_when_a_package_is_split() {
    let h = maven_workspace();
    // both modules have classes in com.acme.shared: money's import of its own class (and of a generated one no
    // module has) is fine, of billing's isn't
    h.write("libs/money/src/main/java/com/acme/shared/Rate.java", "package com.acme.shared;\n\npublic class Rate {}\n");
    h.write("services/billing/src/main/java/com/acme/shared/Invoice.java", "package com.acme.shared;\n\npublic class Invoice {}\n");
    h.write("libs/money/src/main/java/com/acme/money/Fx.java", "package com.acme.money;\n\nimport com.acme.shared.Rate;\nimport com.acme.shared.Generated;\n\npublic class Fx {}\n");
    let v = h.status();
    assert!(!issues_of(&v, "my-scope/money").contains("UndeclaredDependencies"), "{v}");
    h.write("libs/money/src/main/java/com/acme/money/Fx.java", "package com.acme.money;\n\nimport com.acme.shared.Invoice;\n\npublic class Fx {}\n");
    let v = h.status();
    assert!(issues_of(&v, "my-scope/money").contains("com.acme.shared.Invoice (my-scope/billing)"), "{v}");
}

#[test]
fn a_maven_plugins_dependencies_are_not_the_modules() {
    let h = maven_workspace();
    let pom = h.read("libs/money/pom.xml");
    // a plugin depending on billing (and a configuration naming it) doesn't make money depend on it
    let plugin = "<build><plugins><plugin><artifactId>japicmp-maven-plugin</artifactId><configuration><oldVersion><dependency><groupId>com.acme</groupId><artifactId>billing</artifactId></dependency></oldVersion></configuration><dependencies><dependency><groupId>com.acme</groupId><artifactId>billing</artifactId><version>0.1.0</version></dependency></dependencies></plugin></plugins></build>";
    h.write("libs/money/pom.xml", &pom.replacen("</project>", &format!("{plugin}\n</project>"), 1));
    let v = h.status();
    assert!(!v["componentsWithIssues"].to_string().contains("CircularDependencies"), "{v}");
    assert_eq!(unit(&v["units"], "my-scope/billing")["dependents"], 0, "{v}");
}

#[test]
fn crates_patched_to_their_paths_and_dev_cycles() {
    let h = Helper::new();
    h.remove(".bitmap");
    // tokio-style: macros is a dependency by version, patched to its path; core's dev-dependency on app is a cycle
    // Cargo allows
    h.write("Cargo.toml", "[workspace]\nmembers = [\"core\", \"macros\", \"app\"]\n\n[patch.crates-io]\nmacros = { path = \"macros\" }\n");
    h.write("macros/Cargo.toml", "[package]\nname = \"macros\"\nversion = \"0.1.0\"\n");
    h.write("macros/src/lib.rs", "pub fn m() {}\n");
    h.write("core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.1.0\"\n\n[dependencies]\nmacros = \"0.1\"\n\n[dev-dependencies]\napp = { path = \"../app\" }\n");
    h.write("core/src/lib.rs", "pub fn c() {}\n");
    h.write("app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\ncore = { path = \"../core\" }\n");
    h.write("app/src/lib.rs", "pub fn a() {}\n");
    let v = h.status();
    assert_eq!(unit(&v["units"], "my-scope/macros")["dependents"], 1, "{v}");
    assert!(!v["componentsWithIssues"].to_string().contains("CircularDependencies"), "{v}");
}

#[test]
fn a_root_project_and_a_member_named_alike_keep_their_own_ids() {
    let h = Helper::new();
    h.remove(".bitmap");
    enable_languages(&h);
    // Ruff-style: a maturin project at the root (its code under python/), a crate of the same name, a virtual Cargo
    // workspace (and no root package.json)
    if h.path("package.json").exists() {
        h.remove("package.json");
    }
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
    h.write("crates/ruff/Cargo.toml", "[package]\nname = \"ruff\"\nversion = \"0.1.0\"\n");
    h.write("crates/ruff/src/main.rs", "fn main() {}\n");
    h.write("pyproject.toml", "[project]\nname = \"ruff\"\nversion = \"0.1.0\"\n\n[tool.maturin]\npython-source = \"python\"\n");
    h.write("python/ruff/__init__.py", "");
    h.write("playground/package.json", r#"{ "name": "playground", "private": true }"#);
    h.write("playground/src/index.ts", "import { x } from 'vite';\n");
    let v = h.status();
    let root = unit(&v["units"], "my-scope/ruff");
    assert_eq!(root["manifestType"], "project", "{v}");
    assert_eq!(unit(&v["units"], "my-scope/crates/ruff")["manifestType"], "crate", "{v}");
    // its entry is where maturin keeps it, and a bundled npm project isn't its code
    assert!(issues_of(&v, "my-scope/ruff").is_empty(), "{v}");
}

#[test]
fn a_python_or_java_version_records_its_core_env_and_isnt_exported_yet() {
    let h = mixed_workspace();
    h.bit("tag -m first");
    // its own env, built into bitx - not node's, nor node's dev packages
    let (v, _) = head_graph(&h, "my-scope/acme-money");
    let envs = v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.envs/envs" || e["extensionId"]["name"] == "envs").map(|e| e.to_string()).unwrap_or_default();
    assert!(envs.contains("cocycles.envs/python"), "{v}");
    assert!(!v.to_string().contains("@types/jest") && !v.to_string().contains("teambit.harmony/node"), "{v}");
    // its workspace dependencies, from its manifest, at the versions this tag gives them
    let (b, _) = head_graph(&h, "my-scope/billing");
    let deps: Vec<String> = b["dependencies"].as_array().unwrap().iter().map(|d| format!("{}/{}@{}", d["id"]["scope"].as_str().unwrap_or(""), d["id"]["name"].as_str().unwrap_or(""), d["id"]["version"].as_str().unwrap_or(""))).collect();
    assert_eq!(deps, vec!["my-scope/acme-money@1.2.1".to_string()], "{b}");
    // its own package - the name users install it by - not an npm name made from its id
    let dr = |v: &Value| v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.dependencies/dependency-resolver").map(|e| e["data"].clone()).unwrap_or(Value::Null);
    assert_eq!(dr(&b)["packageName"], "billing", "{b}");
    assert_eq!(dr(&b)["package"], serde_json::json!({ "ecosystem": "pypi", "name": "billing" }), "{b}");
    // a new crate: the rust env, at its version - never a package to install (no npm name for the env) - its package
    // recorded too
    let (c, _) = head_graph(&h, "my-scope/core");
    let ext = c["extensions"].as_array().unwrap().iter().find(|e| e["extensionId"]["scope"] == "cocycles.envs").unwrap_or_else(|| panic!("{c}"));
    assert_eq!(ext["extensionId"]["name"], "rust", "{c}");
    assert!(!c.to_string().contains("@cocycles/envs") && !c.to_string().contains("teambit.harmony/node") && !c.to_string().contains("@types/jest"), "{c}");
    assert_eq!(dr(&c)["package"]["name"], "core", "{c}");
    assert_eq!(dr(&c)["package"]["ecosystem"], "cargo", "{c}");
    // not exported while their env isn't on its scope
    let out = h.fails("export");
    assert!(out.contains("their env isn't on its scope") && out.contains("my-scope/acme-money (cocycles.envs/python@"), "{out}");
}

#[test]
fn a_vendored_crate_is_a_component_whose_version_a_tag_leaves_alone() {
    let h = Helper::new();
    h.remove(".bitmap");
    // bitx's own layout: a crate of someone else's, vendored and used through the root's [patch]
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n\n[patch.crates-io]\nlayout = { path = \"vendor/layout\" }\n");
    h.write("vendor/layout/Cargo.toml", "[package]\nname = \"layout\"\nversion = \"0.1.3\"\nedition = \"2021\"\n");
    h.write("vendor/layout/src/lib.rs", "pub fn draw() {}\n");
    h.write("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\nlayout = \"0.1\"\n");
    h.write("crates/core/src/lib.rs", "pub fn go() { layout::draw() }\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    let v = h.status();
    assert_eq!(unit(&v["units"], "my-scope/layout")["dependents"], 1, "{v}");
    h.bit("tag -m first");
    // its Cargo.toml keeps upstream's version; the crate using it was bumped as usual
    assert!(h.read("vendor/layout/Cargo.toml").contains("version = \"0.1.3\""), "{}", h.read("vendor/layout/Cargo.toml"));
    assert!(h.read("crates/core/Cargo.toml").contains("version = \"1.0.1\""), "{}", h.read("crates/core/Cargo.toml"));
}

#[test]
fn a_crate_records_the_registries_its_manifest_publishes_to() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    h.write(".cargo/config.toml", "[registries.acme]\nindex = \"sparse+https://crates.acme.example/index/\"\n");
    h.write("crates/money/Cargo.toml", "[package]\nname = \"acme-money\"\nversion = \"1.0.0\"\nedition = \"2021\"\npublish = [\"acme\"]\n");
    h.write("crates/money/src/lib.rs", "pub fn fmt() {}\n");
    h.write("crates/tool/Cargo.toml", "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n");
    h.write("crates/tool/src/main.rs", "fn main() {}\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h.bit("tag -m first");
    let dr = |v: &Value| v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.dependencies/dependency-resolver").map(|e| e["data"]["package"].clone()).unwrap_or(Value::Null);
    let (m, _) = head_graph(&h, "my-scope/acme-money");
    assert_eq!(dr(&m), serde_json::json!({ "ecosystem": "cargo", "name": "acme-money", "registries": [{ "name": "acme", "url": "sparse+https://crates.acme.example/index/" }] }), "{m}");
    let (t, _) = head_graph(&h, "my-scope/tool");
    assert_eq!(dr(&t)["publish"], false, "{t}");
}

fn has_pytest() -> bool {
    common::python().args(["-c", "import pytest"]).output().is_ok_and(|o| o.status.success())
}

/// A single-project repository: the Python project is the workspace's root. Its files are its own (not bitx's
/// workspace.jsonc and bit.lock), and compile byte-compiles it like any other project.
#[test]
fn a_root_python_project_compiles_and_bitxs_own_files_dont_modify_it() {
    if !has_python() {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let h = Helper::new();
    h.remove(".bitmap");
    if h.path("package.json").exists() {
        h.remove("package.json");
    }
    h.write("pyproject.toml", "[project]\nname = \"acme-cli\"\nversion = \"1.0.0\"\n");
    h.write("src/acme_cli/__init__.py", "def main() -> int:\n    return 0\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    // (workspace.jsonc changed, bit.lock written: bitx's files, not the project's)
    enable_languages(&h);
    let v = h.status();
    let changed = Command::new("git").args(["status", "--porcelain"]).current_dir(&h.ws).output().unwrap();
    assert_eq!(unit(&v["units"], "my-scope/acme-cli")["modified"], false, "{v}\n{}", String::from_utf8_lossy(&changed.stdout));
    let out = h.run("compile");
    assert!(out.ok && out.out.contains("python -m compileall") && out.out.contains("compiled 1"), "{}", out.out);
    h.write("src/acme_cli/__init__.py", "def main() -> int\n    return 0\n");
    let out = h.run("compile");
    assert!(!out.ok && out.out.contains("my-scope/acme-cli"), "{}", out.out);
}

/// Each project's tests run from its own folder, as its own `pytest` runs them (what its code reads relative to it),
/// and a file in a folder named like a test file (`tests/test_apps/app.py`) isn't a test file.
#[test]
fn pytest_runs_each_project_from_its_own_folder() {
    if !has_python() || !has_pytest() {
        eprintln!("skipped: no Python with pytest on this machine");
        return;
    }
    let h = Helper::new();
    h.remove(".bitmap");
    if h.path("package.json").exists() {
        h.remove("package.json");
    }
    enable_languages(&h);
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"languages\": [\"python\", \"java\"],", "\"languages\": [\"python\", \"java\"],\n    \"components\": [\"services/*\"],", 1));
    h.write("pyproject.toml", "[project]\nname = \"acme-lib\"\nversion = \"1.0.0\"\n");
    h.write("src/acme_lib/__init__.py", "X = 1\n");
    h.write("tests/test_lib.py", "def test_lib():\n    assert True\n");
    // an app a test loads, in a folder named like a test file: pytest would fail to collect it
    h.write("tests/test_apps/app.py", "raise ImportError('not a test')\n");
    h.write("services/api/pyproject.toml", "[project]\nname = \"api\"\nversion = \"0.1.0\"\n");
    h.write("services/api/api/__init__.py", "");
    h.write("services/api/settings.txt", "ok\n");
    h.write("services/api/tests/test_api.py", "def test_reads_its_settings():\n    assert open('settings.txt').read() == 'ok\\n'\n");
    // a project whose test files collect no test (fixtures only): nothing failed
    h.write("services/tools/pyproject.toml", "[project]\nname = \"tools\"\nversion = \"0.1.0\"\n");
    h.write("services/tools/tools/__init__.py", "");
    h.write("services/tools/tests/test_fixtures.py", "import pytest\n\n\n@pytest.fixture\ndef token():\n    return 'x'\n");
    // pytest from the machine's Python (no install here)
    let out = h.run("test -u");
    assert!(out.ok, "{}", out.out);
    assert!(out.out.contains("3 Python projects") && out.out.contains("3 test files"), "{}", out.out);
}

/// A Maven build's root component (its root pom, shared by its modules) has nothing of its own to build: no env
/// pipeline, and no Bit runtime, for it.
#[test]
fn a_java_builds_root_component_builds_nothing() {
    let h = Helper::new();
    h.remove(".bitmap");
    if h.path("package.json").exists() {
        h.remove("package.json");
    }
    enable_languages(&h);
    h.write("pom.xml", "<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n  <modelVersion>4.0.0</modelVersion>\n  <groupId>com.acme</groupId>\n  <artifactId>shop</artifactId>\n  <version>1.0.0</version>\n  <packaging>pom</packaging>\n  <modules>\n    <module>money</module>\n  </modules>\n</project>\n");
    h.write("money/pom.xml", "<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n  <modelVersion>4.0.0</modelVersion>\n  <parent><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version></parent>\n  <artifactId>money</artifactId>\n</project>\n");
    h.write("money/src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money {}\n");
    let out = h.run("build my-scope/shop");
    assert!(out.ok && out.out.contains("nothing to build in shop"), "{}", out.out);
    assert!(!out.out.contains("build pipeline") && !out.out.contains("loading Bit"), "{}", out.out);
    // a tag with its build: the module built by Maven, the root by nothing - never Bit's runtime - and kept
    if std::process::Command::new("mvn").arg("-v").output().is_ok_and(|o| o.status.success()) {
        let out = h.run("tag --build -m first");
        assert!(out.ok, "{}", out.out);
        assert!(!out.out.contains("Bit's runtime") && !out.out.contains("loading Bit"), "{}", out.out);
        let lock = h.read("bit.lock");
        let lock: Value = serde_json::from_str(&lock[lock.find('{').unwrap()..]).unwrap();
        assert!(lock["components"]["."]["version"].as_str().is_some_and(|v| !v.is_empty()), "the root's version kept: {lock}");
    }
}

/// A component that only has an aggregator pom beside its own sources (a template, a TypeScript component with no
/// package.json) isn't a Java build's root: it builds through its env, as before.
#[test]
fn a_component_with_an_aggregator_pom_beside_its_sources_still_builds() {
    let h = Helper::new();
    h.write("comps/tmpl/index.ts", "export const a = 1;\n");
    h.write("comps/tmpl/pom.xml", "<project><modelVersion>4.0.0</modelVersion><groupId>a</groupId><artifactId>tmpl</artifactId><version>1.0.0</version><packaging>pom</packaging></project>\n");
    h.bit("add comps/tmpl");
    let out = h.run("build my-scope/tmpl");
    assert!(!out.out.contains("nothing to build in tmpl") && !out.out.contains("the Java build's root"), "{}", out.out);
}

/// A Gradle build's root that is only its settings (no root build file): the workspace-root component, which builds
/// nothing of its own.
#[test]
fn a_gradle_settings_only_root_builds_nothing() {
    let h = Helper::new();
    h.remove(".bitmap");
    if h.path("package.json").exists() {
        h.remove("package.json");
    }
    enable_languages(&h);
    h.write("settings.gradle.kts", "rootProject.name = \"shop\"\ninclude(\"money\")\n");
    h.write("money/build.gradle.kts", "plugins { `java-library` }\nversion = \"1.0.0\"\n");
    h.write("money/src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money {}\n");
    let v = h.status();
    assert!(v["units"].as_array().unwrap().iter().any(|u| u["id"] == "my-scope/money"), "{v}");
    let out = h.run("build my-scope/shop");
    assert!(out.ok && out.out.contains("nothing to build in shop"), "{}", out.out);
    assert!(!out.out.contains("build pipeline") && !out.out.contains("loading Bit"), "{}", out.out);
}

/// A web framework's layout: the root project's pytest configuration names its tests (`testpaths`); example apps
/// under it are projects of their own (not components: `examples` isn't searched), each with a conftest importing its
/// own package. `bitx test` runs what the project's own `pytest` runs - its testpaths, never an example's tests.
#[test]
fn bitx_test_runs_what_the_projects_own_pytest_runs() {
    if !has_python() {
        eprintln!("skipped: no Python on this machine");
        return;
    }
    let h = Helper::new();
    h.remove(".bitmap");
    if h.path("package.json").exists() {
        h.remove("package.json");
    }
    enable_languages(&h);
    h.write("pyproject.toml", "[project]\nname = \"webby\"\nversion = \"1.0.0\"\n\n[tool.pytest.ini_options]\ntestpaths = [\"tests\"]\n");
    h.write("src/webby/__init__.py", "def hello() -> str:\n    return 'hi'\n");
    h.write("tests/conftest.py", "import pytest\n");
    h.write("tests/test_app.py", "def test_app():\n    assert True\n");
    h.write("examples/js/pyproject.toml", "[project]\nname = \"js-example\"\nversion = \"0.1.0\"\n");
    h.write("examples/js/js_example/__init__.py", "");
    h.write("examples/js/tests/conftest.py", "import js_example\n");
    h.write("examples/js/tests/test_js.py", "def test_js():\n    assert True\n");
    h.write("docs/test_snippets.py", "def test_doc():\n    assert False\n");
    // pytest in the workspace's venv, as `bitx install` makes it
    let venv = common::python().args(["-m", "venv", ".venv"]).current_dir(&h.ws).output().unwrap();
    assert!(venv.status.success(), "{}", String::from_utf8_lossy(&venv.stderr));
    let pip = if cfg!(windows) { h.ws.join(".venv/Scripts/python.exe") } else { h.ws.join(".venv/bin/python") };
    let installed = Command::new(&pip).args(["-m", "pip", "install", "-q", "--disable-pip-version-check", "pytest"]).current_dir(&h.ws).output().unwrap();
    if !installed.status.success() {
        eprintln!("skipped: pytest couldn't be installed (offline?): {}", String::from_utf8_lossy(&installed.stderr));
        return;
    }
    let out = h.run("test -u");
    assert!(out.ok, "{}", out.out);
    assert!(out.out.contains("1 test file") && !out.out.contains("js_example") && !out.out.contains("test_snippets"), "{}", out.out);
    // the nested project's tests, said not to run with it
    assert!(out.out.contains("the tests in examples/js aren't run with it"), "{}", out.out);
    // a file given by path runs, outside testpaths or not (as pytest runs it)
    let out = h.run("test docs/test_snippets.py");
    assert!(!out.ok && out.out.contains("test_snippets") && !out.out.contains("not a recognized test file"), "{}", out.out);
}

/// A project requiring another Python than the machine's default (`requires-python`): its venv is made with one
/// that has it, found on PATH; none has it: the install says it failed, and what the project requires.
#[test]
fn install_makes_the_venv_with_the_python_the_project_requires() {
    let Some((other, default)) = common::other_python() else {
        eprintln!("skipped: only one Python on this machine");
        return;
    };
    let h = Helper::new();
    h.remove(".bitmap");
    if h.path("package.json").exists() {
        h.remove("package.json");
    }
    h.write("backend/pyproject.toml", &format!("[project]\nname = \"backend\"\nversion = \"0.1.0\"\nrequires-python = \"=={other}.*,<4.0\"\n"));
    h.write("backend/src/backend/__init__.py", "VERSION = 1\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    enable_languages(&h);
    let out = h.run("install");
    assert!(out.ok && out.out.contains("Python 1 project installed into .venv"), "{}", out.out);
    let cfg = h.read(".venv/pyvenv.cfg");
    let version = cfg.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| matches!(k.trim(), "version" | "version_info")).map(|(_, v)| v.trim().to_string()).unwrap_or_default();
    assert!(version.starts_with(&format!("{other}.")), "the venv is {version}, not {other} (default {default})\n{cfg}");
    // nothing on PATH has it (and no uv to fetch one): failed, and why
    if std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).any(|d| d.join("uv").is_file()) {
        return;
    }
    h.write("backend/pyproject.toml", "[project]\nname = \"backend\"\nversion = \"0.1.0\"\nrequires-python = \">=9.0\"\n");
    let out = h.run("install");
    assert!(!out.ok && out.out.contains("Python install failed for 1 project") && out.out.contains(">=9.0 (requires-python of backend)"), "{}", out.out);
    assert!(!out.out.contains("installed into .venv"), "{}", out.out);
}

#[test]
fn a_crate_not_in_cargo_lock_yet_records_its_graph() {
    let Some(env) = rust_env() else {
        eprintln!("skipped: no Rust toolchain on this machine");
        return;
    };
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    h.write("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.3.1\"\nedition = \"2021\"\n");
    h.write("crates/core/src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    // a crate created after the lock was (no cargo command since): the lock doesn't have it
    h.write("crates/cli/Cargo.toml", "[package]\nname = \"cli\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\ncore = { path = \"../core\" }\n");
    h.write("crates/cli/src/lib.rs", "pub fn three() -> i32 { core::add(1, 2) }\n");
    h.write("Cargo.lock", "version = 4\n\n[[package]]\nname = \"core\"\nversion = \"0.3.1\"\n");
    let out = h.run_with("tag --skip-build -m first", &env);
    assert!(out.ok, "{}", out.out);
    let (_, g) = head_graph(&h, "my-scope/cli");
    assert_eq!(g["root"], "pkg:cargo/cli", "{g}");
    assert!(g["manifests"]["Cargo.toml"].as_str().is_some_and(|m| m.contains("name = \"cli\"")), "{g}");
    assert!(h.read("Cargo.lock").contains("name = \"cli\""));
}

#[test]
fn a_soft_tag_never_touches_cargo_lock() {
    let Some(env) = rust_env() else {
        eprintln!("skipped: no Rust toolchain on this machine");
        return;
    };
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n");
    h.write("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.3.1\"\nedition = \"2021\"\n");
    h.write("crates/core/src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    h.write("crates/cli/Cargo.toml", "[package]\nname = \"cli\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\ncore = { path = \"../core\" }\n");
    h.write("crates/cli/src/lib.rs", "pub fn three() -> i32 { core::add(1, 2) }\n");
    let lock = "version = 4\n\n[[package]]\nname = \"core\"\nversion = \"0.3.1\"\n";
    h.write("Cargo.lock", lock);
    let out = h.run_with("tag --soft -m first", &env);
    assert!(out.ok, "{}", out.out);
    // (the versions a soft tag records may be written into it; cargo never ran on it: no new crate, no header)
    let after = h.read("Cargo.lock");
    assert!(!after.contains("name = \"cli\"") && !after.contains("@generated"), "{after}");
}

#[test]
fn a_patch_crate_cargo_keeps_unused_never_resolves_the_lock_again() {
    let Some(env) = rust_env() else {
        eprintln!("skipped: no Rust toolchain on this machine");
        return;
    };
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"patches/shim\"]\nresolver = \"2\"\n\n[patch.crates-io]\nshim = { path = \"patches/shim\" }\n");
    h.write("crates/core/Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.3.1\"\nedition = \"2021\"\n");
    h.write("crates/core/src/lib.rs", "pub fn add(a: i32, b: i32) -> i32 { a + b }\n");
    h.write("patches/shim/Cargo.toml", "[package]\nname = \"shim\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    h.write("patches/shim/src/lib.rs", "pub fn shim() {}\n");
    // what cargo writes for a patch nothing uses, without its header: a `cargo metadata` would write the header back
    let lock = "version = 4\n\n[[package]]\nname = \"core\"\nversion = \"0.3.1\"\n\n[[patch.unused]]\nname = \"shim\"\nversion = \"0.1.0\"\n";
    h.write("Cargo.lock", lock);
    let out = h.run_with("tag --skip-build -m first", &env);
    assert!(out.ok, "{}", out.out);
    assert!(out.out.contains("shim"), "the patch crate is one of the tagged components: {}", out.out);
    // (the tagged versions are written into it; cargo never ran on it: no header)
    let after = h.read("Cargo.lock");
    assert!(after.contains("[[patch.unused]]") && !after.contains("@generated"), "{after}");
}
