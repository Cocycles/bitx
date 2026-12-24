//! Language components round-trip: a repository's crates, Maven modules and Gradle projects tagged in manifest mode,
//! exported to a local scope, and imported into a fresh workspace - which then has each component's files as
//! exported (status clean, its own Cargo.toml / pom.xml / build file unchanged), builds them and runs their tests.
//! Layouts as real repositories have them: a Cargo workspace whose root is a crate, its members inheriting from it
//! (ripgrep); a Maven build whose modules take their version from the parent pom (jackson-modules-java8); a Gradle
//! build whose version is gradle.properties' `VERSION_NAME` (moshi).

use crate::common;

use common::*;
use std::process::Command;

const R: &str = "remote";

fn git(h: &Helper, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(&h.ws).env("GIT_AUTHOR_NAME", "dev").env("GIT_AUTHOR_EMAIL", "dev@example.com").env("GIT_COMMITTER_NAME", "dev").env("GIT_COMMITTER_EMAIL", "dev@example.com").output().unwrap();
    assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
}

fn has(tool: &str) -> bool {
    Command::new(tool).arg("--version").output().is_ok_and(|o| o.status.success())
}

/// A manifest-mode repository (no .bitmap; its components are what its manifests declare) with these files,
/// committed, its default scope the remote.
fn repository(files: &[(&str, &str)]) -> Helper {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\", \"java\"],", 1));
    for (p, c) in files {
        h.write(p, c);
    }
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h
}

/// `bitx export`, its core envs' scope not checked (they're built into bitx; no `cocycles.envs` scope here).
fn export(h: &Helper) {
    let r = h.run_with("export", &[("BITX_EXPORT_BITX_ENVS", "1")]);
    assert!(r.ok, "bit export failed:\n{}", r.out);
}

/// A fresh workspace that imports `ids` (with `-x`): the import's output.
fn import_fresh(h: &Helper, ids: &[&str]) -> (Helper, String) {
    let b = h.another_workspace("consumer", "acme.consumer");
    let ids: Vec<String> = ids.iter().map(|i| format!("{R}/{i}")).collect();
    let out = b.bit(&format!("import {} -x", ids.join(" ")));
    (b, out)
}

fn assert_clean(b: &Helper, out: &str) {
    let status = b.bit("status");
    assert!(status.contains("clean") && !status.contains('●') && !status.contains("issue"), "{status}\n{out}");
}

