//! `bitx impact --repo` judged with TypeScript: the consumer's code is type-checked with its own compiler options
//! against the workspace now and with the changed packages' old sources, so a break is reported where it is - a
//! narrowed parameter's call, a use of a dependent whose API changed through the change, a member set or read - and
//! what still compiles isn't. Without TypeScript, syntax judges the same uses as closely as it can.

use crate::common;

use common::Helper;
use serde_json::{json, Value};
use std::path::PathBuf;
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

/// A TypeScript package to link into a case's workspace: a 5.x (the compiler API the worker uses) -
/// `BITX_E2E_TYPESCRIPT`, else the newest Bit's runtime installs (under `~/.bitx/runtime`).
fn typescript() -> Option<PathBuf> {
    common::typescript_5_package()
}

/// (the newest TypeScript found is by version numbers: 5.10 after 5.9)
#[test]
fn typescript_versions_compare_as_numbers() {
    assert!(common::version_numbers("5.10.1") > common::version_numbers("5.9.3"));
    assert!(common::version_numbers("5.9.3_abc") > common::version_numbers("5.9.2"));
    assert_eq!(common::version_numbers("5.4.0-beta"), vec![5, 4, 0]);
}

/// `@acme/dough`, `@acme/theme`, `@acme/stack` (its props name the theme's `Spacing` and intersect a declaration it
/// doesn't export) and `@acme/ids`, committed; `../app` uses them, compiled without `strict`.
fn workspace(with_typescript: bool) -> Option<Helper> {
    let ts = if with_typescript {
        match typescript() {
            Some(t) => Some(t),
            None => {
                common::skipped_without_typescript(module_path!());
                return None;
            }
        }
    } else {
        None
    };
    let h = Helper::new();
    h.remove(".bitmap");
    h.write(
        "package.json",
        &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string(),
    );
    let pkg = |name: &str, src: &str| {
        h.write(&format!("packages/{name}/package.json"), &json!({ "name": format!("@acme/{name}"), "version": "1.0.0", "main": "index.ts", "types": "index.ts" }).to_string());
        h.write(&format!("packages/{name}/index.ts"), src);
    };
    pkg("dough", "export type Grams = number;\nexport function knead(flour: Grams): number {\n  return flour;\n}\n");
    pkg(
        "theme",
        "export interface Spacing {\n  s: string;\n  xl: string;\n  xxl: string;\n}\n",
    );
    pkg("stack", STACK);
    pkg(
        "ids",
        "export function useId(): string {\n  return 'x';\n}\n",
    );
    if let Some(ts) = ts {
        std::fs::create_dir_all(h.ws.join("node_modules")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&ts, h.ws.join("node_modules").join("typescript")).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&ts, h.ws.join("node_modules").join("typescript"))
            .unwrap();
    }
    std::fs::write(h.ws.join(".gitignore"), "node_modules\n").unwrap();
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    let app = h.root.join("app");
    let w = |rel: &str, src: &str| {
        let p = app.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, src).unwrap();
    };
    w("tsconfig.json", &json!({ "compilerOptions": { "strict": false, "target": "es2022", "module": "esnext", "moduleResolution": "bundler" } }).to_string());
    w(
        "src/flight.ts",
        "import { knead } from '@acme/dough';\n\nexport const d = knead(250);\n",
    );
    w("src/layout.ts", "import { stack } from '@acme/stack';\n\nexport const a = stack({ spacing: 'xxl' });\nexport const b = stack({ spacing: 's' });\n");
    w("src/wrap.ts", "import { stack } from '@acme/stack';\n\nexport const w = stack({ wrap: 'wrap', spacing: 's' });\n");
    w(
        "src/id.ts",
        "import { useId } from '@acme/ids';\n\nexport const n: string = useId();\n",
    );
    w("src/index.ts", "export * from '@acme/dough';\n");
    Some(h)
}

const STACK: &str = "import type { Spacing } from '@acme/theme';\n\ntype BaseStackOwnProps = {\n  wrap?: 'wrap' | 'nowrap';\n};\n\nexport type StackProps = BaseStackOwnProps & { spacing?: keyof Spacing };\n\nexport function stack(props: StackProps): string {\n  return String(props.spacing);\n}\n";

