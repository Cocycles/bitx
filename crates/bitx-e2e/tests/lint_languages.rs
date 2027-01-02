//! `bitx lint` for crates, Python projects and Java modules: each language's own linter as the repository configures
//! it (clippy; ruff - errors when the repository configures it, warnings for its defaults; the build's checkstyle),
//! and every component no linter ran for named with the reason.

use crate::common;

use common::Helper;
use std::process::Command;

fn manifest_ws() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\", \"java\"],", 1));
    Command::new("git").args(["init", "-q"]).current_dir(&h.ws).output().unwrap();
    h
}

#[test]
fn a_python_project_is_linted_by_ruff() {
    if !common::require("ruff", common::has("ruff")) {
        return;
    }
    let h = ruff_configured_project();
    let out = h.run("lint").out;
    assert!(out.contains("F401") && out.contains("1 errors"), "configured ruff: its findings are errors\n{out}");
}

/// No ruff on PATH (the directories holding one left out): the project is named, and why it wasn't linted.
#[test]
fn a_python_project_without_ruff_is_said_why_not() {
    let h = ruff_configured_project();
    let out = h.run_with("lint", &[("PATH", &common::path_without(&["ruff"]))]).out;
    assert!(out.contains("money") && out.contains("its repository configures ruff, which isn't installed"), "{out}");
}

fn ruff_configured_project() -> Helper {
    let h = manifest_ws();
    h.write("money/pyproject.toml", "[project]\nname = \"money\"\nversion = \"1.0.0\"\n\n[tool.ruff]\nline-length = 100\n");
    h.write("money/src/money/__init__.py", "import os\n\n\ndef add(a, b):\n    return a + b\n");
    h
}

#[test]
fn a_maven_module_is_linted_by_its_builds_checkstyle() {
    if !common::require("mvn", common::has("mvn")) {
        return;
    }
    let h = manifest_ws();
    h.write("pom.xml", "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version><packaging>pom</packaging><modules><module>pricing</module><module>plain</module></modules></project>\n");
    h.write("pricing/pom.xml", "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion><parent><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version></parent><artifactId>pricing</artifactId><build><plugins><plugin><groupId>org.apache.maven.plugins</groupId><artifactId>maven-checkstyle-plugin</artifactId><version>3.6.0</version></plugin></plugins></build></project>\n");
    h.write("pricing/src/main/java/com/acme/pricing/Pricing.java", "package com.acme.pricing;\n\npublic class Pricing {\n    public static int add(int a, int b) { return a + b; }\n}\n");
    h.write("plain/pom.xml", "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion><parent><groupId>com.acme</groupId><artifactId>shop</artifactId><version>1.0.0</version></parent><artifactId>plain</artifactId></project>\n");
    h.write("plain/src/main/java/com/acme/plain/Plain.java", "package com.acme.plain;\n\npublic class Plain {}\n");
    let out = h.run("lint").out;
    assert!(out.contains("Pricing.java:[") && out.contains("errors"), "checkstyle's findings, by file and line:\n{out}");
    assert!(out.contains("plain") && out.contains("its build applies no linter"), "{out}");
}

#[test]
fn a_crate_is_linted_by_clippy() {
    if !common::require("cargo", common::has("cargo")) || !common::require("clippy", common::succeeds(Command::new("cargo").args(["clippy", "--version"]))) {
        return;
    }
    let h = crate_with_a_finding();
    let env: Vec<(&str, String)> = common::toolchain_env().into_iter().map(|(k, v)| (k, v.display().to_string())).collect();
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let out = h.run_with("lint", &env).out;
    assert!(out.contains("ledger") && out.contains("eq_op") || out.contains("equal expressions"), "clippy's finding:\n{out}");
}

/// A cargo without clippy (a stand-in first on PATH, failing `cargo clippy --version`): the crate is named, and why
/// it wasn't linted.
#[test]
fn a_crate_without_clippy_is_said_why_not() {
    let h = crate_with_a_finding();
    let bin = h.root.join("no-clippy");
    std::fs::create_dir_all(&bin).unwrap();
    if cfg!(windows) {
        std::fs::write(bin.join("cargo.cmd"), "@exit /b 1\r\n").unwrap();
    } else {
        std::fs::write(bin.join("cargo"), "#!/bin/sh\nexit 1\n").unwrap();
        common::make_executable(&bin.join("cargo"));
    }
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap();
    let out = h.run_with("lint", &[("PATH", &path.to_string_lossy())]).out;
    assert!(out.contains("ledger") && out.contains("clippy isn't installed"), "{out}");
}

fn crate_with_a_finding() -> Helper {
    let h = manifest_ws();
    h.write("Cargo.toml", "[workspace]\nmembers = [\"ledger\"]\nresolver = \"2\"\n");
    h.write("ledger/Cargo.toml", "[package]\nname = \"ledger\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    h.write("ledger/src/lib.rs", "pub fn same(a: u32) -> bool {\n    a == a\n}\n");
    h
}
