//! Go modules as components of a manifest-mode workspace: a go.work's modules (or the root's and those nested under
//! it) are units the go command builds - no env. Status lists each with its kind and its release's git tag as its
//! version; their dependencies come from go.mod's requires; an import of a workspace module go.mod doesn't require
//! is an issue; a tag bumps by the API (read with Go's own parser) and moves the requires the go.work resolves;
//! compile and test run `go build` and `go test` in each module.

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
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// What `bitx init` writes in a new workspace: it takes Go components (an existing workspace, made without the
/// setting, takes none).
fn enable_go(h: &Helper) {
    let ws = h.read("workspace.jsonc");
    let edited = ws.replacen(
        "\"teambit.workspace/workspace\": {",
        "\"teambit.workspace/workspace\": {\n    \"languages\": [\"go\"],",
        1,
    );
    assert_ne!(ws, edited, "no teambit.workspace/workspace in {ws}");
    h.write("workspace.jsonc", &edited);
}

/// The go command's caches as the developer has them (the helper gives bitx a scratch HOME, where the standard
/// library would be compiled again); None without Go.
fn go_env() -> Option<Vec<(&'static str, String)>> {
    let out = Command::new("go")
        .args(["env", "GOCACHE", "GOMODCACHE", "GOPATH"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let mut lines = text.lines().map(|l| l.trim().to_string());
    Some(vec![
        ("GOCACHE", lines.next()?),
        ("GOMODCACHE", lines.next()?),
        ("GOPATH", lines.next()?),
    ])
}

/// A go.work with the library `libs/money` (released as `libs/money/v0.3.0`) and the service `services/billing`
/// requiring it (the go.work resolves the require). Committed and tagged.
fn go_workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    enable_go(&h);
    h.write(
        "go.work",
        "go 1.22\n\nuse (\n\t./libs/money\n\t./services/billing\n)\n",
    );
    h.write(
        "libs/money/go.mod",
        "module example.com/shop/libs/money\n\ngo 1.22\n",
    );
    h.write("libs/money/money.go", "package money\n\n// Money is an amount in cents.\ntype Money struct {\n\tCents int64\n}\n\n// New makes an amount.\nfunc New(cents int64) Money { return Money{Cents: cents} }\n");
    h.write("libs/money/money_test.go", "package money\n\nimport \"testing\"\n\nfunc TestNew(t *testing.T) {\n\tif New(3).Cents != 3 {\n\t\tt.Fatal(\"New\")\n\t}\n}\n");
    h.write("services/billing/go.mod", "module example.com/shop/services/billing\n\ngo 1.22\n\nrequire example.com/shop/libs/money v0.3.0\n");
    h.write(
        "services/billing/main.go",
        "package main\n\nimport (\n\t\"fmt\"\n\t\"net/http\"\n\n\t\"example.com/shop/libs/money\"\n)\n\nfunc main() {\n\tfmt.Println(money.New(1))\n\t_ = http.ListenAndServe(\":8080\", nil)\n}\n",
    );
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    git(&h, &["tag", "libs/money/v0.3.0"]);
    h
}

fn unit<'a>(units: &'a Value, id: &str) -> &'a Value {
    units
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == id)
        .unwrap_or_else(|| panic!("no unit {id} in {units}"))
}

#[test]
fn go_work_modules_are_units_with_their_release_tags_as_versions() {
    let h = go_workspace();
    let v = h.status();
    let units = &v["units"];
    assert_eq!(units.as_array().unwrap().len(), 2, "{v}");
    let money = unit(units, "my-scope/money");
    assert_eq!(
        (
            money["kind"].as_str(),
            money["manifestType"].as_str(),
            money["version"].as_str()
        ),
        (Some("library"), Some("module"), Some("0.3.0")),
        "{money}"
    );
    // the require is the dependency
    assert_eq!(money["dependents"], 1, "{money}");
    let billing = unit(units, "my-scope/billing");
    assert_eq!(billing["kind"], "service", "{billing}");
    // a module's Bit settings: go.mod comments
    h.write("libs/money/go.mod", "// bit.name = finance/money\n// bit.kind = service\nmodule example.com/shop/libs/money\n\ngo 1.22\n");
    let v = h.status();
    let money = unit(&v["units"], "my-scope/finance/money");
    assert_eq!(
        money["kindReason"], "declared in go.mod (// bit.kind)",
        "{money}"
    );
}

#[test]
fn an_existing_workspace_takes_no_go_modules_until_it_enables_them() {
    let h = Helper::new();
    h.remove(".bitmap");
    // (a module nested in the repository: no go.work needed)
    h.write(
        "tools/cli/go.mod",
        "module example.com/tools/cli\n\ngo 1.22\n",
    );
    h.write("tools/cli/main.go", "package main\n\nfunc main() {}\n");
    let v = h.status();
    assert!(v["units"].as_array().is_none_or(|u| u.is_empty()), "{v}");
    enable_go(&h);
    let v = h.status();
    assert_eq!(unit(&v["units"], "my-scope/cli")["kind"], "app", "{v}");
}

