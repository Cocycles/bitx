//! `bitx status` in a manifest-mode workspace (no .bitmap; packages from pnpm-workspace.yaml / Cargo.toml): the
//! units view - each unit's kind, manifest version, exports and workspace dependents, which ones changed - and no
//! Bit workflow (snap, tag, export).

use crate::common;

use common::{strip_ansi, symlink, Helper};
use serde_json::{json, Value};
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

/// A pnpm monorepo: `@acme/money` (2 public APIs) used by `@acme/payments` (1 public API) and the app `@acme/storefront`;
/// the service `@acme/billing` uses payments; `@acme/admin` declares itself a service though it lives in apps/.
/// Linked the way pnpm's isolated layout links them: each into its dependents' node_modules only. Committed.
fn pnpm_workspace() -> Helper {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write(
        "package.json",
        &json!({ "name": "acme", "private": true }).to_string(),
    );
    h.write(
        "pnpm-workspace.yaml",
        "packages:\n  - packages/*\n  - apps/*\n  - services/*\n",
    );
    let pkg = |dir: &str, pj: Value, src: &str| {
        h.write(&format!("{dir}/package.json"), &pj.to_string());
        h.write(&format!("{dir}/src/index.ts"), src);
    };
    pkg("packages/money", json!({ "name": "@acme/money", "version": "1.2.0", "main": "src/index.ts" }), "export interface Money { amount: number }\nexport function format(m: Money): string { return `${m.amount}`; }\n");
    pkg(
        "packages/payments",
        json!({ "name": "@acme/payments", "version": "2.0.1", "main": "src/index.ts", "dependencies": { "@acme/money": "workspace:*" } }),
        "import { format, type Money } from '@acme/money';\nexport const pay = (m: Money) => format(m);\n",
    );
    pkg(
        "apps/storefront",
        json!({ "name": "@acme/storefront", "version": "0.1.0", "main": "src/index.ts", "dependencies": { "@acme/money": "workspace:*" } }),
        "import { format } from '@acme/money';\nconsole.log(format({ amount: 1 }));\n",
    );
    pkg(
        "services/billing",
        json!({ "name": "@acme/billing", "version": "3.0.0", "main": "src/index.ts", "dependencies": { "@acme/payments": "workspace:*" } }),
        "import { pay } from '@acme/payments';\nconsole.log(pay({ amount: 2 }));\n",
    );
    pkg(
        "apps/admin",
        json!({ "name": "@acme/admin", "version": "1.0.0", "main": "src/index.ts", "bit": { "kind": "service" } }),
        "console.log('admin');\n",
    );
    // pnpm's isolated layout: nothing of the workspace in the root node_modules
    for (dependent, dep) in [
        ("packages/payments", "money"),
        ("apps/storefront", "money"),
        ("services/billing", "payments"),
    ] {
        std::fs::create_dir_all(h.path(&format!("{dependent}/node_modules/@acme"))).unwrap();
        symlink(
            h.path(&format!("packages/{dep}")),
            h.path(&format!("{dependent}/node_modules/@acme/{dep}")),
        )
        .unwrap();
    }
    h.write(".gitignore", "node_modules\n.bit\n");
    git(&h, &["init", "-q", "-b", "main"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h
}

fn unit<'a>(units: &'a Value, id: &str) -> &'a Value {
    units
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == id)
        .unwrap_or_else(|| panic!("{id} not in {units}"))
}

fn line<'a>(out: &'a str, id: &str) -> &'a str {
    out.lines()
        .find(|l| l.trim_start().starts_with(&format!("{id} ")))
        .unwrap_or_else(|| panic!("no line for {id}:\n{out}"))
}

#[test]
fn units_are_listed_with_their_kind_version_exports_and_dependents() {
    let h = pnpm_workspace();
    let out = strip_ansi(&h.bit("status"));
    assert!(out.contains("bitx status"), "{out}");
    assert!(out.contains("⎇ main"), "{out}");
    assert!(out.contains("5 units"), "{out}");
    let money: Vec<&str> = line(&out, "acme.general/money")
        .split_whitespace()
        .collect();
    assert_eq!(
        money,
        [
            "acme.general/money",
            "library",
            "1.2.0",
            "2",
            "public",
            "APIs",
            "used",
            "by",
            "2"
        ],
        "{out}"
    );
    let payments = line(&out, "acme.general/payments");
    assert!(
        payments.contains("library")
            && payments.contains("2.0.1")
            && payments.contains("1 public API ")
            && payments.contains("used by 1"),
        "{out}"
    );
    let storefront = line(&out, "acme.general/storefront");
    assert!(
        storefront.contains("app")
            && storefront.contains("0.1.0")
            && !storefront.contains("used by"),
        "{out}"
    );
    assert!(
        line(&out, "acme.general/billing").contains("service"),
        "{out}"
    );
    // declared: wins over the apps/ folder
    assert!(
        line(&out, "acme.general/admin").contains("service"),
        "{out}"
    );
    // no Bit workflow in a manifest-mode workspace
    for bit_word in ["NEW", "bitx snap", "bitx tag", "bitx export", "next ›"] {
        assert!(!out.contains(bit_word), "{bit_word}: {out}");
    }
}

#[test]
fn a_package_manager_linked_workspace_has_no_link_warning() {
    let h = pnpm_workspace();
    let out = strip_ansi(&h.bit("status"));
    assert!(!out.contains("not linked"), "{out}");
    assert!(!out.contains("warning"), "{out}");
    let v = h.status();
    assert!(
        !v["componentsWithIssues"]
            .to_string()
            .contains("MissingLinksFromNodeModulesToSrc"),
        "{v}"
    );
}

