//! `bitx lint` for crates, Python projects and Java modules: each language's own linter as the repository configures
//! it (clippy; ruff - errors when the repository configures it, warnings for its defaults; the build's checkstyle),
//! and every component no linter ran for named with the reason.

use crate::common;

use common::Helper;
use std::process::Command;

fn has(tool: &str, arg: &str) -> bool {
    Command::new(tool).args(arg.split_whitespace()).output().is_ok_and(|o| o.status.success())
}

fn manifest_ws() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    let ws = h.read("workspace.jsonc");
    h.write("workspace.jsonc", &ws.replacen("\"teambit.workspace/workspace\": {", "\"teambit.workspace/workspace\": {\n    \"languages\": [\"python\", \"java\"],", 1));
    Command::new("git").args(["init", "-q"]).current_dir(&h.ws).output().unwrap();
    h
}

#[test]
fn a_python_project_is_linted_by_ruff_or_said_why_not() {
    let h = manifest_ws();
    h.write("money/pyproject.toml", "[project]\nname = \"money\"\nversion = \"1.0.0\"\n\n[tool.ruff]\nline-length = 100\n");
    h.write("money/src/money/__init__.py", "import os\n\n\ndef add(a, b):\n    return a + b\n");
    let out = h.run("lint").out;
    if has("ruff", "--version") {
        assert!(out.contains("F401") && out.contains("1 errors"), "configured ruff: its findings are errors\n{out}");
    } else {
        assert!(out.contains("money") && out.contains("its repository configures ruff, which isn't installed"), "{out}");
    }
}

#[test]
fn a_maven_module_is_linted_by_its_builds_checkstyle() {
    if !has("mvn", "--version") {
        eprintln!("skipped: no mvn");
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
fn a_crate_is_linted_by_clippy_or_said_why_not() {
    if !has("cargo", "--version") {
        eprintln!("skipped: no cargo");
        return;
    }
    let h = manifest_ws();
    h.write("Cargo.toml", "[workspace]\nmembers = [\"ledger\"]\nresolver = \"2\"\n");
    h.write("ledger/Cargo.toml", "[package]\nname = \"ledger\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    h.write("ledger/src/lib.rs", "pub fn same(a: u32) -> bool {\n    a == a\n}\n");
    let out = h.run("lint").out;
    if has("cargo", "clippy --version") {
        assert!(out.contains("ledger") && out.contains("eq_op") || out.contains("equal expressions"), "clippy's finding:\n{out}");
    } else {
        assert!(out.contains("ledger") && out.contains("clippy isn't installed"), "{out}");
    }
}