fn run_ok(dir: &std::path::Path, cmd: &str, args: &[&str]) {
    let out = Command::new(cmd).args(args).current_dir(dir).envs(toolchain_env()).output().unwrap();
    assert!(out.status.success(), "{cmd} {}:\n{}{}", args.join(" "), String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

/// ripgrep's layout: the root crate (`[package]` and `[workspace]`), its members inheriting the edition and license from
/// its `[workspace.package]`, one depending on another by a relative path (`../matcher`) whose folder isn't its name.
const RG: &str = "[package]\nname = \"rg\"\nversion = \"14.1.0\"\nedition.workspace = true\n\n[dependencies]\ngrep-searcher = { version = \"0.1.0\", path = \"crates/searcher\" }\n\n[workspace]\nmembers = [\"crates/matcher\", \"crates/searcher\"]\nresolver = \"2\"\n\n[workspace.package]\nedition = \"2021\"\nlicense = \"MIT\"\n";
const MATCHER: &str = "[package]\nname = \"grep-matcher\"\nversion = \"0.1.0\"\nedition.workspace = true\nlicense.workspace = true\n";
const SEARCHER: &str = "[package]\nname = \"grep-searcher\"\nversion = \"0.1.0\"\nedition.workspace = true\n\n[dependencies]\n# the matcher, next to it\ngrep-matcher = { version = \"0.1.0\", path = \"../matcher\" }\n";

fn cargo_workspace() -> Helper {
    let h = repository(&[
        ("Cargo.toml", RG),
        ("src/main.rs", "fn main() { println!(\"{}\", grep_searcher::count(&[\"x\"])); }\n"),
        ("crates/matcher/Cargo.toml", MATCHER),
        ("crates/matcher/src/lib.rs", "pub fn is_match(s: &str) -> bool { s.contains('x') }\n"),
        ("crates/searcher/Cargo.toml", SEARCHER),
        ("crates/searcher/src/lib.rs", "pub fn count(v: &[&str]) -> usize { v.iter().filter(|l| grep_matcher::is_match(l)).count() }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn counts() { assert_eq!(super::count(&[\"x\", \"y\"]), 1); }\n}\n"),
        ("Cargo.lock", "version = 4\n\n[[package]]\nname = \"grep-matcher\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"grep-searcher\"\nversion = \"0.1.0\"\ndependencies = [\n \"grep-matcher\",\n]\n\n[[package]]\nname = \"rg\"\nversion = \"14.1.0\"\ndependencies = [\n \"grep-searcher\",\n]\n"),
        (".gitignore", "target\n"),
    ]);
    h.bit("tag -m first --skip-build");
    export(&h);
    h
}

/// The crates as exported, in a fresh workspace: each member's Cargo.toml as it was (the one depending on the other
/// placed where its relative path has it), what they inherit supplied by the workspace's root Cargo.toml, status clean,
/// and Cargo builds and tests them.
#[test]
fn an_imported_cargo_workspace_keeps_each_crates_own_manifest() {
    if !has("cargo") {
        eprintln!("skipped: no cargo on this machine");
        return;
    }
    let h = cargo_workspace();
    let (b, out) = import_fresh(&h, &["rg", "grep-searcher", "grep-matcher"]);
    let dir = |name: &str| -> String {
        let map = b.read(".bitmap");
        let map: serde_json::Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
        map[name]["rootDir"].as_str().map(String::from).unwrap_or_else(|| panic!("{name}: {map}"))
    };
    let searcher = b.read(&format!("{}/Cargo.toml", dir("grep-searcher")));
    let matcher = b.read(&format!("{}/Cargo.toml", dir("grep-matcher")));
    assert_eq!(searcher, h.read("crates/searcher/Cargo.toml"), "{out}");
    assert_eq!(matcher, h.read("crates/matcher/Cargo.toml"), "{out}");
    assert_eq!(dir("grep-matcher"), format!("{R}/matcher"), "placed where grep-searcher's `../matcher` has it:\n{out}");
    let root = b.read("Cargo.toml");
    assert!(root.contains("[workspace.package]") && root.contains("edition = \"2021\"") && root.contains("license = \"MIT\""), "{root}");
    // the root crate is a member here: its own [workspace] is gone, the rest as it was
    let rg = b.read(&format!("{}/Cargo.toml", dir("rg")));
    assert!(!rg.contains("[workspace") && rg.contains("edition.workspace = true") && rg.contains("name = \"rg\""), "{rg}");
    assert_clean(&b, &out);
    run_ok(&b.ws, "cargo", &["test", "-q", "-j", "2"]);
    // a snap of the root crate here records its Cargo.toml as its repository has it, not as the import wrote it
    b.write(&format!("{}/src/main.rs", dir("rg")), "fn main() { println!(\"{}\", grep_searcher::count(&[\"x\", \"xx\"])); }\n");
    b.bit("snap -m change --skip-build");
    let parse = |out: String| -> serde_json::Value { serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap() };
    let recorded = || {
        let comp = parse(b.bit("cat-component remote/rg"));
        let v = parse(b.bit(&format!("cat-object {}", comp["head"].as_str().unwrap())));
        let file = v["files"].as_array().unwrap().iter().find(|f| f["relativePath"] == "Cargo.toml").unwrap()["file"].as_str().unwrap().to_string();
        b.bit(&format!("cat-object {file}"))
    };
    assert_eq!(recorded().trim_end(), h.read("Cargo.toml").trim_end());
    // its Cargo.toml edited here: modified, and the snap records the edit as its repository would have it - its
    // [workspace] and its path dependency's path where they were
    let rg_file = format!("{}/Cargo.toml", dir("rg"));
    b.write(&rg_file, &b.read(&rg_file).replace("version = \"0.1.0\", path", "version = \"0.1\", path"));
    assert!(b.bit("status").contains("Cargo.toml"), "{}", b.bit("status"));
    b.bit("snap -m dep --skip-build");
    let rec = recorded();
    assert!(rec.contains("grep-searcher = { version = \"0.1\", path = \"crates/searcher\" }") && rec.contains("[workspace]\nmembers = [\"crates/matcher\", \"crates/searcher\"]"), "{rec}");
    let status = b.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("issue"), "nothing changed after the snap:\n{status}");
}

/// jackson-modules-java8's layout: modules whose version is their parent pom's, depending on one another at
/// `${project.version}`.
fn maven_build() -> Helper {
    let p = "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion>";
    let parent = "<parent><groupId>com.acme.java8</groupId><artifactId>acme-modules-java8</artifactId><version>2.19.0</version></parent>";
    let h = repository(&[
        ("pom.xml", &format!("{p}\n  <groupId>com.acme.java8</groupId>\n  <artifactId>acme-modules-java8</artifactId>\n  <version>2.19.0</version>\n  <packaging>pom</packaging>\n  <properties><maven.compiler.release>17</maven.compiler.release><project.build.sourceEncoding>UTF-8</project.build.sourceEncoding></properties>\n  <modules>\n    <module>parameter-names</module>\n    <module>datatypes</module>\n  </modules>\n  <dependencyManagement><dependencies><dependency><groupId>org.junit.jupiter</groupId><artifactId>junit-jupiter</artifactId><version>5.10.2</version></dependency></dependencies></dependencyManagement>\n  <build><plugins><plugin><groupId>org.apache.maven.plugins</groupId><artifactId>maven-surefire-plugin</artifactId><version>3.2.5</version></plugin></plugins></build>\n</project>\n")),
        ("parameter-names/pom.xml", &format!("{p}\n  {parent}\n  <artifactId>acme-module-parameter-names</artifactId>\n</project>\n")),
        ("parameter-names/src/main/java/com/acme/pn/Names.java", "package com.acme.pn;\n\npublic final class Names {\n  public static String of(String s) { return \"n:\" + s; }\n}\n"),
        ("datatypes/pom.xml", &format!("{p}\n  {parent}\n  <artifactId>acme-datatypes</artifactId>\n  <dependencies>\n    <dependency><groupId>com.acme.java8</groupId><artifactId>acme-module-parameter-names</artifactId><version>${{project.version}}</version></dependency>\n    <dependency><groupId>org.junit.jupiter</groupId><artifactId>junit-jupiter</artifactId><scope>test</scope></dependency>\n  </dependencies>\n</project>\n")),
        ("datatypes/src/main/java/com/acme/dt/Types.java", "package com.acme.dt;\n\nimport com.acme.pn.Names;\n\npublic final class Types {\n  public static String of(String s) { return Names.of(s); }\n}\n"),
        ("datatypes/src/test/java/com/acme/dt/TypesTest.java", "package com.acme.dt;\n\nimport static org.junit.jupiter.api.Assertions.assertEquals;\n\nimport org.junit.jupiter.api.Test;\n\nclass TypesTest {\n  @Test\n  void names() { assertEquals(\"n:x\", Types.of(\"x\")); }\n}\n"),
        (".gitignore", "target\n"),
    ]);
    h.bit("tag -m first --skip-build");
    export(&h);
    h
}

/// The modules as exported, in a fresh workspace: their poms unchanged (the parent pom written where their default
/// `../pom.xml` has it), status clean, and Maven builds and tests them.
#[test]
fn imported_maven_modules_keep_their_poms_and_build() {
    if !has("mvn") {
        eprintln!("skipped: no mvn on this machine");
        return;
    }
    let h = maven_build();
    let (b, out) = import_fresh(&h, &["acme-datatypes", "acme-module-parameter-names"]);
    assert_eq!(b.read(&format!("{R}/acme-datatypes/pom.xml")), h.read("datatypes/pom.xml"), "{out}");
    assert_eq!(b.read(&format!("{R}/acme-module-parameter-names/pom.xml")), h.read("parameter-names/pom.xml"), "{out}");
    assert!(b.read(&format!("{R}/pom.xml")).contains("<artifactId>acme-modules-java8</artifactId>"), "the parent pom next to the modules:\n{out}");
    assert_clean(&b, &out);
    run_ok(&b.ws, "mvn", &["-q", "-B", "test"]);
    assert!(b.path(&format!("{R}/acme-datatypes/target/surefire-reports")).is_dir(), "the module's tests ran");
}

/// moshi's layout: a Gradle build whose projects take their group and version from the root build script, which reads
/// gradle.properties (`GROUP`, `VERSION_NAME`) - with a publishing password next to them.
fn gradle_build() -> Helper {
    let h = repository(&[
        ("settings.gradle.kts", "rootProject.name = \"acme-moshi\"\n\ninclude(\":moshi\")\n\ninclude(\":moshi-adapters\")\n"),
        ("gradle.properties", "GROUP=com.acme.moshi\nVERSION_NAME=1.16.0\nmavenCentralPassword=hunter2\norg.gradle.jvmargs=-Xmx512m\n"),
        ("build.gradle.kts", "subprojects {\n  apply(plugin = \"java-library\")\n  group = property(\"GROUP\")!!\n  version = property(\"VERSION_NAME\")!!\n  repositories { mavenCentral() }\n  extensions.configure<JavaPluginExtension> { toolchain { languageVersion.set(JavaLanguageVersion.of(17)) } }\n}\n"),
        ("moshi/build.gradle.kts", "\n"),
        ("moshi/src/main/java/com/acme/moshi/Moshi.java", "package com.acme.moshi;\n\npublic final class Moshi {\n  public static String json(int i) { return \"{\" + i + \"}\"; }\n}\n"),
        ("moshi-adapters/build.gradle.kts", "dependencies {\n  \"api\"(project(\":moshi\"))\n  \"testImplementation\"(\"junit:junit:4.13.2\")\n}\n"),
        ("moshi-adapters/src/main/java/com/acme/moshi/adapters/Adapters.java", "package com.acme.moshi.adapters;\n\nimport com.acme.moshi.Moshi;\n\npublic final class Adapters {\n  public static String of(int i) { return Moshi.json(i); }\n}\n"),
        ("moshi-adapters/src/test/java/com/acme/moshi/adapters/AdaptersTest.java", "package com.acme.moshi.adapters;\n\nimport static org.junit.Assert.assertEquals;\n\nimport org.junit.Test;\n\npublic class AdaptersTest {\n  @Test\n  public void adapts() { assertEquals(\"{1}\", Adapters.of(1)); }\n}\n"),
        (".gitignore", "build\n.gradle\n"),
    ]);
    h
}

/// The projects' version is gradle.properties' `VERSION_NAME`, moved by a tag of all of them (a lockstep build). In a
/// fresh workspace: their build files unchanged, the root build script and gradle.properties - never its password -
/// at its root, the projects at their project paths in the settings, status clean, and Gradle builds and tests them.
#[test]
fn imported_gradle_projects_keep_their_build_and_version() {
    let h = gradle_build();
    let out = h.bit("tag -m first --skip-build");
    assert!(out.contains("1.16.0 → 1.16.1"), "the version is VERSION_NAME's:\n{out}");
    assert!(h.read("gradle.properties").contains("VERSION_NAME=1.16.1\n"), "{}", h.read("gradle.properties"));
    export(&h);
    let (b, out) = import_fresh(&h, &["moshi", "moshi-adapters"]);
    assert_eq!(b.read(&format!("{R}/moshi-adapters/build.gradle.kts")), h.read("moshi-adapters/build.gradle.kts"), "{out}");
    assert_eq!(b.read("build.gradle.kts"), h.read("build.gradle.kts"), "{out}");
    let props = b.read("gradle.properties");
    assert_eq!(props, h.read("gradle.properties").replace("mavenCentralPassword=hunter2\n", ""), "{out}");
    let settings = b.read("settings.gradle.kts");
    assert!(settings.contains("include(\":moshi\")") && settings.contains(&format!("project(\":moshi-adapters\").projectDir = file(\"{R}/moshi-adapters\")")), "{settings}");
    assert!(!b.path("pom.xml").exists(), "a Gradle build, no Maven aggregator:\n{out}");
    assert_clean(&b, &out);
    if !has("gradle") {
        eprintln!("skipped the build: no gradle on this machine");
        return;
    }
    run_ok(&b.ws, "gradle", &["-q", "test"]);
    assert!(b.path(&format!("{R}/moshi-adapters/build/test-results/test")).is_dir(), "the project's tests ran");
}

/// A single-project Gradle library (its root is its one project): a tag writes its version where it has it - its build
/// file, else its gradle.properties.
#[test]
fn a_single_project_gradle_library_gets_its_version_written() {
    let lib = |extra: &[(&'static str, &'static str)]| {
        let mut files = vec![
            ("settings.gradle.kts", "rootProject.name = \"acme-money\"\n"),
            ("src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money {\n  public static int cents(int d) { return d * 100; }\n}\n"),
            (".gitignore", "build\n.gradle\n"),
        ];
        files.extend_from_slice(extra);
        let h = repository(&files);
        // (the root is the library's project, not an npm package)
        if h.path("package.json").exists() {
            h.remove("package.json");
            git(&h, &["commit", "-qam", "no package.json"]);
        }
        h
    };
    let h = lib(&[("build.gradle.kts", "plugins { `java-library` }\n\ngroup = \"com.acme\"\nversion = \"1.0.0\"\n")]);
    let out = h.bit("tag -m first --skip-build");
    assert!(h.read("build.gradle.kts").contains("version = \"1.0.1\""), "{out}\n{}", h.read("build.gradle.kts"));
    let h = lib(&[("build.gradle.kts", "plugins { `java-library` }\n"), ("gradle.properties", "group=com.acme\nversion=2.0.0\n")]);
    let out = h.bit("tag -m first --skip-build");
    assert_eq!(h.read("gradle.properties"), "group=com.acme\nversion=2.0.1\n", "{out}");
}

/// The Cargo.toml a version records, of `id` at its head.
fn recorded_cargo_toml(b: &Helper, id: &str) -> String {
    let parse = |out: String| -> serde_json::Value { serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap() };
    let comp = parse(b.bit(&format!("cat-component {id}")));
    let v = parse(b.bit(&format!("cat-object {}", comp["head"].as_str().unwrap())));
    let file = v["files"].as_array().unwrap().iter().find(|f| f["relativePath"] == "Cargo.toml").unwrap()["file"].as_str().unwrap().to_string();
    b.bit(&format!("cat-object {file}"))
}

/// In the crates' own .bitmap repository (not imported), a crate moved and the path to it edited: the Cargo.toml
/// depending on it is modified, and a snap records the new path - never read as an import's rewrite.
#[test]
fn a_crate_moved_in_its_own_repository_is_a_change() {
    let h = Helper::with_remote(R);
    h.write("Cargo.toml", "[workspace]\nmembers = [\"app\", \"crates/util\"]\nresolver = \"2\"\n");
    h.write("app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\nutil = { version = \"0.1.0\", path = \"../crates/util\" }\n");
    h.write("app/src/lib.rs", "pub fn two() -> i32 { util::one() * 2 }\n");
    h.write("crates/util/Cargo.toml", "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    h.write("crates/util/src/lib.rs", "pub fn one() -> i32 { 1 }\n");
    h.bit("add app --main src/lib.rs");
    h.bit("add crates/util --main src/lib.rs");
    h.bit("snap --skip-build -m first");
    h.bit("move crates/util libs/util");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"app\", \"libs/util\"]\nresolver = \"2\"\n");
    h.write("app/Cargo.toml", &h.read("app/Cargo.toml").replace("../crates/util", "../libs/util"));
    let status = h.bit("status");
    assert!(status.contains("app") && status.contains("Cargo.toml"), "app's Cargo.toml changed:\n{status}");
    h.bit("snap --skip-build -m moved");
    let rec = recorded_cargo_toml(&h, &format!("{R}/app"));
    assert!(rec.contains("path = \"../libs/util\""), "{rec}");
}

/// The crates imported into a manifest-mode workspace (no .bitmap; bit.lock): clean, as in a .bitmap one - the import's
/// mark is committed with bit.lock.
#[test]
fn an_imported_cargo_workspace_is_clean_in_a_manifest_mode_workspace() {
    if !has("cargo") {
        eprintln!("skipped: no cargo on this machine");
        return;
    }
    let h = cargo_workspace();
    let b = h.another_workspace("consumer", "acme.consumer");
    b.remove(".bitmap");
    let out = b.bit(&format!("import {R}/rg {R}/grep-searcher {R}/grep-matcher -x"));
    assert!(b.read("bit.lock").contains("importedCrate"), "{}", b.read("bit.lock"));
    let status = b.status();
    assert!(status["modifiedComponents"].as_array().is_some_and(|m| m.is_empty()) && status["componentsWithIssues"].as_array().is_none_or(|m| m.is_empty()), "{status}\n{out}");
    run_ok(&b.ws, "cargo", &["test", "-q", "-j", "2"]);
}