#[test]
fn a_changed_unit_is_marked_and_the_hint_is_impact() {
    let h = pnpm_workspace();
    h.write("packages/money/src/index.ts", "export interface Money { amount: number }\nexport function format(m: Money, sep = ' '): string { return `${m.amount}${sep}`; }\n");
    let out = strip_ansi(&h.bit("status"));
    assert!(
        line(&out, "acme.general/money").contains("~ modified"),
        "{out}"
    );
    assert!(
        !line(&out, "acme.general/payments").contains("modified"),
        "{out}"
    );
    assert!(out.contains("next › bitx impact"), "{out}");
    assert!(out.contains("1 unit changed"), "{out}");
    assert!(
        !out.contains("bitx tag") && !out.contains("bitx snap"),
        "{out}"
    );
    // an untracked file counts too
    h.write("apps/admin/src/extra.ts", "export {};\n");
    let out = strip_ansi(&h.bit("status"));
    assert!(
        line(&out, "acme.general/admin").contains("~ modified"),
        "{out}"
    );
    assert!(out.contains("2 units changed"), "{out}");
}

#[test]
fn json_has_the_units_next_to_the_status_fields() {
    let h = pnpm_workspace();
    h.write(
        "services/billing/src/index.ts",
        "export const changed = 1;\n",
    );
    let v = h.status();
    // the existing fields stay
    assert!(
        v["newComponents"].is_array()
            && v["modifiedComponents"].is_array()
            && v["componentsWithIssues"].is_array(),
        "{v}"
    );
    let units = &v["units"];
    assert_eq!(units.as_array().unwrap().len(), 5, "{v}");
    let money = unit(units, "acme.general/money");
    assert_eq!(money["path"], "packages/money");
    assert_eq!(money["kind"], "library");
    assert_eq!(money["kindReason"], "imported by 2 workspace units");
    assert_eq!(money["manifestType"], "package");
    assert_eq!(money["version"], "1.2.0");
    assert_eq!(money["exports"], 2);
    assert_eq!(money["dependents"], 2);
    assert_eq!(money["modified"], false);
    assert_eq!(
        unit(units, "acme.general/storefront")["kindReason"],
        "in apps/"
    );
    assert_eq!(
        unit(units, "acme.general/admin")["kindReason"],
        "declared in package.json (bit.kind)"
    );
    assert_eq!(unit(units, "acme.general/billing")["modified"], true);
}

#[test]
fn no_kind_signal_shows_the_manifest_type() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true, "workspaces": ["tools/*"] }).to_string(),
    );
    h.write(
        "tools/gen/package.json",
        &json!({ "name": "gen", "version": "0.0.1" }).to_string(),
    );
    h.write("tools/gen/index.js", "module.exports = 1;\n");
    let out = strip_ansi(&h.bit("status"));
    assert!(line(&out, "my-scope/gen").contains("package"), "{out}");
    let v = h.status();
    assert_eq!(
        unit(&v["units"], "my-scope/gen")["kind"],
        Value::Null,
        "{v}"
    );
}

#[test]
fn a_cargo_workspace_lists_its_crates() {
    let h = Helper::new();
    h.remove(".bitmap");
    h.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
    );
    h.write(
        "crates/core/Cargo.toml",
        "[package]\nname = \"core\"\nversion = \"0.3.1\"\nedition = \"2021\"\n",
    );
    h.write(
        "crates/core/src/lib.rs",
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\npub struct Point { pub x: i32 }\n",
    );
    h.write("crates/server/Cargo.toml", "[package]\nname = \"server\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\naxum = \"0.7\"\ncore = { path = \"../core\" }\n");
    h.write("crates/server/src/main.rs", "fn main() {}\n");
    h.write(
        "crates/cli/Cargo.toml",
        "[package]\nname = \"cli\"\nversion = \"2.0.0\"\nedition = \"2021\"\n",
    );
    h.write("crates/cli/src/main.rs", "fn main() {}\n");
    let out = strip_ansi(&h.bit("status"));
    assert!(out.contains("3 units"), "{out}");
    let core = line(&out, "my-scope/core");
    assert!(
        core.contains("library") && core.contains("0.3.1") && core.contains("2 public APIs"),
        "{out}"
    );
    assert!(line(&out, "my-scope/server").contains("service"), "{out}");
    assert!(line(&out, "my-scope/cli").contains("app"), "{out}");
    let v = h.status();
    let core = unit(&v["units"], "my-scope/core");
    assert_eq!(core["manifestType"], "crate");
    // server's path dependency on it: a library others in the workspace use
    assert_eq!(core["kindReason"], "imported by 1 workspace unit");
    assert_eq!(core["dependents"], 1);
}

#[test]
fn a_crates_javascript_isnt_read_for_npm_imports() {
    // a crate carrying a bundled tool's TypeScript sources (its own npm project, built into a file the crate embeds):
    // its dependencies are its Cargo.toml's, not the imports of that TypeScript
    let h = Helper::new();
    h.remove(".bitmap");
    h.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n",
    );
    h.write(
        "crates/core/Cargo.toml",
        "[package]\nname = \"core\"\nversion = \"0.3.1\"\nedition = \"2021\"\n",
    );
    h.write(
        "crates/core/src/lib.rs",
        "pub const TOOL: &str = include_str!(\"tool.cjs\");\n",
    );
    h.write("crates/core/src/tool.cjs", "module.exports = 1;\n");
    h.write(
        "crates/core/tool/package.json",
        r#"{ "name": "tool", "private": true, "dependencies": { "lodash": "^4" } }"#,
    );
    h.write("crates/core/tool/entry.ts", "import lodash from 'lodash';\nimport ts from 'typescript';\nexport default [lodash, ts];\n");
    let v = h.status();
    assert!(
        !v["componentsWithIssues"]
            .to_string()
            .contains("my-scope/core"),
        "{v}"
    );
}