fn consumer(v: &Value) -> &Value {
    &v["consumers"][0]
}

/// (file, line, verdict) of each use
fn uses(c: &Value) -> Vec<(String, u64, String)> {
    c["uses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| {
            (
                u["file"].as_str().unwrap().to_string(),
                u["line"].as_u64().unwrap(),
                u["verdict"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// `knead(flour: Grams)` → `knead(flour: 500 | 1000)`: the call passing 250 breaks - not "safe" because it passes
/// enough arguments - and the file isn't counted among those using the packages safely. The re-export passes it on.
#[test]
fn a_narrowed_parameter_breaks_the_call_with_typescript() {
    let Some(h) = workspace(true) else { return };
    h.write("packages/dough/index.ts", "export type Grams = number;\nexport function knead(flour: 500 | 1000): number {\n  return flour;\n}\n");
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = consumer(&v);
    assert_eq!(c["typescript"]["ran"], true, "{c}");
    let u = uses(c);
    assert!(
        u.contains(&("src/flight.ts".into(), 3, "breaks".into())),
        "{u:?}"
    );
    assert!(
        u.contains(&("src/index.ts".into(), 1, "re-exports".into())),
        "{u:?}"
    );
    assert!(
        !u.iter()
            .any(|(f, _, v)| f != "src/flight.ts" && v == "breaks"),
        "{u:?}"
    );
    assert_eq!(c["filesUsing"], 2, "{c}");
    assert_eq!(c["filesSafe"], 0, "{c}");
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline --repo ../app"));
    assert!(
        out.contains("breaks") && out.contains("src/flight.ts:3"),
        "{out}"
    );
    assert!(!out.contains("is safe"), "{out}");
}

/// A package whose entry points are its build output (`main`, `exports` into dist), linked into the workspace's
/// node_modules as a directory of its own (its sources linked file by file, its compiled JavaScript but no
/// declarations yet), and changed without an API change: TypeScript reads the changed package's source, not the
/// link's build output - the app's two files reach the change (the re-export too), the same count as the files
/// importing it, and the app uses it safely. Before, the link's dist/index.js counted as the package: no file reached
/// the change (0 locally, while a fresh clone without dist said 2) and the app "didn't import what changed".
#[test]
fn a_package_built_into_dist_is_judged_from_its_source_not_its_links_build_output() {
    let Some(h) = workspace(true) else { return };
    let manifest = json!({ "name": "@acme/dough", "version": "1.0.0", "type": "module", "main": "dist/index.js", "types": "dist/index.d.ts", "exports": { ".": { "types": "./dist/index.d.ts", "default": "./dist/index.js" } } });
    h.write("packages/dough/package.json", &manifest.to_string());
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "dist entry points"]);
    // the workspace link: a directory, the source linked into it, dist compiled into it
    let link = h.ws.join("node_modules/@acme/dough");
    std::fs::create_dir_all(link.join("dist")).unwrap();
    std::fs::write(link.join("package.json"), manifest.to_string()).unwrap();
    std::fs::write(
        link.join("dist/index.js"),
        "export function knead(flour) {\n  return flour;\n}\n",
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(h.ws.join("packages/dough/index.ts"), link.join("index.ts"))
        .unwrap();
    #[cfg(windows)]
    std::fs::copy(h.ws.join("packages/dough/index.ts"), link.join("index.ts")).unwrap();
    h.write("packages/dough/index.ts", "export type Grams = number;\nexport function knead(flour: Grams): number {\n  return flour * 1;\n}\n");
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = consumer(&v);
    assert_eq!(c["typescript"]["ran"], true, "{c}");
    assert_eq!(c["typescript"]["checked"], 2, "{c}");
    assert_eq!(
        (c["filesUsing"].as_u64(), c["filesSafe"].as_u64()),
        (Some(2), Some(2)),
        "{c}"
    );
    assert!(uses(c).is_empty(), "{c}");
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline --repo ../app"));
    assert!(
        !out.contains("doesn't import what changed")
            && out.contains("2 files use the package safely")
            && out.contains("2 files reaching the changes"),
        "{out}"
    );
}

/// Without TypeScript anywhere, syntax reports the call too, on its line - to review, as the change itself is (a
/// parameter's type changed) - and never as a file using the packages safely.
#[test]
fn a_narrowed_parameter_is_reported_at_the_call_with_syntax_alone() {
    let h = workspace(false).unwrap();
    h.write("packages/dough/index.ts", "export type Grams = number;\nexport function knead(flour: 500 | 1000): number {\n  return flour;\n}\n");
    let r = h.run_with(
        "impact --base HEAD --offline --repo ../app --json",
        &[("BITX_IMPACT_TYPESCRIPT", "off")],
    );
    assert!(r.ok, "{}", r.out);
    let v: Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap();
    let u = uses(consumer(&v));
    assert_eq!(
        u,
        [
            ("src/flight.ts".into(), 3, "review".into()),
            ("src/index.ts".into(), 1, "re-exports".into())
        ]
    );
    assert_eq!(consumer(&v)["filesSafe"], 0);
    assert!(consumer(&v)["typescript"].is_null(), "{v}");
}

/// The theme's `Spacing` loses `xxl`: `@acme/stack` reads the same, but `stack({ spacing: 'xxl' })` no longer
/// compiles - a break that reaches the app through the stack's API, on its line; `spacing: 's'` still compiles.
#[test]
fn a_change_through_a_dependents_api_breaks_its_users_on_their_line() {
    let Some(h) = workspace(true) else { return };
    h.write(
        "packages/theme/index.ts",
        "export interface Spacing {\n  s: string;\n  xl: string;\n}\n",
    );
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = consumer(&v);
    let breaks: Vec<(String, u64, String)> = uses(c)
        .into_iter()
        .filter(|(_, _, v)| v == "breaks")
        .collect();
    assert_eq!(
        breaks,
        [("src/layout.ts".into(), 3, "breaks".into())],
        "{c}"
    );
    let u = &c["uses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["verdict"] == "breaks")
        .unwrap();
    assert_eq!(u["package"], "@acme/stack", "{u}");
    assert_eq!(u["export"], "stack", "{u}");
}

/// `BaseStackOwnProps` isn't exported but is part of the exported `StackProps`: losing `wrap?` is an API change
/// (`StackProps.wrap` removed), and the app passing `wrap` breaks there.
#[test]
fn a_member_removed_from_an_unexported_declaration_in_an_exported_type_is_a_change() {
    let Some(h) = workspace(true) else { return };
    h.write(
        "packages/stack/index.ts",
        &STACK.replace("  wrap?: 'wrap' | 'nowrap';\n", "  gap?: number;\n"),
    );
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let changes = v["apiChanges"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|l| l.as_array().unwrap().iter())
        .collect::<Vec<_>>();
    let wrap = changes
        .iter()
        .find(|c| c["name"] == "StackProps.wrap")
        .unwrap_or_else(|| panic!("{changes:?}"));
    assert_eq!(wrap["verdict"], "breaking", "{wrap}");
    assert_eq!(wrap["change"], "removed", "{wrap}");
    let breaks: Vec<(String, u64, String)> = uses(consumer(&v))
        .into_iter()
        .filter(|(_, _, v)| v == "breaks")
        .collect();
    assert_eq!(breaks, [("src/wrap.ts".into(), 3, "breaks".into())], "{v}");
}

/// `useId(): string` → `string | undefined`: the app compiles without `strictNullChecks`, so nothing of it breaks;
/// with `strict`, the annotated use does.
#[test]
fn the_consumers_own_compiler_options_decide() {
    let Some(h) = workspace(true) else { return };
    h.write(
        "packages/ids/index.ts",
        "export function useId(): string | undefined {\n  return 'x';\n}\n",
    );
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = consumer(&v);
    assert!(!uses(c).iter().any(|(_, _, v)| v == "breaks"), "{c}");
    std::fs::write(h.root.join("app/tsconfig.json"), json!({ "compilerOptions": { "strict": true, "target": "es2022", "module": "esnext", "moduleResolution": "bundler" } }).to_string()).unwrap();
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let breaks: Vec<(String, u64, String)> = uses(consumer(&v))
        .into_iter()
        .filter(|(_, _, v)| v == "breaks")
        .collect();
    assert_eq!(breaks, [("src/id.ts".into(), 3, "breaks".into())], "{v}");
}
