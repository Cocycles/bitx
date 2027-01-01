//! Language components round-trip: a repository's crates, Maven modules and Gradle projects tagged in manifest mode,
//! exported to a local scope, and imported into a fresh workspace - which then has each component's files as
//! exported (status clean, its own Cargo.toml / pom.xml / build file unchanged), builds them and runs their tests.
//! Layouts as real repositories have them: a Cargo workspace whose root is a crate, its members inheriting from it
//! (ripgrep); a Maven build whose modules take their version from the parent pom (jackson-modules-java8); a Gradle
//! build whose version is gradle.properties' `VERSION_NAME` (moshi).

use crate::common;

use common::*;
use std::process::Command;

pub(crate) const R: &str = "remote";

fn git(h: &Helper, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(&h.ws).env("GIT_AUTHOR_NAME", "dev").env("GIT_AUTHOR_EMAIL", "dev@example.com").env("GIT_COMMITTER_NAME", "dev").env("GIT_COMMITTER_EMAIL", "dev@example.com").output().unwrap();
    assert!(out.status.success(), "git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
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

pub(crate) fn cargo_workspace() -> Helper {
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
    if !common::require("cargo", common::has("cargo")) {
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
    // the import's mark lost (legacy Bit writes .bitmap entries back without it): its Cargo.toml exactly as the import
    // rewrote it is never guessed to be its version's - modified, and the snap stops (it would record the rewritten
    // one) until it's imported again with bitx, which marks it
    b.write(&rg_file, &b.read(&rg_file).replace("version = \"0.1\", path", "version = \"0.1.0\", path"));
    b.bit("snap -m back --skip-build");
    let map = b.read(".bitmap");
    let mut v: serde_json::Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
    for (_, e) in v.as_object_mut().unwrap().iter_mut() {
        if let Some(o) = e.as_object_mut() {
            o.remove("importedCrate");
        }
    }
    b.write(".bitmap", &serde_json::to_string_pretty(&v).unwrap());
    let status = b.bit("status");
    assert!(status.contains("import mark lost"), "without the mark:\n{status}");
    b.write(&format!("{}/src/main.rs", dir("rg")), "fn main() { println!(\"{}\", grep_searcher::count(&[\"x\"])); }\n");
    let r = b.run("snap -m unmarked --skip-build");
    assert!(!r.ok && r.out.contains("ImportedCrateRewriteUnmarked") && r.out.contains("--override"), "{}", r.out);
    b.bit("import remote/rg --override");
    assert!(b.read(".bitmap").contains("importedCrate"), "{}", b.read(".bitmap"));
    let status = b.bit("status");
    assert!(!status.contains("CHANGED"), "imported again:\n{status}");
}

/// jackson-modules-java8's layout: modules whose version is their parent pom's, depending on one another at
/// `${project.version}`.
fn maven_build() -> Helper {
    let h = maven_repo();
    h.bit("tag -m first --skip-build");
    export(&h);
    h
}

/// [`maven_build`]'s repository, not tagged.
fn maven_repo() -> Helper {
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
    h
}

/// The modules as exported, in a fresh workspace, their parent pom (a component: the root's) brought along: their poms
/// unchanged, under the parent's folder where their default `../pom.xml` has it, status clean, and bitx and Maven
/// build and test them.
#[test]
fn imported_maven_modules_keep_their_poms_and_build() {
    if !common::require("mvn", common::has("mvn")) {
        return;
    }
    let h = maven_build();
    let (b, out) = import_fresh(&h, &["acme-datatypes", "acme-module-parameter-names"]);
    let parent = format!("{R}/acme-modules-java8");
    assert_eq!(b.read(&format!("{parent}/datatypes/pom.xml")), h.read("datatypes/pom.xml"), "{out}");
    assert_eq!(b.read(&format!("{parent}/parameter-names/pom.xml")), h.read("parameter-names/pom.xml"), "{out}");
    assert_eq!(b.read(&format!("{parent}/pom.xml")), h.read("pom.xml"), "the parent pom above the modules:\n{out}");
    assert_clean(&b, &out);
    let r = b.run("build --unmodified");
    assert!(r.ok, "bitx build failed:\n{}\n{out}", r.out);
    run_ok(&b.ws, "mvn", &["-q", "-B", "test"]);
    assert!(b.path(&format!("{parent}/datatypes/target/surefire-reports")).is_dir(), "the module's tests ran");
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
    if !common::require("gradle", common::has("gradle")) {
        return;
    }
    // (no daemon: on Windows one inherits this run's output pipes, and the run's output never ends)
    run_ok(&b.ws, "gradle", &["-q", "--no-daemon", "test"]);
    assert!(b.path(&format!("{R}/moshi-adapters/build/test-results/test")).is_dir(), "the project's tests ran");
}

/// A Gradle project with a project nested in its folder (moshi's `:moshi` and `:moshi:japicmp`), imported fresh: the
/// child takes the folder, the parent lands beside it, and bitx's own Gradle runs (install, compile, test) address both
/// by the project paths the settings give them, not by their folders here - with the Gradle the wrapper pinned.
#[test]
fn imported_nested_gradle_projects_build_by_their_project_paths() {
    let h = repository(&[
        ("settings.gradle.kts", "rootProject.name = \"acme-root\"\n\ninclude(\":moshi\")\ninclude(\":moshi:japicmp\")\n"),
        ("build.gradle.kts", "subprojects {\n  apply(plugin = \"java-library\")\n  group = \"com.acme\"\n  version = \"1.0.0\"\n  repositories { mavenCentral() }\n}\n"),
        ("gradle/wrapper/gradle-wrapper.properties", "distributionBase=GRADLE_USER_HOME\ndistributionPath=wrapper/dists\ndistributionUrl=https\\://services.gradle.org/distributions/gradle-9.5.1-bin.zip\nzipStoreBase=GRADLE_USER_HOME\nzipStorePath=wrapper/dists\n"),
        ("moshi/build.gradle.kts", "\n"),
        ("moshi/src/main/java/com/acme/moshi/Moshi.java", "package com.acme.moshi;\n\npublic final class Moshi {\n  public static String json(int i) { return \"{\" + i + \"}\"; }\n}\n"),
        ("moshi/japicmp/build.gradle.kts", "dependencies {\n  \"implementation\"(project(\":moshi\"))\n  \"testImplementation\"(\"junit:junit:4.13.2\")\n}\n"),
        ("moshi/japicmp/src/main/java/com/acme/moshi/japicmp/Check.java", "package com.acme.moshi.japicmp;\n\nimport com.acme.moshi.Moshi;\n\npublic final class Check {\n  public static String of(int i) { return Moshi.json(i); }\n}\n"),
        ("moshi/japicmp/src/test/java/com/acme/moshi/japicmp/CheckTest.java", "package com.acme.moshi.japicmp;\n\nimport static org.junit.Assert.assertEquals;\n\nimport org.junit.Test;\n\npublic class CheckTest {\n  @Test\n  public void checks() { assertEquals(\"{1}\", Check.of(1)); }\n}\n"),
        (".gitignore", "build\n.gradle\n"),
    ]);
    let out = h.bit("tag -m first --skip-build");
    assert!(out.contains("moshi/japicmp"), "{out}");
    export(&h);
    let (b, out) = import_fresh(&h, &["moshi", "moshi/japicmp"]);
    // laid out as the build has them: the parent at its folder, the nested project inside it
    assert!(b.path(&format!("{R}/moshi/build.gradle.kts")).is_file() && b.path(&format!("{R}/moshi/japicmp/build.gradle.kts")).is_file(), "{out}");
    assert!(!b.path(&format!("{R}/moshi_1")).exists(), "the parent isn't moved off for its nested project:\n{out}");
    let settings = b.read("settings.gradle.kts");
    assert!(settings.contains("include(\":moshi:japicmp\")") && settings.contains("include(\":moshi\")"), "{settings}\n{out}");
    assert!(settings.contains(&format!("project(\":moshi\").projectDir = file(\"{R}/moshi\")")), "{settings}");
    assert_clean(&b, &out);
    assert!(b.path("gradle/wrapper/gradle-wrapper.properties").is_file(), "the wrapper's Gradle version comes along:\n{out}");
    if !common::require("gradle", common::has("gradle")) {
        return;
    }
    // (the machine's Gradle user home: the wrapper's distribution where a wrapper run put it, no download)
    let gradle_home = std::env::var("GRADLE_USER_HOME").unwrap_or_else(|_| format!("{}/.gradle", std::env::var("HOME").unwrap_or_default()));
    let env = [("GRADLE_USER_HOME", gradle_home.as_str())];
    let r = b.run_with("compile", &env);
    assert!(r.ok && !r.out.contains("not found") && !r.out.contains("failed"), "{}", r.out);
    let r = b.run_with("test -u", &env);
    assert!(r.ok && !r.out.contains("not found"), "{}", r.out);
    assert!(b.path(&format!("{R}/moshi/japicmp/build/test-results/test")).is_dir(), "the nested project's tests ran:\n{}", r.out);
}

/// A Gradle build with the wrapper's properties and no wrapper script (as an import leaves it): bitx runs the Gradle
/// they pin through a wrapper it makes in its own cache, never in the workspace - git status stays as it was. (The
/// distribution served from a local zip of the machine's own copy: no download.)
#[test]
fn the_wrapper_pinned_gradle_runs_without_writing_into_the_workspace() {
    if !common::require("gradle", common::has("gradle")) {
        return;
    }
    let user_home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(std::path::PathBuf::from).unwrap_or_default();
    let home = std::env::var_os("GRADLE_USER_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| user_home.join(".gradle"));
    // (only a distribution the wrapper finished unpacking - it writes the `.ok` marker last: another case's wrapper may
    // be unpacking one right now. CI prefetches it: `gradle wrapper --gradle-version 9.5.1 && ./gradlew --version`)
    let have = std::fs::read_dir(home.join("wrapper/dists/gradle-9.5.1-bin")).into_iter().flatten().flatten().map(|e| e.path()).filter(|d| d.join("gradle-9.5.1-bin.zip.ok").is_file()).map(|d| d.join("gradle-9.5.1")).find(|d| d.join("bin/gradle").is_file());
    let Some(dist) = have else {
        common::require("gradle-9.5.1-dist", false);
        return;
    };
    let h = repository(&[
        ("settings.gradle.kts", "rootProject.name = \"acme\"\ninclude(\":money\")\n"),
        ("build.gradle.kts", "subprojects {\n  apply(plugin = \"java-library\")\n  version = \"1.0.0\"\n}\n"),
        ("money/build.gradle.kts", "\n"),
        ("money/src/main/java/com/acme/money/Money.java", "package com.acme.money;\n\npublic final class Money {\n  public static int cents(int d) { return d * 100; }\n}\n"),
        (".gitignore", "build\n.gradle\n"),
    ]);
    // the distribution as a zip of the machine's copy, outside the workspace
    let zips = h.root.join("dists");
    std::fs::create_dir_all(&zips).unwrap();
    let zip = zips.join("gradle-9.5.1-bin.zip");
    zip_dir(&dist, &zip);
    // (a file URL with forward slashes: a properties file reads `\` as an escape; `file:///C:/…` on Windows)
    let url = common::shell_path(&zip);
    let url = if url.starts_with('/') { format!("file\\:{url}") } else { format!("file\\:///{url}") };
    h.write("gradle/wrapper/gradle-wrapper.properties", &format!("distributionBase=GRADLE_USER_HOME\ndistributionPath=wrapper/dists\ndistributionUrl={url}\nzipStoreBase=GRADLE_USER_HOME\nzipStorePath=wrapper/dists\n"));
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "wrapper properties"]);
    let status = |h: &Helper| String::from_utf8_lossy(&Command::new("git").args(["status", "--porcelain", "--ignored"]).current_dir(&h.ws).output().unwrap().stdout).to_string();
    let before = status(&h);
    // (a Gradle user home of the case's own: the pinned version isn't there, the wrapper unpacks it)
    let gradle_home = h.root.join("gradle-home");
    let r = h.run_with("compile", &[("GRADLE_USER_HOME", gradle_home.to_str().unwrap())]);
    assert!(r.ok, "{}", r.out);
    assert!(std::fs::read_dir(gradle_home.join("wrapper/dists/gradle-9.5.1-bin")).is_ok_and(|mut d| d.next().is_some()), "the pinned Gradle ran:\n{}", r.out);
    assert!(!h.path("gradlew").exists() && !h.path("gradle/wrapper/gradle-wrapper.jar").exists(), "{}", r.out);
    let after = status(&h);
    let new: Vec<&str> = after.lines().filter(|l| !before.lines().any(|b| b == *l)).filter(|l| !l.contains("build/") && !l.contains(".gradle/")).collect();
    assert!(new.is_empty(), "the workspace changed: {new:?}\n{}", r.out);
}

/// `dir` zipped into `zip` under its own name (`gradle-9.5.1/…`), stored - no `zip` program needed (Windows has none).
fn zip_dir(dir: &std::path::Path, zip: &std::path::Path) {
    use std::io::Write;
    fn walk(dir: &std::path::Path, name: &str, out: &mut Vec<(String, std::path::PathBuf, bool)>) {
        out.push((format!("{name}/"), dir.to_path_buf(), true));
        let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let child = format!("{name}/{}", e.file_name().to_string_lossy());
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), &child, out);
            } else {
                out.push((child, e.path(), false));
            }
        }
    }
    let mut entries = Vec::new();
    walk(dir, &dir.file_name().unwrap().to_string_lossy(), &mut entries);
    let mut w = std::io::BufWriter::new(std::fs::File::create(zip).unwrap());
    let (mut offset, mut central) = (0u32, Vec::new());
    // (1980-01-01, zip's first date)
    let (time, date) = (0u16, (1 << 5) | 1u16);
    for (name, path, is_dir) in &entries {
        let data = if *is_dir { Vec::new() } else { std::fs::read(path).unwrap() };
        let mut crc = flate2::Crc::new();
        crc.update(&data);
        #[cfg(unix)]
        let mode = { use std::os::unix::fs::PermissionsExt; std::fs::metadata(path).unwrap().permissions().mode() };
        #[cfg(not(unix))]
        let mode: u32 = if *is_dir { 0o40755 } else if name.contains("/bin/") { 0o100755 } else { 0o100644 };
        let fields = |h: &mut Vec<u8>| {
            for v in [20u16, 0, 0, time, date] {
                h.extend_from_slice(&v.to_le_bytes());
            }
            for v in [crc.sum(), data.len() as u32, data.len() as u32] {
                h.extend_from_slice(&v.to_le_bytes());
            }
            h.extend_from_slice(&(name.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes());
        };
        let mut local = 0x04034b50u32.to_le_bytes().to_vec();
        fields(&mut local);
        local.extend_from_slice(name.as_bytes());
        w.write_all(&local).unwrap();
        w.write_all(&data).unwrap();
        central.extend_from_slice(&0x02014b50u32.to_le_bytes());
        central.extend_from_slice(&((3u16 << 8) | 20).to_le_bytes());
        fields(&mut central);
        for v in [0u16, 0, 0] {
            central.extend_from_slice(&v.to_le_bytes());
        }
        central.extend_from_slice(&((mode << 16) | if *is_dir { 0x10 } else { 0 }).to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
        offset += (local.len() + data.len()) as u32;
    }
    w.write_all(&central).unwrap();
    let mut end = 0x06054b50u32.to_le_bytes().to_vec();
    for v in [0u16, 0, entries.len() as u16, entries.len() as u16] {
        end.extend_from_slice(&v.to_le_bytes());
    }
    end.extend_from_slice(&(central.len() as u32).to_le_bytes());
    end.extend_from_slice(&offset.to_le_bytes());
    end.extend_from_slice(&0u16.to_le_bytes());
    w.write_all(&end).unwrap();
    w.flush().unwrap();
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
    export(&h);
    // a newer version of its crates made elsewhere, imported back where they are: nothing rewritten, never marked
    let other = h.another_workspace("other", "acme.other");
    other.bit(&format!("import {R}/app {R}/util -x"));
    let map = other.read(".bitmap");
    let app_dir = serde_json::from_str::<serde_json::Value>(&map[map.find('{').unwrap()..]).unwrap()["app"]["rootDir"].as_str().unwrap().to_string();
    other.write(&format!("{app_dir}/src/lib.rs"), "pub fn two() -> i32 { util::one() + util::one() }\n");
    other.bit("snap --skip-build -m newer");
    export(&other);
    let out = h.bit(&format!("import {R}/app {R}/util -x"));
    assert!(!h.read(".bitmap").contains("importedCrate"), "{out}\n{}", h.read(".bitmap"));
    assert_eq!(h.read("app/src/lib.rs"), "pub fn two() -> i32 { util::one() + util::one() }\n", "{out}");
    h.bit("move crates/util libs/util");
    h.write("Cargo.toml", "[workspace]\nmembers = [\"app\", \"libs/util\"]\nresolver = \"2\"\n");
    h.write("app/Cargo.toml", &h.read("app/Cargo.toml").replace("../crates/util", "../libs/util"));
    // (its Cargo.toml now reads exactly as an import would rewrite it - an imported crate whose mark a legacy command
    // dropped looks the same: never recorded unasked, the snap stops and says how to go on)
    let status = h.bit("status");
    assert!(status.contains("app") && status.contains("Cargo.toml") && status.contains("import mark lost"), "app's Cargo.toml changed:\n{status}");
    let r = h.run("snap --skip-build -m moved");
    assert!(!r.ok && r.out.contains("ImportedCrateRewriteUnmarked") && r.out.contains("--override"), "{}", r.out);
    h.bit("snap --skip-build -m moved --ignore-issues ImportedCrateRewriteUnmarked");
    let rec = recorded_cargo_toml(&h, &format!("{R}/app"));
    assert!(rec.contains("path = \"../libs/util\""), "{rec}");
}

/// cargo-fuzz's layout in the crates' own repository: `fuzz/` a standalone crate (its own `[workspace]`), then folded
/// into the root's workspace - its `[workspace]` removed, `fuzz` among the root's members. Its Cargo.toml then reads
/// exactly as an import would rewrite it, with no mark: never guessed to be its version's - the snap stops, and with the
/// issue ignored records the new Cargo.toml.
#[test]
fn a_fuzz_crate_folded_into_the_root_workspace_is_a_change() {
    if !common::require("cargo", common::has("cargo")) {
        return;
    }
    let h = Helper::with_remote(R);
    h.write("Cargo.toml", "[workspace]\nmembers = [\"lib\"]\nresolver = \"2\"\n");
    h.write("lib/Cargo.toml", "[package]\nname = \"lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    h.write("lib/src/lib.rs", "pub fn one() -> i32 { 1 }\n");
    let fuzz = "[package]\nname = \"fuzz\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n[dependencies]\nlib = { path = \"../lib\" }\n\n[workspace]\nmembers = [\".\"]\n";
    h.write("fuzz/Cargo.toml", fuzz);
    h.write("fuzz/src/lib.rs", "pub fn two() -> i32 { lib::one() * 2 }\n");
    h.bit("add lib --main src/lib.rs");
    h.bit("add fuzz --main src/lib.rs");
    h.bit("snap --skip-build -m first");
    assert!(!h.bit("status").contains("CHANGED"), "{}", h.bit("status"));
    let folded = fuzz[..fuzz.find("\n[workspace]").unwrap()].to_string();
    h.write("fuzz/Cargo.toml", &folded);
    h.write("Cargo.toml", "[workspace]\nmembers = [\"lib\", \"fuzz\"]\nresolver = \"2\"\n");
    let status = h.bit("status");
    assert!(status.contains("fuzz") && status.contains("import mark lost"), "the fold-in is a change, said:\n{status}");
    let r = h.run("snap --skip-build -m folded");
    assert!(!r.ok && r.out.contains("ImportedCrateRewriteUnmarked"), "{}", r.out);
    h.bit("snap --skip-build -m folded --ignore-issues ImportedCrateRewriteUnmarked");
    let rec = recorded_cargo_toml(&h, &format!("{R}/fuzz"));
    assert_eq!(rec.trim_end(), folded.trim_end(), "the user's new Cargo.toml recorded");
}

/// An imported member crate whose path dependency the import pointed at its dependency's folder here, its import mark
/// then lost (legacy Bit writes .bitmap entries back without it): its Cargo.toml as the import rewrote it is never
/// tagged or snapped - the rewritten file would be exported - until imported again with bitx, which marks it.
#[test]
fn an_unmarked_imported_member_crate_is_never_tagged_rewritten() {
    if !common::require("cargo", common::has("cargo")) {
        return;
    }
    let h = cargo_workspace();
    let b = h.another_workspace("consumer", "acme.consumer");
    b.bit(&format!("import {R}/grep-matcher -x"));
    let out = b.bit(&format!("import {R}/grep-searcher -x --path libs/searcher"));
    let searcher = b.read("libs/searcher/Cargo.toml");
    assert!(!searcher.contains("path = \"../matcher\"") && searcher.contains("matcher\""), "the path pointed at the matcher here:\n{searcher}\n{out}");
    assert!(b.read(".bitmap").contains("importedCrate"), "{out}\n{}", b.read(".bitmap"));
    assert!(!b.bit("status").contains("CHANGED"), "{}", b.bit("status"));
    let map = b.read(".bitmap");
    let mut v: serde_json::Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
    for (_, e) in v.as_object_mut().unwrap().iter_mut() {
        if let Some(o) = e.as_object_mut() {
            o.remove("importedCrate");
        }
    }
    b.write(".bitmap", &serde_json::to_string_pretty(&v).unwrap());
    let status = b.bit("status");
    assert!(status.contains("grep-searcher") && status.contains("import mark lost"), "without the mark:\n{status}");
    b.write("libs/searcher/src/lib.rs", &format!("{}// changed\n", b.read("libs/searcher/src/lib.rs")));
    for cmd in ["snap --skip-build -m change", "tag --skip-build -m change"] {
        let r = b.run(cmd);
        assert!(!r.ok && r.out.contains("ImportedCrateRewriteUnmarked") && r.out.contains("bitx import <id> --override"), "{cmd}:\n{}", r.out);
    }
    b.bit(&format!("import {R}/grep-searcher --override"));
    assert!(b.read(".bitmap").contains("importedCrate"), "{}", b.read(".bitmap"));
    b.write("libs/searcher/src/lib.rs", &format!("{}// changed\n", b.read("libs/searcher/src/lib.rs")));
    b.bit("snap --skip-build -m change");
    let rec = recorded_cargo_toml(&b, &format!("{R}/grep-searcher"));
    assert!(rec.contains("path = \"../matcher\""), "recorded as its repository has it:\n{rec}");
}

/// The crates imported into a manifest-mode workspace (no .bitmap; bit.lock): clean, as in a .bitmap one - the import's
/// mark is committed with bit.lock.
#[test]
fn an_imported_cargo_workspace_is_clean_in_a_manifest_mode_workspace() {
    if !common::require("cargo", common::has("cargo")) {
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

/// `snap --build` on a lane in the ripgrep-shaped repository: its root crate - the workspace root - builds with the
/// others in the core build's generated workspace (never a second workspace root), and the snap stays.
#[test]
fn snap_build_on_a_lane_builds_a_root_crate_with_its_members() {
    if !common::require("cargo", common::has("cargo")) {
        return;
    }
    let h = cargo_workspace();
    h.bit("lane create dev");
    h.write("src/main.rs", "fn main() { println!(\"{}\", grep_searcher::count(&[\"x\", \"y\", \"xx\"])); }\n");
    h.write("crates/matcher/src/lib.rs", "pub fn is_match(s: &str) -> bool { s.contains('x') }\n// changed\n");
    let r = h.run("snap -m change --build");
    assert!(r.ok && !r.out.contains("multiple workspace roots") && !r.out.contains("failed to build") && r.out.contains("built"), "{}", r.out);
    let status = h.bit("status");
    assert!(!status.contains("CHANGED"), "the snap stayed:\n{status}\n{}", r.out);
}

/// jackson-modules-java8's versioning: the parent pom at the root (a SNAPSHOT) and modules taking their version from
/// it. The root component is versioned from its pom like the modules (2.19.0-SNAPSHOT → 2.19.0), all tagged together
/// move together - the parent pom's version and each module's <parent> version written - and everything is clean
/// after the tag; the root never records bitx's own workspace files.
#[test]
fn a_maven_parent_and_its_modules_version_in_lockstep() {
    let p = "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion>";
    let parent = "<parent><groupId>com.acme.java8</groupId><artifactId>acme-modules-java8</artifactId><version>2.19.0-SNAPSHOT</version></parent>";
    let h = repository(&[
        ("pom.xml", &format!("{p}\n  <groupId>com.acme.java8</groupId>\n  <artifactId>acme-modules-java8</artifactId>\n  <version>2.19.0-SNAPSHOT</version>\n  <packaging>pom</packaging>\n  <properties><maven.compiler.release>17</maven.compiler.release></properties>\n  <modules>\n    <module>parameter-names</module>\n    <module>datatypes</module>\n  </modules>\n</project>\n")),
        ("parameter-names/pom.xml", &format!("{p}\n  {parent}\n  <artifactId>acme-module-parameter-names</artifactId>\n</project>\n")),
        ("parameter-names/src/main/java/com/acme/pn/Names.java", "package com.acme.pn;\n\npublic final class Names {\n  public static String of(String s) { return \"n:\" + s; }\n}\n"),
        ("datatypes/pom.xml", &format!("{p}\n  {parent}\n  <artifactId>acme-datatypes</artifactId>\n  <dependencies>\n    <dependency><groupId>com.acme.java8</groupId><artifactId>acme-module-parameter-names</artifactId><version>${{project.version}}</version></dependency>\n  </dependencies>\n</project>\n")),
        ("datatypes/src/main/java/com/acme/dt/Types.java", "package com.acme.dt;\n\nimport com.acme.pn.Names;\n\npublic final class Types {\n  public static String of(String s) { return Names.of(s); }\n}\n"),
        (".gitignore", "target\nworkspace.jsonc\n"),
    ]);
    // a Java repository has no package.json at its root (the case's `init --bitmap` wrote one)
    h.remove("package.json");
    git(&h, &["commit", "-qam", "no package.json"]);
    // (built where Maven is here: the jars carry the tagged version, the parent's written before the build)
    let maven = common::require("mvn", common::has("mvn"));
    let out = h.bit(if maven { "tag -m first --build" } else { "tag -m first --skip-build" });
    assert!(out.contains("acme-modules-java8") && out.contains("2.19.0"), "{out}");
    assert!(!out.contains("0.0.1"), "the root is versioned from its pom:\n{out}");
    assert!(h.read("pom.xml").contains("<version>2.19.0</version>"), "{out}\n{}", h.read("pom.xml"));
    for m in ["parameter-names", "datatypes"] {
        let pom = h.read(&format!("{m}/pom.xml"));
        assert!(pom.contains("<version>2.19.0</version></parent>"), "{m}: {pom}");
    }
    let status = h.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified"), "clean after the tag:\n{status}");
    // the root's version: its build files, never workspace.jsonc nor bit.lock
    let parse = |out: String| -> serde_json::Value { serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap() };
    let comp = parse(h.bit(&format!("cat-component {R}/acme-modules-java8")));
    let v = parse(h.bit(&format!("cat-object {}", comp["head"].as_str().unwrap())));
    let files: Vec<&str> = v["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
    assert!(files.contains(&"pom.xml") && !files.contains(&"workspace.jsonc") && !files.contains(&"bit.lock"), "{files:?}");
    if maven {
        let comp = parse(h.bit(&format!("cat-component {R}/acme-datatypes")));
        let v = parse(h.bit(&format!("cat-object {}", comp["head"].as_str().unwrap())));
        let jars: Vec<String> = v["extensions"].as_array().into_iter().flatten().filter(|e| e["name"] == "teambit.pipelines/builder").flat_map(|e| e["data"]["artifacts"].as_array().cloned().unwrap_or_default()).flat_map(|a| a["files"].as_array().cloned().unwrap_or_default()).filter_map(|f| f["relativePath"].as_str().map(String::from)).filter(|p| p.ends_with(".jar")).collect();
        assert!(!jars.is_empty() && jars.iter().all(|j| j.ends_with("acme-datatypes-2.19.0.jar")), "{jars:?}\n{out}");
        run_ok(&h.ws, "mvn", &["-q", "-B", "-o", "compile"]);
    }
}

/// A Maven parent (a `pom`-packaging aggregator, versioned apart from the pom here: the root has a package.json with
/// no version) imported with one of its modules into a fresh workspace, the module it depends on brought along: the
/// modules under the parent component's folder, where they were under it in their repository, so their
/// `../pom.xml` is the parent component's own pom - never a copy of it from their graphs, which a build at the
/// components' versions doesn't rewrite. Every pom as exported, status clean, and bitx and Maven build and test them.
#[test]
fn an_imported_maven_parent_and_its_modules_build_together() {
    if !common::require("mvn", common::has("mvn")) {
        return;
    }
    let h = maven_build();
    // (versioned in lockstep from the pom's 2.19.0, the parent too - the root's package.json has no version)
    let lock = h.read("bit.lock");
    let lock: serde_json::Value = serde_json::from_str(&lock[lock.find('{').unwrap()..]).unwrap();
    for dir in [".", "datatypes", "parameter-names"] {
        assert_eq!(lock["components"][dir]["version"], "2.19.1", "{lock}");
    }
    assert!(h.read("pom.xml").contains("<version>2.19.1</version>"), "{}", h.read("pom.xml"));
    // (the parent's version: its own files, never its modules' - they're components of their own)
    let parse = |out: String| -> serde_json::Value { serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap() };
    let comp = parse(h.bit(&format!("cat-component {R}/acme-modules-java8")));
    let v = parse(h.bit(&format!("cat-object {}", comp["head"].as_str().unwrap())));
    let files: Vec<&str> = v["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
    assert!(files.contains(&"pom.xml") && !files.iter().any(|f| f.starts_with("datatypes/") || f.starts_with("parameter-names/")), "{files:?}");
    let (b, out) = import_fresh(&h, &["acme-modules-java8", "acme-datatypes"]);
    let parent = format!("{R}/acme-modules-java8");
    assert_eq!(b.read(&format!("{parent}/pom.xml")), h.read("pom.xml"), "{out}");
    assert_eq!(b.read(&format!("{parent}/datatypes/pom.xml")), h.read("datatypes/pom.xml"), "the module under its parent:\n{out}");
    assert_eq!(b.read(&format!("{parent}/parameter-names/pom.xml")), h.read("parameter-names/pom.xml"), "the module brought along, under its parent:\n{out}");
    assert!(!b.path(&format!("{R}/pom.xml")).exists(), "no copy of the parent pom beside its component:\n{out}");
    let bitmap = b.read(".bitmap");
    assert!(bitmap.contains(&format!("\"{parent}/datatypes\"")) && bitmap.contains(&format!("\"{parent}/parameter-names\"")), "{bitmap}");
    assert_clean(&b, &out);
    let r = b.run("build --unmodified");
    assert!(r.ok, "bitx build failed:\n{}\n{out}", r.out);
    run_ok(&b.ws, "mvn", &["-q", "-B", "test"]);
    assert!(b.path(&format!("{parent}/datatypes/target/surefire-reports")).is_dir(), "the module's tests ran");
}

/// A Gradle root project (the build's root build script and settings, a component of its own) imported with its
/// projects into a fresh workspace: the root's version has its own files, never its projects' (they're components of
/// their own), status is clean, and bitx and Gradle build and test them.
#[test]
fn an_imported_gradle_root_and_its_projects_build_together() {
    let h = gradle_build();
    h.bit("tag -m first --skip-build");
    let parse = |out: String| -> serde_json::Value { serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap() };
    let comp = parse(h.bit(&format!("cat-component {R}/acme-moshi")));
    let v = parse(h.bit(&format!("cat-object {}", comp["head"].as_str().unwrap())));
    let files: Vec<&str> = v["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
    assert!(files.contains(&"settings.gradle.kts") && !files.iter().any(|f| f.starts_with("moshi/") || f.starts_with("moshi-adapters/")), "{files:?}");
    export(&h);
    let (b, out) = import_fresh(&h, &["acme-moshi", "moshi-adapters"]);
    assert_eq!(b.read(&format!("{R}/moshi-adapters/build.gradle.kts")), h.read("moshi-adapters/build.gradle.kts"), "{out}");
    assert_clean(&b, &out);
    if !common::require("gradle", common::has("gradle")) {
        return;
    }
    let r = b.run("build --unmodified");
    assert!(r.ok, "bitx build failed:\n{}\n{out}", r.out);
    run_ok(&b.ws, "gradle", &["-q", "--no-daemon", "test"]);
    assert!(b.path(&format!("{R}/moshi-adapters/build/test-results/test")).is_dir(), "the project's tests ran");
}

/// A Maven parent whose version an older bitx tagged with its modules' files in it (its first tag read its files
/// before bit.lock listed the modules), imported with a module: those files aren't written - they're the modules' -
/// so the modules go under the parent component's folder as ever, status is clean, and bitx and Maven build them.
#[test]
fn a_maven_parent_exported_with_its_modules_files_imports_its_modules_in_place() {
    if !common::require("mvn", common::has("mvn")) {
        return;
    }
    let h = maven_repo();
    // (that version's shape: a module hidden from discovery - a pom that doesn't parse is no module - while the parent
    // is tagged, its files then the module's too)
    let modules = ["datatypes"];
    let poms: Vec<String> = modules.iter().map(|m| h.read(&format!("{m}/pom.xml"))).collect();
    for (m, pom) in modules.iter().zip(&poms) {
        h.write(&format!("{m}/pom.xml"), &format!("not xml\n{pom}"));
    }
    h.bit("tag -m first --skip-build");
    let parse = |out: String| -> serde_json::Value { serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap() };
    let comp = parse(h.bit(&format!("cat-component {R}/acme-modules-java8")));
    let v = parse(h.bit(&format!("cat-object {}", comp["head"].as_str().unwrap())));
    let files: Vec<&str> = v["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str()).collect();
    assert!(files.contains(&"datatypes/pom.xml") && files.contains(&"datatypes/src/main/java/com/acme/dt/Types.java"), "the parent's version holds its modules' files: {files:?}");
    // the module back, at the parent's version, tagged without it
    let version = h.read("pom.xml").split("<version>").nth(1).and_then(|v| v.split("</version>").next()).unwrap().to_string();
    for (m, pom) in modules.iter().zip(&poms) {
        h.write(&format!("{m}/pom.xml"), &pom.replace("<version>2.19.0</version></parent>", &format!("<version>{version}</version></parent>")));
    }
    let out = h.bit(&format!("tag {R}/acme-datatypes --skip-auto-tag -m module --skip-build"));
    assert!(out.contains("acme-datatypes") && !out.contains("acme-modules-java8 "), "{out}");
    export(&h);
    let (b, out) = import_fresh(&h, &["acme-modules-java8", "acme-datatypes"]);
    let parent = format!("{R}/acme-modules-java8");
    assert_eq!(b.read(&format!("{parent}/datatypes/pom.xml")), h.read("datatypes/pom.xml"), "the module under its parent, not the parent's copy of it:\n{out}");
    assert_eq!(b.read(&format!("{parent}/parameter-names/pom.xml")), h.read("parameter-names/pom.xml"), "{out}");
    assert!(!b.path(&format!("{R}/acme-datatypes")).exists() && !b.path(&format!("{R}/pom.xml")).exists(), "{out}");
    assert_clean(&b, &out);
    let r = b.run("build --unmodified");
    assert!(r.ok, "bitx build failed:\n{}\n{out}", r.out);
    run_ok(&b.ws, "mvn", &["-q", "-B", "test"]);
}

fn lock_versions(h: &Helper) -> serde_json::Value {
    let lock = h.read("bit.lock");
    serde_json::from_str::<serde_json::Value>(&lock[lock.find('{').unwrap()..]).unwrap()["components"].clone()
}

fn version_files(h: &Helper, id: &str) -> Vec<String> {
    let parse = |out: String| -> serde_json::Value { serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap() };
    let comp = parse(h.bit(&format!("cat-component {R}/{id}")));
    let v = parse(h.bit(&format!("cat-object {}", comp["head"].as_str().unwrap())));
    v["files"].as_array().unwrap().iter().filter_map(|f| f["relativePath"].as_str().map(String::from)).collect()
}

/// A Maven build with an intermediate aggregator that isn't a component (`services`, a `pom` between the root and its
/// module `billing`): the root's version has its pom (it's the root's), never billing's files; status is clean after
/// the tag; and imported fresh with billing, the intermediate pom comes with the root and billing goes under the root
/// at its path there - its parent chain resolving to the root component's poms - so bitx and Maven build and test it.
#[test]
fn a_module_under_an_intermediate_aggregator_imports_under_the_root() {
    if !common::require("mvn", common::has("mvn")) {
        return;
    }
    let p = "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion>";
    let h = repository(&[
        ("pom.xml", &format!("{p}\n  <groupId>com.acme</groupId>\n  <artifactId>shop</artifactId>\n  <version>1.0.0</version>\n  <packaging>pom</packaging>\n  <properties><maven.compiler.release>17</maven.compiler.release><project.build.sourceEncoding>UTF-8</project.build.sourceEncoding></properties>\n  <modules>\n    <module>services</module>\n  </modules>\n  <dependencyManagement><dependencies><dependency><groupId>org.junit.jupiter</groupId><artifactId>junit-jupiter</artifactId><version>5.10.2</version></dependency></dependencies></dependencyManagement>\n  <build><plugins><plugin><groupId>org.apache.maven.plugins</groupId><artifactId>maven-surefire-plugin</artifactId><version>3.2.5</version></plugin></plugins></build>\n</project>\n")),
        ("services/pom.xml", &format!("{p}\n  <parent><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version></parent>\n  <artifactId>services</artifactId>\n  <packaging>pom</packaging>\n  <modules>\n    <module>billing</module>\n  </modules>\n</project>\n")),
        ("services/billing/pom.xml", &format!("{p}\n  <parent><groupId>com.acme</groupId><artifactId>services</artifactId><version>1.0.0</version></parent>\n  <artifactId>billing</artifactId>\n  <dependencies>\n    <dependency><groupId>org.junit.jupiter</groupId><artifactId>junit-jupiter</artifactId><scope>test</scope></dependency>\n  </dependencies>\n</project>\n")),
        ("services/billing/src/main/java/com/acme/billing/Billing.java", "package com.acme.billing;\n\npublic final class Billing {\n  public static int total(int a, int b) { return a + b; }\n}\n"),
        ("services/billing/src/test/java/com/acme/billing/BillingTest.java", "package com.acme.billing;\n\nimport static org.junit.jupiter.api.Assertions.assertEquals;\n\nimport org.junit.jupiter.api.Test;\n\nclass BillingTest {\n  @Test\n  void totals() { assertEquals(3, Billing.total(1, 2)); }\n}\n"),
        (".gitignore", "target\n"),
    ]);
    h.bit("tag -m first --skip-build");
    let status = h.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified"), "clean after the tag:\n{status}");
    let files = version_files(&h, "shop");
    assert!(files.contains(&"services/pom.xml".to_string()) && !files.iter().any(|f| f.starts_with("services/billing/")), "{files:?}");
    export(&h);
    let (b, out) = import_fresh(&h, &["shop", "billing"]);
    let root = format!("{R}/shop");
    assert_eq!(b.read(&format!("{root}/services/pom.xml")), h.read("services/pom.xml"), "the intermediate pom with the root:\n{out}");
    assert_eq!(b.read(&format!("{root}/services/billing/pom.xml")), h.read("services/billing/pom.xml"), "the module under the root, at its path there:\n{out}");
    assert_clean(&b, &out);
    let r = b.run("build --unmodified");
    assert!(r.ok, "bitx build failed:\n{}\n{out}", r.out);
    run_ok(&b.ws, "mvn", &["-q", "-B", "test"]);
    assert!(b.path(&format!("{root}/services/billing/target/surefire-reports")).is_dir(), "the module's tests ran");
}

/// A root crate whose workspace excludes a crate under its members' glob (`members = ["crates/*"]`, `exclude =
/// ["crates/legacy"]`): the excluded crate is no component - its files are the root's, in its version, written with
/// it on import, and status is clean on both sides.
#[test]
fn a_crate_its_workspace_excludes_stays_the_roots() {
    let h = repository(&[
        ("Cargo.toml", "[package]\nname = \"app\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/legacy\"]\n"),
        ("src/main.rs", "fn main() {}\n"),
        ("crates/util/Cargo.toml", "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        ("crates/util/src/lib.rs", "pub fn one() -> u32 { 1 }\n"),
        ("crates/legacy/Cargo.toml", "[package]\nname = \"legacy\"\nversion = \"0.0.1\"\nedition = \"2021\"\n"),
        ("crates/legacy/src/lib.rs", "pub fn old() -> u32 { 0 }\n"),
        (".gitignore", "target\n"),
    ]);
    // a Rust repository has no package.json at its root (the case's `init --bitmap` wrote one)
    h.remove("package.json");
    git(&h, &["commit", "-qam", "no package.json"]);
    h.bit("tag -m first --skip-build");
    let status = h.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified"), "clean after the tag:\n{status}");
    let files = version_files(&h, "app");
    assert!(files.contains(&"crates/legacy/Cargo.toml".to_string()) && files.contains(&"crates/legacy/src/lib.rs".to_string()) && !files.iter().any(|f| f.starts_with("crates/util/")), "{files:?}");
    export(&h);
    let (b, out) = import_fresh(&h, &["app"]);
    assert_eq!(b.read(&format!("{R}/app/crates/legacy/src/lib.rs")), h.read("crates/legacy/src/lib.rs"), "the excluded crate with the root:\n{out}");
    let status = b.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified") && !status.contains("removed"), "{status}\n{out}");
}

/// A Java root tagged before bitx read its version from its pom (0.0.1, its modules from the pom's 2.19.0 - the pom
/// never written: they were never one version): the next tag of all three moves them to one version, the highest of
/// theirs, writes it to the pom and the modules' <parent>, and says once that the root's versions so far were on
/// another line; the tag after continues in lockstep.
#[test]
fn a_java_root_tagged_on_its_own_line_rejoins_its_modules() {
    let h = maven_repo();
    h.bit(&format!("tag {R}/acme-modules-java8@0.0.1 {R}/acme-datatypes {R}/acme-module-parameter-names -m first --skip-build"));
    let v = lock_versions(&h);
    assert_eq!((v["."]["version"].as_str(), v["datatypes"]["version"].as_str()), (Some("0.0.1"), Some("2.19.1")), "{v}");
    assert!(h.read("pom.xml").contains("<version>2.19.0</version>"), "{}", h.read("pom.xml"));
    let out = h.bit("tag -m second --skip-build --unmodified");
    let v = lock_versions(&h);
    for dir in [".", "datatypes", "parameter-names"] {
        assert_eq!(v[dir]["version"], "2.19.2", "{v}\n{out}");
    }
    assert!(out.contains("aren't its build's") && out.contains("0.0.1"), "said:\n{out}");
    assert!(h.read("pom.xml").contains("<version>2.19.2</version>") && h.read("datatypes/pom.xml").contains("<version>2.19.2</version></parent>"), "{out}");
    let out = h.bit("tag -m third --skip-build --unmodified");
    let v = lock_versions(&h);
    for dir in [".", "datatypes", "parameter-names"] {
        assert_eq!(v[dir]["version"], "2.19.3", "{v}\n{out}");
    }
    assert!(!out.contains("aren't its build's"), "said once:\n{out}");
    assert!(h.read("pom.xml").contains("<version>2.19.3</version>") && h.read("parameter-names/pom.xml").contains("<version>2.19.3</version></parent>"), "{out}");
}

/// A version's component dependencies (`id@version`) of one field, `dependencies` or `devDependencies`.
fn version_deps(h: &Helper, id: &str, field: &str) -> (Vec<String>, serde_json::Value) {
    let parse = |out: String| -> serde_json::Value { serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap() };
    let comp = parse(h.bit(&format!("cat-component {id}")));
    let v = parse(h.bit(&format!("cat-object {}", comp["head"].as_str().unwrap())));
    let deps = v[field].as_array().unwrap().iter().map(|d| format!("{}/{}@{}", d["id"]["scope"].as_str().unwrap_or_default(), d["id"]["name"].as_str().unwrap(), d["id"]["version"].as_str().unwrap_or_default())).collect();
    (deps, v)
}

/// The version `id` has in this workspace's .bitmap.
fn bitmap_version(h: &Helper, name: &str) -> String {
    let map = h.read(".bitmap");
    let map: serde_json::Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
    map[name]["version"].as_str().unwrap_or_else(|| panic!("{name}: {map}")).to_string()
}

/// Crates depending on other crates of their workspace by path record them as component dependencies, as Python
/// projects and Java modules do: at the version the same tag gives them, a dev-dependency as a dev dependency, a
/// registry crate as no component. Status stays clean after the tag, a crate's tag moves its dependents to it, and a
/// fresh import of the dependent alone resolves its dependencies to their exported versions.
#[test]
fn a_crates_version_records_the_workspace_crates_it_depends_on() {
    let h = Helper::with_remote(R);
    h.write("Cargo.toml", "[workspace]\nmembers = [\"app\", \"crates/util\", \"crates/testkit\"]\nresolver = \"2\"\n");
    h.write("app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\nutil = { version = \"0.1\", path = \"../crates/util\" }\nserde = \"1\"\n\n[dev-dependencies]\ntestkit = { path = \"../crates/testkit\" }\n");
    h.write("app/src/lib.rs", "pub fn two() -> i32 { util::one() * 2 }\n");
    h.write("crates/util/Cargo.toml", "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    h.write("crates/util/src/lib.rs", "pub fn one() -> i32 { 1 }\n");
    h.write("crates/testkit/Cargo.toml", "[package]\nname = \"testkit\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    h.write("crates/testkit/src/lib.rs", "pub fn check() {}\n");
    for d in ["app", "crates/util", "crates/testkit"] {
        h.bit(&format!("add {d} --main src/lib.rs"));
    }
    h.bit("tag -m first --skip-build");
    let (util, testkit) = (bitmap_version(&h, "util"), bitmap_version(&h, "testkit"));
    let (deps, v) = version_deps(&h, &format!("{R}/app"), "dependencies");
    assert_eq!(deps, vec![format!("{R}/util@{util}")], "{v}");
    let (dev, _) = version_deps(&h, &format!("{R}/app"), "devDependencies");
    assert_eq!(dev, vec![format!("{R}/testkit@{testkit}")], "{v}");
    assert!(v["packageDependencies"].as_object().is_none_or(|p| !p.contains_key("util")), "{v}");
    let dr = v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.dependencies/dependency-resolver").unwrap_or_else(|| panic!("{v}"));
    let listed = dr["data"]["dependencies"].as_array().unwrap();
    let util_dep = listed.iter().find(|d| d["componentId"]["name"] == "util").unwrap_or_else(|| panic!("{}", dr["data"]));
    assert_eq!((util_dep["version"].as_str(), util_dep["lifecycle"].as_str()), (Some(util.as_str()), Some("runtime")), "{}", dr["data"]);
    let testkit_dep = listed.iter().find(|d| d["componentId"]["name"] == "testkit").unwrap_or_else(|| panic!("{}", dr["data"]));
    assert_eq!(testkit_dep["lifecycle"], "dev", "{}", dr["data"]);
    let status = h.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified") && !status.contains("DEPENDENCY UPDATES"), "clean after the tag:\n{status}");
    // util changed: its tag moves app, which depends on it, to its new version
    h.write("crates/util/src/lib.rs", "pub fn one() -> i32 { 2 - 1 }\n");
    h.bit("tag -m util --skip-build");
    let util2 = bitmap_version(&h, "util");
    assert_ne!(util2, util);
    let (deps, v) = version_deps(&h, &format!("{R}/app"), "dependencies");
    assert_eq!(deps, vec![format!("{R}/util@{util2}")], "{v}");
    let status = h.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified") && !status.contains("DEPENDENCY UPDATES"), "clean after the second tag:\n{status}");
    export(&h);
    // app alone imported elsewhere: its dependencies come with it, at the versions exported
    let b = h.another_workspace("consumer", "acme.consumer");
    let out = b.bit(&format!("import {R}/app -x"));
    let (deps, v) = version_deps(&b, &format!("{R}/app"), "dependencies");
    assert_eq!(deps, vec![format!("{R}/util@{util2}")], "{v}\n{out}");
    let parse = |out: String| -> serde_json::Value { serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap() };
    let dep = parse(b.bit(&format!("cat-component {R}/util")));
    assert!(dep["versions"].get(util2.as_str()).is_some(), "util@{util2} in the consumer's scope:\n{dep}\n{out}");
    let status = b.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified") && !status.contains("DEPENDENCY UPDATES") && !status.contains("issue"), "{status}\n{out}");
}

/// Rewrite a JSON object of the local scope (in place, under its hash) with `edit`.
fn edit_local_object(h: &Helper, hash: &str, edit: impl FnOnce(&mut serde_json::Value)) {
    edit_object_in(&h.ws.join(".bit").join("objects"), hash, edit)
}

/// Rewrite a JSON object of the scope whose objects are in `objects` (in place, under its hash) with `edit`.
fn edit_object_in(objects: &std::path::Path, hash: &str, edit: impl FnOnce(&mut serde_json::Value)) {
    use std::io::{Read, Write};
    let path = objects.join(&hash[..2]).join(&hash[2..]);
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(std::fs::File::open(&path).unwrap()).read_to_end(&mut raw).unwrap();
    let nul = raw.iter().position(|b| *b == 0).unwrap();
    let kind = String::from_utf8(raw[..nul].to_vec()).unwrap().split(' ').next().unwrap().to_string();
    let mut value: serde_json::Value = serde_json::from_slice(&raw[nul + 1..]).unwrap();
    edit(&mut value);
    let body = serde_json::to_string(&value).unwrap();
    let mut out = format!("{kind} {hash} {}\0", body.encode_utf16().count()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&out).unwrap();
    std::fs::write(&path, enc.finish().unwrap()).unwrap();
}

/// Two crates, `app` depending on `util` by its version only: `deps` is app's dependency on util, `root_extra` added to
/// the root Cargo.toml.
fn app_and_util(deps: &str, root_extra: &str) -> Helper {
    let h = Helper::with_remote(R);
    h.write("Cargo.toml", &format!("[workspace]\nmembers = [\"app\", \"crates/util\"]\nresolver = \"2\"\n{root_extra}"));
    h.write("app/Cargo.toml", &format!("[package]\nname = \"app\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\n{deps}\n"));
    h.write("app/src/lib.rs", "pub fn two() -> i32 { util::one() * 2 }\n");
    h.write("crates/util/Cargo.toml", "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    h.write("crates/util/src/lib.rs", "pub fn one() -> i32 { 1 }\n");
    h.bit("add app --main src/lib.rs");
    h.bit("add crates/util --main src/lib.rs");
    h
}

fn assert_unmodified(h: &Helper, why: &str) {
    let status = h.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified") && !status.contains("DEPENDENCY UPDATES"), "{why}:\n{status}");
}

/// A crate's version recorded as bitx recorded crates before it recorded their component dependencies (none, and no
/// `manifestDependencies` mark) isn't modified only because they're recorded now, while its files are the ones it
/// recorded. Its dependency's tag still takes it along (auto-tag), and that version records the dependency.
#[test]
fn a_crate_recorded_before_component_dependencies_stays_unmodified_and_its_auto_tag_records_them() {
    let h = app_and_util("util = { version = \"0.1\", path = \"../crates/util\" }", "");
    h.bit("tag -m first --skip-build");
    let (deps, v) = version_deps(&h, &format!("{R}/app"), "dependencies");
    assert_eq!(deps.len(), 1, "{v}");
    assert_eq!(v["extensions"].as_array().unwrap().iter().find(|e| e["name"] == "teambit.dependencies/dependency-resolver").unwrap()["data"]["manifestDependencies"], true, "{v}");
    // app's version as beta.7 recorded it
    let parse = |out: String| -> serde_json::Value { serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap() };
    let head = parse(h.bit(&format!("cat-component {R}/app")))["head"].as_str().unwrap().to_string();
    edit_local_object(&h, &head, |v| {
        v["dependencies"] = serde_json::json!([]);
        v["flattenedDependencies"].as_array_mut().unwrap().retain(|d| d["name"] != "util");
        let dr = v["extensions"].as_array_mut().unwrap().iter_mut().find(|e| e["name"] == "teambit.dependencies/dependency-resolver").unwrap();
        dr["data"].as_object_mut().unwrap().remove("manifestDependencies");
        dr["data"]["dependencies"].as_array_mut().unwrap().retain(|d| d["componentId"]["name"] != "util");
    });
    assert!(version_deps(&h, &format!("{R}/app"), "dependencies").0.is_empty());
    assert_unmodified(&h, "app as recorded");
    // util changed: its tag takes app along, and app's new version records util at its new version
    h.write("crates/util/src/lib.rs", "pub fn one() -> i32 { 2 - 1 }\n");
    h.bit("tag -m util --skip-build");
    let (deps, v) = version_deps(&h, &format!("{R}/app"), "dependencies");
    assert_eq!(deps, vec![format!("{R}/util@{}", bitmap_version(&h, "util"))], "the auto-tag records util:\n{v}");
    assert_unmodified(&h, "clean after the tag");
}

/// A crate whose version recorded no component dependency, then made to depend on a workspace crate by the root
/// Cargo.toml alone - `[workspace.dependencies]` moved from the registry to the crate's path, or a `[patch.crates-io]`
/// path - is modified, and its tag records the dependency.
#[test]
fn a_root_manifest_making_a_crate_depend_on_a_workspace_crate_is_a_change() {
    for (deps, root, edit) in [
        ("util = { workspace = true }", "\n[workspace.dependencies]\nutil = { version = \"0.1.0\" }\n", ("{ version = \"0.1.0\" }", "{ version = \"0.1.0\", path = \"crates/util\" }")),
        ("util = \"0.1\"", "", ("resolver = \"2\"\n", "resolver = \"2\"\n\n[patch.crates-io]\nutil = { path = \"crates/util\" }\n")),
    ] {
        let h = app_and_util(deps, root);
        h.bit("tag -m first --skip-build");
        let (none, v) = version_deps(&h, &format!("{R}/app"), "dependencies");
        assert!(none.is_empty(), "util from the registry: {v}");
        assert_unmodified(&h, "clean after the tag");
        h.write("Cargo.toml", &h.read("Cargo.toml").replace(edit.0, edit.1));
        let status = h.bit("status");
        assert!(status.contains("DEPENDENCY UPDATES") && status.contains(&format!("+{R}/util@")), "{deps} → {}:\n{status}", edit.1);
        h.bit("tag -m path --skip-build");
        let (deps, v) = version_deps(&h, &format!("{R}/app"), "dependencies");
        assert_eq!(deps, vec![format!("{R}/util@{}", bitmap_version(&h, "util"))], "{v}");
        assert_unmodified(&h, "clean after the second tag");
    }
}

/// Tokio's layout: crates depending on one another by version, the root's `[patch.crates-io]` pointing them at the
/// workspace's crates. A crate imported elsewhere with its dependency gets the patch in the importing workspace's root,
/// pointed at the dependency's folder there: status is clean (its component dependency reads as recorded) and Cargo
/// builds it with the imported crate, not crates.io's.
#[test]
fn an_imported_crate_keeps_its_repositorys_patch_onto_the_crates_it_depends_on() {
    let h = app_and_util("util = \"0.1\"", "\n[patch.crates-io]\nutil = { path = \"crates/util\" }\n");
    h.bit("tag -m first --skip-build");
    let (deps, v) = version_deps(&h, &format!("{R}/app"), "dependencies");
    assert_eq!(deps, vec![format!("{R}/util@{}", bitmap_version(&h, "util"))], "{v}");
    export(&h);
    let b = h.another_workspace("consumer", "acme.consumer");
    let out = b.bit(&format!("import {R}/app -x"));
    let util_dir = {
        let map = b.read(".bitmap");
        let map: serde_json::Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
        map["util"]["rootDir"].as_str().unwrap_or_else(|| panic!("util brought along:\n{map}\n{out}")).to_string()
    };
    let root = b.read("Cargo.toml");
    assert!(root.contains(&format!("[patch.crates-io]\nutil = {{ path = \"{util_dir}\" }}")), "{root}\n{out}");
    let status = b.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified") && !status.contains("DEPENDENCY UPDATES") && !status.contains("issue"), "{status}\n{out}");
    if !has("cargo") {
        eprintln!("skipped the build: no cargo on this machine");
        return;
    }
    let meta = Command::new("cargo").args(["metadata", "--format-version", "1", "--offline"]).current_dir(&b.ws).envs(toolchain_env()).output().unwrap();
    assert!(meta.status.success(), "{}", String::from_utf8_lossy(&meta.stderr));
    let meta: serde_json::Value = serde_json::from_slice(&meta.stdout).unwrap();
    let util = meta["packages"].as_array().unwrap().iter().find(|p| p["name"] == "util").unwrap_or_else(|| panic!("{meta}"));
    assert!(util["source"].is_null() && util["manifest_path"].as_str().unwrap().replace('\\', "/").contains(&util_dir), "util from its folder here: {util}");
    run_ok(&b.ws, "cargo", &["build", "-q", "--offline", "-j", "2"]);
}

/// A crate depending on another from a git repository, the root patching that repository onto the workspace's crate
/// (`[patch."<url>"]`, the URL written another way than the dependency's: Cargo compares them canonically): the
/// dependency is a component dependency, and importing the crate into a workspace whose root Cargo.toml has comments
/// adds the patch as text under its quoted URL - every comment kept, byte for byte - status is clean, and importing
/// again changes nothing.
#[test]
fn an_imported_crates_git_patch_is_added_to_a_commented_root_as_text() {
    let url = "file:///srv/git/Util.git";
    let h = app_and_util("util = { git = \"file:///srv/git/Util\" }", &format!("\n[patch.\"{url}\"]\nutil = {{ path = \"crates/util\" }}\n"));
    // (the lock as Cargo writes it: util patched to its path - no git source; the repository needn't be reachable)
    h.write("Cargo.lock", "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"1.0.0\"\ndependencies = [\n \"util\",\n]\n\n[[package]]\nname = \"util\"\nversion = \"0.1.0\"\n");
    h.bit("tag -m first --skip-build");
    let (deps, v) = version_deps(&h, &format!("{R}/app"), "dependencies");
    assert_eq!(deps, vec![format!("{R}/util@{}", bitmap_version(&h, "util"))], "{v}");
    export(&h);
    let b = h.another_workspace("consumer", "acme.consumer");
    let root = "# the consumer's workspace\n[workspace]\n# its crates\nmembers = []\nresolver = \"2\" # the 2021 resolver\n\n[profile.release] # small binaries\nopt-level = \"z\"\n";
    b.write("Cargo.toml", root);
    let out = b.bit(&format!("import {R}/app -x"));
    let util_dir = {
        let map = b.read(".bitmap");
        let map: serde_json::Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
        map["util"]["rootDir"].as_str().unwrap_or_else(|| panic!("util brought along:\n{map}\n{out}")).to_string()
    };
    let after = b.read("Cargo.toml");
    for line in root.lines().filter(|l| l.contains('#')) {
        assert!(after.lines().any(|l| l == line), "comment line kept: {line:?}\n{after}");
    }
    assert!(after.contains("[profile.release] # small binaries\nopt-level = \"z\"\n"), "{after}");
    assert!(after.contains(&format!("[patch.\"{url}\"]\nutil = {{ path = \"{util_dir}\" }}\n")), "the patch as text:\n{after}\n{out}");
    let status = b.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified") && !status.contains("DEPENDENCY UPDATES") && !status.contains("issue"), "{status}\n{out}");
    let again = b.bit(&format!("import {R}/app -x"));
    assert_eq!(b.read("Cargo.toml"), after, "importing again changes nothing:\n{again}");
    let status = b.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified") && !status.contains("DEPENDENCY UPDATES") && !status.contains("issue"), "{status}\n{again}");
}

/// A crate whose version has no dependency graph - no Cargo.lock, and cargo can't resolve one (a git dependency that
/// can't be reached) - says so at the tag; imported elsewhere, it brings the crates its Version records as component
/// dependencies along (placed where its path dependency has them), status is clean, and importing again changes
/// nothing.
#[test]
fn an_imported_crate_without_a_graph_brings_its_recorded_dependencies() {
    let h = app_and_util("util = { version = \"0.1\", path = \"../crates/util\" }\ngone = { git = \"file:///nonexistent/bitx-e2e/gone\" }", "");
    let r = h.run("tag -m first --skip-build");
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("no Cargo.lock, and cargo couldn't resolve one") && r.out.contains("record no dependency graph"), "said at the tag:\n{}", r.out);
    let (deps, v) = version_deps(&h, &format!("{R}/app"), "dependencies");
    assert_eq!(deps, vec![format!("{R}/util@{}", bitmap_version(&h, "util"))], "{v}");
    assert!(v.get("dependenciesGraphRef").is_none_or(|g| g.is_null()), "no graph: {v}");
    export(&h);
    let b = h.another_workspace("consumer", "acme.consumer");
    let out = b.bit(&format!("import {R}/app -x"));
    let map = b.read(".bitmap");
    let parsed: serde_json::Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
    let util_dir = parsed["util"]["rootDir"].as_str().unwrap_or_else(|| panic!("util brought along:\n{parsed}\n{out}")).to_string();
    let app_dir = parsed["app"]["rootDir"].as_str().unwrap().to_string();
    // (where app's `../crates/util` has it)
    assert!(b.ws.join(&app_dir).join("../crates/util/Cargo.toml").is_file(), "util at app's path dependency ({util_dir}):\n{out}");
    let clean = |b: &Helper, why: &str| {
        let status = b.bit("status");
        assert!(!status.contains("CHANGED") && !status.contains("modified") && !status.contains("DEPENDENCY UPDATES") && !status.contains("issue"), "{why}:\n{status}");
    };
    clean(&b, &out);
    let (root, bitmap) = (b.read("Cargo.toml"), b.read(".bitmap"));
    let again = b.run(&format!("import {R}/app -x"));
    assert!(again.ok, "{}", again.out);
    assert_eq!((b.read("Cargo.toml"), b.read(".bitmap")), (root, bitmap), "importing again changes nothing:\n{}", again.out);
    clean(&b, &again.out);
}

/// A crate imported with its repository's `[patch.crates-io]` into a workspace whose root Cargo.toml has CRLF line
/// endings and, before its own `[patch.crates-io]`, a multi-line string with that header in it: the patch goes into the
/// real table, the file stays CRLF throughout, and status is clean.
#[test]
fn an_imported_crates_patch_keeps_a_crlf_root_and_skips_strings() {
    let h = app_and_util("util = \"0.1\"", "\n[patch.crates-io]\nutil = { path = \"crates/util\" }\n");
    h.write("Cargo.lock", "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"1.0.0\"\ndependencies = [\n \"util\",\n]\n\n[[package]]\nname = \"util\"\nversion = \"0.1.0\"\n");
    h.bit("tag -m first --skip-build");
    export(&h);
    let b = h.another_workspace("consumer", "acme.consumer");
    let root = "# the consumer's workspace\r\n[workspace]\r\nmembers = []\r\nresolver = \"2\"\r\n\r\n[workspace.metadata.notes]\r\ntext = \"\"\"\r\n[patch.crates-io]\r\nnot a table\r\n\"\"\"\r\n\r\n[patch.crates-io] # ours\r\n";
    b.write("Cargo.toml", root);
    let out = b.bit(&format!("import {R}/app -x"));
    let map = b.read(".bitmap");
    let util_dir = serde_json::from_str::<serde_json::Value>(&map[map.find('{').unwrap()..]).unwrap()["util"]["rootDir"].as_str().unwrap_or_else(|| panic!("{map}\n{out}")).to_string();
    let after = b.read("Cargo.toml");
    assert!(after.contains(&format!("[patch.crates-io] # ours\r\nutil = {{ path = \"{util_dir}\" }}\r\n")), "into the real table:\n{after:?}\n{out}");
    assert!(after.contains("text = \"\"\"\r\n[patch.crates-io]\r\nnot a table\r\n\"\"\"\r\n"), "{after:?}");
    assert!(!after.replace("\r\n", "").contains('\n'), "CRLF throughout:\n{after:?}");
    let status = b.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified") && !status.contains("DEPENDENCY UPDATES") && !status.contains("issue"), "{status}\n{out}");
}

/// A crate tagged without a graph (an unreachable git dependency) depending on one tagged with a graph, which depends
/// on a third: importing the first brings both others - the second for the first's recorded dependency, the third from
/// the second's graph - and status is clean.
#[test]
fn recorded_and_graph_dependencies_are_brought_together() {
    let h = Helper::with_remote(R);
    h.write("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\nresolver = \"2\"\n");
    for (name, dep) in [("a", "b = { path = \"../b\" }\n"), ("b", "c = { path = \"../c\" }\n"), ("c", "")] {
        h.write(&format!("{name}/Cargo.toml"), &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{dep}"));
        h.write(&format!("{name}/src/lib.rs"), "pub fn f() {}\n");
        h.bit(&format!("add {name} --main src/lib.rs"));
    }
    h.bit("tag -m first --skip-build");
    let parse = |out: String| -> serde_json::Value { serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap() };
    let head = |id: &str| parse(h.bit(&format!("cat-object {}", parse(h.bit(&format!("cat-component {R}/{id}")))["head"].as_str().unwrap())));
    if !has("cargo") {
        eprintln!("skipped: no cargo on this machine (the graphs come from a lock cargo resolves)");
        return;
    }
    for id in ["a", "b", "c"] {
        assert!(head(id)["dependenciesGraphRef"].is_string(), "{id} tagged with a graph: {}", head(id));
    }
    // a, tagged again without a graph
    h.write("a/Cargo.toml", &h.read("a/Cargo.toml").replace("[dependencies]\n", "[dependencies]\ngone = { git = \"file:///nonexistent/bitx-e2e/gone\" }\n"));
    let r = h.run("tag -m gone --skip-build");
    // (the warning names the crates tagged, not the workspace's others)
    assert!(r.ok && r.out.contains("the versions of a record no dependency graph"), "{}", r.out);
    let a = head("a");
    assert!(a.get("dependenciesGraphRef").is_none_or(|g| g.is_null()) && a["dependencies"].to_string().contains("\"b\""), "{a}");
    export(&h);
    let b = h.another_workspace("consumer", "acme.consumer");
    let out = b.bit(&format!("import {R}/a -x"));
    let map = b.read(".bitmap");
    let map: serde_json::Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
    assert!(map["b"]["rootDir"].is_string() && map["c"]["rootDir"].is_string(), "b and c brought:\n{map}\n{out}");
    let status = b.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified") && !status.contains("DEPENDENCY UPDATES") && !status.contains("issue"), "{status}\n{out}");
}

/// Crates without graphs (the workspace unresolvable: an unreachable git dependency, no lock), a brought crate with a
/// dev-dependency: Cargo resolves every member's dev-dependencies, so importing the first brings the dev dependency of
/// the one it depends on too, and status is clean.
#[test]
fn a_brought_crates_recorded_dev_dependencies_come_too() {
    let h = Helper::with_remote(R);
    h.write("Cargo.toml", "[workspace]\nmembers = [\"crates/app\", \"libs/util\", \"libs/core\", \"libs/testkit\"]\nresolver = \"2\"\n");
    let krate = |dir: &str, name: &str, deps: &str| {
        h.write(&format!("{dir}/Cargo.toml"), &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n{deps}"));
        h.write(&format!("{dir}/src/lib.rs"), "pub fn f() {}\n");
        h.bit(&format!("add {dir} --main src/lib.rs"));
    };
    krate("crates/app", "app", "[dependencies]\nutil = { path = \"../../libs/util\" }\ngone = { git = \"file:///nonexistent/bitx-e2e/gone\" }\n");
    krate("libs/util", "util", "[dependencies]\ncore = { path = \"../core\" }\n\n[dev-dependencies]\ntestkit = { path = \"../testkit\" }\n");
    krate("libs/core", "core", "");
    krate("libs/testkit", "testkit", "");
    h.bit("tag -m first --skip-build");
    let (dev, v) = version_deps(&h, &format!("{R}/util"), "devDependencies");
    assert_eq!(dev, vec![format!("{R}/testkit@{}", bitmap_version(&h, "testkit"))], "{v}");
    assert!(v.get("dependenciesGraphRef").is_none_or(|g| g.is_null()), "no graph: {v}");
    export(&h);
    let b = h.another_workspace("consumer", "acme.consumer");
    let out = b.bit(&format!("import {R}/app -x"));
    let map = b.read(".bitmap");
    let map: serde_json::Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
    for id in ["app", "util", "core", "testkit"] {
        assert!(map[id]["rootDir"].is_string(), "{id} brought:\n{map}\n{out}");
    }
    let status = b.bit("status");
    assert!(!status.contains("CHANGED") && !status.contains("modified") && !status.contains("DEPENDENCY UPDATES") && !status.contains("issue"), "{status}\n{out}");
}

/// A recorded dependency that can't be had (here: one the scope doesn't have) is said, and the import goes on: the
/// crate and its other dependencies come.
#[test]
fn a_recorded_dependency_that_cant_be_fetched_is_a_note() {
    let h = app_and_util("util = { version = \"0.1\", path = \"../crates/util\" }\ngone = { git = \"file:///nonexistent/bitx-e2e/gone\" }", "");
    h.bit("tag -m first --skip-build");
    export(&h);
    // app's version in the remote, recording a dependency the remote doesn't have
    let parse = |out: String| -> serde_json::Value { serde_json::from_str(&out[out.find('{').unwrap()..]).unwrap() };
    let head = parse(h.bit(&format!("cat-component {R}/app")))["head"].as_str().unwrap().to_string();
    let remote = h.root.join(R);
    let objects = [remote.join("objects"), remote.join(".bit").join("objects")].into_iter().find(|d| d.join(&head[..2]).join(&head[2..]).is_file()).unwrap_or_else(|| panic!("app's version in {}", remote.display()));
    edit_object_in(&objects, &head, |v| {
        v["dependencies"].as_array_mut().unwrap().push(serde_json::json!({ "id": { "scope": R, "name": "ghost", "version": "0.0.1" }, "relativePaths": [] }));
    });
    let b = h.another_workspace("consumer", "acme.consumer");
    let r = b.run(&format!("import {R}/app -x"));
    assert!(r.ok, "the import goes on:\n{}", r.out);
    assert!(r.out.contains(&format!("couldn't import {R}/ghost@0.0.1")), "said:\n{}", r.out);
    let map = b.read(".bitmap");
    let map: serde_json::Value = serde_json::from_str(&map[map.find('{').unwrap()..]).unwrap();
    assert!(map["app"]["rootDir"].is_string() && map["util"]["rootDir"].is_string() && map.get("ghost").is_none(), "{map}\n{}", r.out);
}

/// A uv workspace as uv's docs lay one out: a virtual root (`[tool.uv] package = false`, no build system) whose dev
/// group has pytest (and a member, as a root's group may name one), a `lint` group uv doesn't install by default, and
/// three members under `packages/`, each depending on the ones before through
/// `[tool.uv.sources] … = { workspace = true }`, each with its tests. Locked by `uv lock` (None without uv, or when it
/// can't lock - offline), tagged and exported.
pub(crate) fn uv_workspace() -> Option<Helper> {
    if !common::require("uv", common::has("uv")) {
        return None;
    }
    let member = |name: &str, deps: &[&str]| {
        let list: Vec<String> = deps.iter().map(|d| format!("\"{d}\"")).collect();
        let sources: String = deps.iter().map(|d| format!("{d} = {{ workspace = true }}\n")).collect();
        let module = name.replace('-', "_");
        format!("[project]\nname = \"{name}\"\nversion = \"1.0.0\"\nrequires-python = \">=3.9\"\ndependencies = [{}]\n\n[build-system]\nrequires = [\"hatchling\"]\nbuild-backend = \"hatchling.build\"\n\n[tool.hatch.build.targets.wheel]\npackages = [\"src/{module}\"]\n{}", list.join(", "), if sources.is_empty() { String::new() } else { format!("\n[tool.uv.sources]\n{sources}") })
    };
    let money = member("acme-money", &[]);
    let tax = member("acme-tax", &["acme-money"]);
    let invoice = member("acme-invoice", &["acme-money", "acme-tax"]);
    let h = repository(&[
        ("pyproject.toml", "[project]\nname = \"acme-workspace\"\nversion = \"0.0.0\"\nrequires-python = \">=3.9\"\ndependencies = [\"acme-money\", \"acme-tax\", \"acme-invoice\"]\n\n[tool.uv]\npackage = false\n\n[tool.uv.workspace]\nmembers = [\"packages/*\"]\n\n[tool.uv.sources]\nacme-money = { workspace = true }\nacme-tax = { workspace = true }\nacme-invoice = { workspace = true }\n\n[dependency-groups]\ndev = [\"pytest>=7\", \"acme-money\"]\nlint = [\"iniconfig\"]\n"),
        ("packages/acme-money/pyproject.toml", &money),
        ("packages/acme-money/src/acme_money/__init__.py", "def cents(amount: str) -> int:\n    units, _, frac = amount.partition('.')\n    return int(units) * 100 + int((frac + '00')[:2])\n"),
        ("packages/acme-money/tests/test_money.py", "from acme_money import cents\n\n\ndef test_cents():\n    assert cents('1.5') == 150\n"),
        ("packages/acme-tax/pyproject.toml", &tax),
        ("packages/acme-tax/src/acme_tax/__init__.py", "from acme_money import cents\n\n\ndef vat(amount: str) -> int:\n    return cents(amount) // 5\n"),
        ("packages/acme-tax/tests/test_vat.py", "from acme_tax import vat\n\n\ndef test_vat():\n    assert vat('10') == 200\n"),
        ("packages/acme-invoice/pyproject.toml", &invoice),
        ("packages/acme-invoice/src/acme_invoice/__init__.py", "from acme_money import cents\nfrom acme_tax import vat\n\n\ndef gross(amount: str) -> int:\n    return cents(amount) + vat(amount)\n"),
        ("packages/acme-invoice/tests/test_invoice.py", "from acme_invoice import gross\n\n\ndef test_gross():\n    assert gross('10') == 1200\n"),
        (".gitignore", ".venv/\n__pycache__/\ndist/\n"),
    ]);
    // (the root a Python project: no package.json there makes it the JS repository's tooling)
    if h.path("package.json").exists() {
        h.remove("package.json");
    }
    // (uv can't lock offline: PyPI's packages)
    let locked = Command::new("uv").args(["lock", "--quiet"]).current_dir(&h.ws).output().unwrap();
    if !common::require_with("pypi", locked.status.success(), &String::from_utf8_lossy(&locked.stderr)) {
        return None;
    }
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "lock"]);
    h.bit("tag -m first --skip-build");
    export(&h);
    Some(h)
}

/// The uv workspace's members, imported into a fresh workspace (the virtual root with them): they're members of the
/// uv workspace the import writes around them (none there yet) - the virtual root, a workspace root itself, isn't -
/// and resolve each other as in their repository: install, build and test pass.
#[test]
fn imported_uv_workspace_members_install_build_and_test() {
    let Some(h) = uv_workspace() else { return };
    let (b, out) = import_fresh(&h, &["acme-money", "acme-tax", "acme-invoice", "acme-workspace"]);
    let root = b.read("pyproject.toml");
    for m in ["acme-money", "acme-tax", "acme-invoice"] {
        assert!(root.contains(&format!("\"{R}/{m}\"")), "{root}\n{out}");
    }
    assert!(!root.contains(&format!("\"{R}/acme-workspace\"")), "{root}\n{out}");
    // the imported root's groups, without the member its dev group names (no source here resolves it)
    let groups = dependency_groups(&b);
    assert_eq!((groups["dev"].as_array().map(|a| a.len()), groups["dev"][0].as_str(), groups["lint"][0].as_str()), (Some(1), Some("pytest>=7"), Some("iniconfig")), "{root}\n{out}");
    // each member's pyproject.toml as exported
    assert_eq!(b.read(&format!("{R}/acme-tax/pyproject.toml")), h.read("packages/acme-tax/pyproject.toml"), "{out}");
    assert_clean(&b, &out);
    let r = b.run("install");
    assert!(r.ok, "bitx install failed:\n{}\n{out}", r.out);
    let r = b.run("build --unmodified");
    assert!(r.ok && !r.out.contains("not a workspace member"), "bitx build failed:\n{}\n{out}", r.out);
    let r = b.run("test --unmodified");
    assert!(r.ok && r.out.contains("3 spec files") && !r.out.contains("ModuleNotFoundError"), "bitx test failed:\n{}\n{out}", r.out);
}

/// `bitx build` in the uv workspace: its virtual root (`package = false`) has nothing to package - no wheel built for
/// it (setuptools would find the members' and bitx's folders at its root) - the members' wheels are.
#[test]
fn build_skips_the_wheel_of_a_uv_workspaces_virtual_root() {
    let Some(h) = uv_workspace() else { return };
    let r = h.run("install");
    assert!(r.ok, "bitx install failed:\n{}", r.out);
    let r = h.run("build --unmodified");
    assert!(r.ok && !r.out.contains("Multiple top-level packages"), "bitx build failed:\n{}", r.out);
    assert!(!r.out.contains("cannot assign to expression"), "the root's pyproject.toml read as Python:\n{}", r.out);
}

/// The workspace root pyproject.toml's `[dependency-groups]`.
fn dependency_groups(b: &Helper) -> toml::Value {
    let t: toml::Table = toml::from_str(&b.read("pyproject.toml")).unwrap();
    t.get("dependency-groups").cloned().unwrap_or(toml::Value::Table(Default::default()))
}

/// Some of the uv workspace's members imported (acme-tax, acme-money along with it), not their root: their versions
/// recorded the root's test tooling (pytest), which the uv workspace made for them takes - install, then `bitx test`
/// runs their tests. The root imported later: its groups merged into that root, nothing twice.
#[test]
fn imported_uv_workspace_members_get_their_roots_test_tooling() {
    let Some(h) = uv_workspace() else { return };
    let (b, out) = import_fresh(&h, &["acme-tax"]);
    let groups = dependency_groups(&b);
    let dev: Vec<&str> = groups["dev"].as_array().into_iter().flatten().filter_map(|r| r.as_str()).collect();
    // (each version the lock has - one per Python fork - with its markers)
    assert!(!dev.is_empty() && dev.iter().all(|r| r.starts_with("pytest==")), "{}\n{out}", b.read("pyproject.toml"));
    let dev_before = groups["dev"].clone();
    assert!(groups.get("lint").is_none(), "{}\n{out}", b.read("pyproject.toml"));
    let r = b.run("install");
    assert!(r.ok, "bitx install failed:\n{}\n{out}", r.out);
    let r = b.run("test --unmodified");
    assert!(r.ok && r.out.contains("2 spec files") && !r.out.contains("pytest isn't installed"), "bitx test failed:\n{}\n{out}", r.out);
    // the root, imported later: its lint group added; pytest there already
    let out = b.bit(&format!("import {R}/acme-workspace -x"));
    let groups = dependency_groups(&b);
    assert_eq!(groups["dev"], dev_before, "{}\n{out}", b.read("pyproject.toml"));
    assert_eq!(groups["lint"].as_array().unwrap(), &vec![toml::Value::String("iniconfig".into())], "{}\n{out}", b.read("pyproject.toml"));
    let r = b.run("install");
    assert!(r.ok, "bitx install failed:\n{}\n{out}", r.out);
}

/// A project (no uv workspace) whose editable path dependency uv.lock has too: the dependency's graph records none of
/// the project's dev group - those are no workspace root's.
#[test]
fn an_editable_path_dependency_takes_none_of_the_projects_dev_group() {
    if !common::require("uv", common::has("uv")) {
        return;
    }
    let h = repository(&[
        ("pyproject.toml", "[project]\nname = \"app\"\nversion = \"1.0.0\"\nrequires-python = \">=3.9\"\ndependencies = [\"lib\"]\n\n[tool.uv.sources]\nlib = { path = \"libs/lib\", editable = true }\n\n[dependency-groups]\ndev = [\"pytest>=7\"]\n"),
        ("src/app/__init__.py", "from lib import one\n"),
        ("libs/lib/pyproject.toml", "[project]\nname = \"lib\"\nversion = \"1.0.0\"\nrequires-python = \">=3.9\"\n\n[build-system]\nrequires = [\"hatchling\"]\nbuild-backend = \"hatchling.build\"\n\n[tool.hatch.build.targets.wheel]\npackages = [\"src/lib\"]\n"),
        ("libs/lib/src/lib/__init__.py", "def one() -> int:\n    return 1\n"),
    ]);
    if h.path("package.json").exists() {
        h.remove("package.json");
    }
    let locked = Command::new("uv").args(["lock", "--quiet"]).current_dir(&h.ws).output().unwrap();
    if !common::require_with("pypi", locked.status.success(), &String::from_utf8_lossy(&locked.stderr)) {
        return;
    }
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "lock"]);
    let out = h.bit("tag -m first --skip-build");
    let json = |line: &str| -> serde_json::Value {
        let r = h.run(line);
        serde_json::from_str(&r.out[r.out.find('{').unwrap_or(0)..]).unwrap_or_else(|e| panic!("{line}: {e}\n{}\n{out}", r.out))
    };
    let head = json(&format!("cat-component {R}/app"))["head"].as_str().map(String::from).unwrap_or_else(|| panic!("{out}"));
    let v = json(&format!("cat-component {R}/app@{head}"));
    let graph = json(&format!("cat-object {}", v["dependenciesGraphRef"].as_str().unwrap_or_else(|| panic!("no graph: {v}"))));
    // the project's own dev edge to pytest; its path dependency's node as uv.lock has it, no dev edge of the project's
    let root = graph["root"].as_str().unwrap();
    assert!(graph["packages"][root]["dependencies"].as_array().unwrap().iter().any(|e| e["kind"] == "dev"), "{graph}");
    let lib = graph["packages"].as_object().unwrap().iter().find(|(k, _)| k.starts_with("pkg:pypi/lib@")).map(|(_, n)| n.clone()).unwrap_or_else(|| panic!("{graph}"));
    assert!(lib.get("dependencies").is_none(), "{graph}");
}

/// A project on its own with `[tool.uv] package = false` (no uv workspace): installed with its dependencies and built
/// to a wheel like any other - only a uv workspace's root is virtual.
#[test]
fn a_standalone_package_false_project_installs_and_builds() {
    if !common::require("uv", common::has("uv")) {
        return;
    }
    let h = repository(&[
        ("pyproject.toml", "[project]\nname = \"app\"\nversion = \"1.0.0\"\nrequires-python = \">=3.9\"\ndependencies = [\"iniconfig\"]\n\n[tool.uv]\npackage = false\n\n[build-system]\nrequires = [\"hatchling\"]\nbuild-backend = \"hatchling.build\"\n\n[tool.hatch.build.targets.wheel]\npackages = [\"src/app\"]\n"),
        ("src/app/__init__.py", "import iniconfig\n"),
    ]);
    if h.path("package.json").exists() {
        h.remove("package.json");
    }
    let r = h.run("install");
    assert!(r.ok && !r.out.contains("Python install failed"), "bitx install failed:\n{}", r.out);
    let python = if cfg!(windows) { h.ws.join(".venv/Scripts/python.exe") } else { h.ws.join(".venv/bin/python") };
    run_ok(&h.ws, python.to_str().unwrap(), &["-c", "import iniconfig, app"]);
    let r = h.run("build --unmodified");
    assert!(r.ok && r.out.contains("wheel"), "bitx build failed:\n{}", r.out);
}

/// A uv workspace root the importing workspace's author wrote - comments, their own `test` group naming pytest: the
/// imported members join its members and nothing else changes (pytest is named there already: no pin of it added to
/// another group), its comments and order kept; install and `bitx test` run with the author's pytest.
#[test]
fn an_authors_uv_root_keeps_its_text_and_its_pytest() {
    let Some(h) = uv_workspace() else { return };
    let b = h.another_workspace("consumer", "acme.consumer");
    let root = "# the consumer's Python projects\n[tool.uv.workspace]\nmembers = []  # filled by bitx import\n\n[dependency-groups]\n# what our tests run with\ntest = [\n    \"pytest<9\",  # pinned for now\n]\n\n[tool.ruff]\nline-length = 100\n";
    b.write("pyproject.toml", root);
    let out = b.bit(&format!("import {R}/acme-tax -x"));
    let after = b.read("pyproject.toml");
    let listed = |a: &str, b: &str| root.replace("members = []", &format!("members = [\"{R}/{a}\", \"{R}/{b}\"]"));
    assert!(after == listed("acme-tax", "acme-money") || after == listed("acme-money", "acme-tax"), "{after}\n{out}");
    let r = b.run("install");
    assert!(r.ok, "bitx install failed:\n{}\n{out}", r.out);
    let r = b.run("test --unmodified");
    assert!(r.ok && r.out.contains("2 spec files"), "bitx test failed:\n{}\n{out}", r.out);
}

/// A commented CRLF root whose groups don't name pytest: one import adds the members to its multi-line `members` and
/// the members' pytest to a `dev` group, each edit on the other's result - a `#` in a URL string and an item starting
/// like `dev` (`"dev==1.0"`) read as TOML reads them, every added line in CRLF, the rest of the file as written.
#[test]
fn a_commented_crlf_root_takes_members_and_groups() {
    let Some(h) = uv_workspace() else { return };
    let b = h.another_workspace("consumer", "acme.consumer");
    let root = "# the consumer's Python projects\r\n[tool.uv.workspace]\r\nmembers = [\r\n    \"libs/*\",  # globbed\r\n]\r\n\r\n[dependency-groups]  # ours\r\nlint = [\r\n    \"dev==1.0\",\r\n    \"ruff @ https://h/x#egg=ruff\"  # pinned\r\n]\r\n\r\n[tool.ruff]\r\nline-length = 100\r\n";
    b.write("pyproject.toml", root);
    let out = b.bit(&format!("import {R}/acme-tax -x"));
    let after = b.read("pyproject.toml");
    assert!(!after.replace("\r\n", "").contains('\n'), "an LF-only line:\n{after:?}\n{out}");
    // the added lines: each member on its own, after the glob; one `dev` group under the header
    let added: Vec<&str> = after.split_inclusive("\r\n").filter(|l| !root.split_inclusive("\r\n").any(|r| r == *l)).collect();
    let mut members: Vec<&str> = added.iter().copied().filter(|l| !l.starts_with("dev = [")).collect();
    members.sort();
    assert_eq!(members, vec![format!("    \"{R}/acme-money\",\r\n"), format!("    \"{R}/acme-tax\",\r\n")], "{after}\n{out}");
    assert!(after.contains("  # globbed\r\n    \"") && after.contains("[dependency-groups]  # ours\r\ndev = ["), "{after}\n{out}");
    let kept: String = after.split_inclusive("\r\n").filter(|l| !added.contains(l)).collect();
    assert_eq!(kept, root, "{after}\n{out}");
    let groups = dependency_groups(&b);
    assert!(groups["dev"].as_array().unwrap().iter().all(|r| r.as_str().unwrap().starts_with("pytest")), "{after}\n{out}");
    assert_eq!(groups["lint"].as_array().unwrap().len(), 2, "{after}\n{out}");
}

/// Members tagged at different times record different pins of the root's pytest (CI tags only what changed): acme-money
/// and acme-tax with the first lock's (one per Python fork), acme-invoice, tagged after the root pinned pytest, with
/// that pin. Importing all three takes one member's pins - the latest tagged - never a mix that can't install.
#[test]
fn members_tagged_at_different_times_give_one_set_of_pins() {
    let Some(h) = uv_workspace() else { return };
    let root = h.read("pyproject.toml");
    h.write("pyproject.toml", &root.replace("dev = [\"pytest>=7\", \"acme-money\"]", "dev = [\"pytest==8.4.2\", \"acme-money\"]"));
    let locked = Command::new("uv").args(["lock", "--quiet"]).current_dir(&h.ws).output().unwrap();
    assert!(locked.status.success(), "{}", String::from_utf8_lossy(&locked.stderr));
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "pin pytest"]);
    let tagged = h.bit(&format!("tag {R}/acme-invoice --unmodified -m pin --skip-build"));
    assert!(tagged.contains("acme-invoice  1.0.1 → 1.0.2") && !tagged.contains("acme-tax  1.0.1"), "{tagged}");
    export(&h);
    let (b, out) = import_fresh(&h, &["acme-invoice"]);
    let groups = dependency_groups(&b);
    assert_eq!(groups["dev"], toml::Value::Array(vec![toml::Value::String("pytest==8.4.2".into())]), "{}\n{out}", b.read("pyproject.toml"));
    let r = b.run("install");
    assert!(r.ok, "bitx install failed:\n{}\n{out}", r.out);
    let r = b.run("test --unmodified");
    assert!(r.ok && r.out.contains("3 spec files"), "bitx test failed:\n{}\n{out}", r.out);
}