#[test]
fn a_go_import_of_a_workspace_module_go_mod_doesnt_require_is_an_issue() {
    let h = go_workspace();
    // the go.work builds it anyway; installed on its own it wouldn't
    h.write(
        "services/billing/go.mod",
        "module example.com/shop/services/billing\n\ngo 1.22\n",
    );
    let v = h.status();
    let text = v["componentsWithIssues"].to_string();
    assert!(
        text.contains("UndeclaredDependencies")
            && text.contains("main.go -> example.com/shop/libs/money (my-scope/money)"),
        "{v}"
    );
    let out = h.fails("tag -m undeclared");
    assert!(out.contains("UndeclaredDependencies"), "{out}");
}

#[test]
fn a_go_tag_bumps_by_the_api_and_moves_the_requires_the_go_work_resolves() {
    let Some(env) = go_env() else {
        eprintln!("skipped: no Go on this machine");
        return;
    };
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let h = go_workspace();
    // a required parameter added: breaking (0.x: the minor)
    h.write("libs/money/money.go", "package money\n\n// Money is an amount in cents.\ntype Money struct {\n\tCents int64\n}\n\n// New makes an amount.\nfunc New(cents int64, currency string) Money { return Money{Cents: cents} }\n");
    h.write(
        "services/billing/main.go",
        "package main\n\nimport (\n\t\"fmt\"\n\t\"net/http\"\n\n\t\"example.com/shop/libs/money\"\n)\n\nfunc main() {\n\tfmt.Println(money.New(1, \"USD\"))\n\t_ = http.ListenAndServe(\":8080\", nil)\n}\n",
    );
    let out = h.run_with("tag -m currency", &env);
    assert!(
        out.ok && out.out.contains("0.3.0 → 0.4.0") && out.out.contains("`New`"),
        "{}",
        out.out
    );
    // nothing to write in money's go.mod (Go versions are tags); billing's require follows
    assert!(
        h.read("services/billing/go.mod")
            .contains("require example.com/shop/libs/money v0.4.0"),
        "{}",
        h.read("services/billing/go.mod")
    );
    assert!(
        out.out.contains("services/billing/v0.0.1"),
        "billing has no release tag: said so\n{}",
        out.out
    );
    let v = h.status();
    assert_eq!(
        unit(&v["units"], "my-scope/money")["version"],
        "0.4.0",
        "{v}"
    );
}

#[test]
fn go_compile_and_test_run_the_go_command_in_each_module() {
    let Some(env) = go_env() else {
        eprintln!("skipped: no Go on this machine");
        return;
    };
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let h = go_workspace();
    let out = h.run_with("compile", &env);
    assert!(out.ok && out.out.contains("go build"), "{}", out.out);
    // (a command's binary isn't written into the module)
    assert!(!h.ws.join("services/billing/billing").exists());
    let out = h.run_with("test -u", &env);
    assert!(
        out.ok && out.out.contains("go test") && out.out.contains("1 Go module"),
        "{}",
        out.out
    );
    h.write("libs/money/money.go", "package money\n\ntype Money struct {\n\tCents int64\n}\n\nfunc New(cents int64) Money { return Money{Cents: cents + 1} }\n");
    let out = h.run_with("test -u", &env);
    assert!(!out.ok && out.out.contains("go test"), "{}", out.out);
    h.write("libs/money/money.go", "package money\n\nfunc New( {\n");
    let out = h.run_with("compile", &env);
    assert!(
        !out.ok && out.out.contains("doesn't compile"),
        "{}",
        out.out
    );
}

#[test]
fn a_root_go_module_is_unchanged_by_the_workspace_files_and_its_api_is_unprefixed() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.remove("package.json");
    enable_go(&h);
    h.write("go.mod", "module example.com/greet\n\ngo 1.22\n");
    h.write("greet.go", "package greet\n\n// Hello greets.\nfunc Hello(name string) string { return \"hi \" + name }\n");
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    // bitx's own files stay untracked, as right after `bitx init`
    git(&h, &["rm", "-rq", "--cached", "workspace.jsonc", ".bit"]);
    git(&h, &["commit", "-qm", "init"]);
    let v = h.status();
    let greet = unit(&v["units"], "my-scope/greet");
    assert_eq!(
        (greet["path"].as_str(), greet["modified"].as_bool()),
        (Some("."), Some(false)),
        "{v}"
    );
    if go_env().is_some() {
        let out = h.bit("api my-scope/greet");
        assert!(
            out.contains("Hello(name: string): string") && !out.contains("./Hello"),
            "{out}"
        );
    }
}
