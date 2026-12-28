//! `bitx impact --repo` on a library consumers import by subpath: `@acme/sdk/server/index.js`, `@acme/sdk/types.js` -
//! the files a wildcard export (`"./*": "./dist/esm/*"`) serves from build output, read here from their source. The
//! library's diff names what changed in each module the wildcard serves, a consumer's import of one reaches its source
//! (TypeScript judges it there, not "another copy"), the consumer's own TypeScript is found where pnpm keeps it, and a
//! consumer TypeScript checked none of is "not checked" - never "safe".

use crate::common;

use common::Helper;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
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

fn link(target: &Path, at: &Path) {
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, at).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(target, at).unwrap();
}

/// Where TypeScript is linked for a case: the library's workspace (found as the last fallback), the consumer's pnpm
/// store only (`app/node_modules/.pnpm/typescript@x/node_modules/typescript`), or nowhere.
#[derive(PartialEq)]
enum Ts {
    Workspace,
    ConsumerPnpmStore,
    None,
}

/// `@acme/sdk`, its modules served by `"./*": "./dist/esm/*"` (and `typesVersions`) besides `./server`, committed;
/// then `createApp` moved from `server/index.ts` to `server/express.ts` and `isError` removed from `types.ts`. And
/// `../app`, importing them by their `.js` subpaths, as published code is imported.
fn workspace(ts: Ts) -> Option<(Helper, PathBuf)> {
    let ts_dir = if ts == Ts::None {
        None
    } else {
        match common::typescript_5_package() {
            Some(t) => Some(t),
            None => {
                common::skipped_without_typescript(module_path!());
                return None;
            }
        }
    };
    let h = Helper::new();
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    let manifest = json!({
        "name": "@acme/sdk",
        "version": "1.0.0",
        "type": "module",
        "exports": {
            ".": { "import": "./dist/esm/index.js", "require": "./dist/cjs/index.js" },
            "./server": { "import": "./dist/esm/server/index.js", "require": "./dist/cjs/server/index.js" },
            "./*": { "import": "./dist/esm/*", "require": "./dist/cjs/*" }
        },
        "typesVersions": { "*": { "*": ["./dist/esm/*"] } }
    });
    h.write("packages/sdk/package.json", &manifest.to_string());
    h.write("packages/sdk/src/index.ts", "export const version = '1';\n");
    h.write("packages/sdk/src/server/index.ts", "export function createApp(): string {\n  return 'app';\n}\n\nexport class Server {}\n");
    h.write("packages/sdk/src/types.ts", "export const isError = (v: unknown): boolean => v instanceof Error;\n\nexport const isResult = (v: unknown): boolean => v !== undefined;\n");
    // (a test isn't served: never an entry point)
    h.write("packages/sdk/src/types.test.ts", "export const t = 1;\n");
    if ts == Ts::Workspace {
        link(ts_dir.as_ref().unwrap(), &h.ws.join("node_modules").join("typescript"));
    }
    std::fs::write(h.ws.join(".gitignore"), "node_modules\n").unwrap();
    git(&h, &["init", "-q"]);
    git(&h, &["add", "-A"]);
    git(&h, &["commit", "-qm", "init"]);
    h.write("packages/sdk/src/server/index.ts", "export class Server {}\n");
    h.write("packages/sdk/src/server/express.ts", "export function createApp(): string {\n  return 'app';\n}\n");
    h.write("packages/sdk/src/types.ts", "export const isResult = (v: unknown): boolean => v !== undefined;\n");
    h.write("packages/sdk/src/types.test.ts", "export const u = 1;\n");
    let app = h.root.join("app");
    let w = |rel: &str, src: &str| {
        let p = app.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, src).unwrap();
    };
    w("package.json", &json!({ "name": "app", "private": true, "type": "module" }).to_string());
    w("tsconfig.json", &json!({ "compilerOptions": { "strict": true, "target": "es2022", "module": "nodenext", "moduleResolution": "nodenext" } }).to_string());
    w("src/serve.ts", "import { createApp } from '@acme/sdk/server/index.js';\n\nexport const app = createApp();\n");
    w("src/check.ts", "import { isError, isResult } from '@acme/sdk/types.js';\n\nexport const e = isError(1) || isResult(2);\n");
    w("src/ok.ts", "import { Server } from '@acme/sdk/server/index.js';\n\nexport const s = new Server();\n");
    if ts == Ts::ConsumerPnpmStore {
        let t = ts_dir.unwrap();
        let version = std::fs::read_to_string(t.join("package.json")).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|p| p["version"].as_str().map(String::from)).unwrap();
        link(&t, &app.join("node_modules").join(".pnpm").join(format!("typescript@{version}")).join("node_modules").join("typescript"));
    }
    Some((h, app))
}

fn consumer(v: &Value) -> &Value {
    &v["consumers"][0]
}

/// (file, line, verdict) of each use to act on
fn findings(c: &Value) -> Vec<(String, u64, String)> {
    c["uses"].as_array().unwrap().iter().filter(|u| u["verdict"] != "safe").map(|u| (u["file"].as_str().unwrap().to_string(), u["line"].as_u64().unwrap(), u["verdict"].as_str().unwrap().to_string())).collect()
}

fn api_changes(v: &Value) -> Vec<(String, String)> {
    v["apiChanges"].as_object().unwrap().values().flat_map(|l| l.as_array().unwrap().iter()).map(|c| (c["name"].as_str().unwrap().to_string(), c["verdict"].as_str().unwrap().to_string())).collect()
}

/// A function removed from a module only the wildcard serves (`types.ts` as `./types.js`) is a breaking change of
/// that subpath - before, the diff listed only the explicit subpaths and the removal wasn't among the changes. A
/// module the explicit `./server` also serves (`./server/index.js`) is that entry, its change listed once; a file the
/// wildcard starts serving is an entry point added; a test isn't served.
#[test]
fn a_function_removed_from_a_module_a_wildcard_export_serves_is_breaking() {
    let (h, _) = workspace(Ts::None).unwrap();
    let v = h.json("impact --base HEAD --offline");
    let changes = api_changes(&v);
    assert!(changes.contains(&("./types.js:isError".into(), "breaking".into())), "{changes:?}");
    assert!(changes.contains(&("./server:createApp".into(), "breaking".into())), "{changes:?}");
    assert!(changes.contains(&("./server/express.js".into(), "feature".into())), "{changes:?}");
    assert!(!changes.iter().any(|(n, _)| n.starts_with("./server/index.js") || n.contains("types.test") || n.starts_with("./index.js")), "an alias's changes twice, or a test as an entry point: {changes:?}");
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline"));
    assert!(out.contains("./types.js:isError") && out.contains("export removed"), "{out}");
}

/// `import … from '@acme/sdk/server/index.js'` (and `/types.js`): resolved through the wildcard to the library's
/// source, so TypeScript judges it - the moved `createApp` and the removed `isError` break on their lines, the
/// untouched `Server` is safe. Before, those imports found "another copy": "safe", 0 files reaching the changes.
#[test]
fn a_subpath_js_import_through_a_wildcard_export_breaks_on_its_line() {
    let Some((h, _)) = workspace(Ts::Workspace) else { return };
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = consumer(&v);
    assert_eq!(c["typescript"]["ran"], true, "{c}");
    assert!(c["typescript"]["unreached"].is_null(), "{c}");
    assert_eq!(c["verdict"], "breaks", "{c}");
    let f = findings(c);
    assert!(f.contains(&("src/serve.ts".into(), 1, "breaks".into())), "{f:?}");
    assert!(f.contains(&("src/check.ts".into(), 1, "breaks".into())), "{f:?}");
    assert!(!f.iter().any(|(file, _, _)| file == "src/ok.ts"), "{f:?}");
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline --repo ../app"));
    assert!(out.contains("src/serve.ts:1") && out.contains("src/check.ts:1") && !out.contains("another copy"), "{out}");
}

/// A consumer whose TypeScript is only in pnpm's store (`node_modules/.pnpm/typescript@x/…`, not hoisted) and not in
/// the library's workspace: found there and run - before, the worker looked for it in the library's repository and
/// fell to syntax ("typescript isn't installed: ENOENT … lstat '<library>/node_modules/@teambit'").
#[test]
fn a_consumers_typescript_only_in_the_pnpm_store_is_found() {
    let Some((h, _)) = workspace(Ts::ConsumerPnpmStore) else { return };
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = consumer(&v);
    assert_eq!(c["typescript"]["ran"], true, "{c}");
    assert_eq!(c["confidence"], "type-checked", "{c}");
    assert!(findings(c).contains(&("src/serve.ts".into(), 1, "breaks".into())), "{c}");
}

/// No TypeScript for the consumer anywhere: said of the consumer (never a path in the library's repository), and a
/// consumer whose imports syntax finds nothing in is "not checked" - text, markdown and JSON - never "safe".
#[test]
fn a_consumer_nothing_type_checked_is_not_checked_never_safe() {
    let (h, app) = workspace(Ts::None).unwrap();
    // only what didn't change
    std::fs::remove_file(app.join("src/serve.ts")).unwrap();
    std::fs::remove_file(app.join("src/check.ts")).unwrap();
    let out = common::strip_ansi(&h.bit("impact --base HEAD --offline --repo ../app"));
    assert!(out.contains("TypeScript didn't run: TypeScript isn't installed for this repository") && !out.contains("@teambit"), "{out}");
    assert!(out.contains("not checked · 1 file imports the package, none of it type-checked"), "{out}");
    assert!(!out.lines().any(|l| l.trim_start().starts_with("safe")) && !out.contains("safely"), "{out}");
    let v = h.json("impact --base HEAD --offline --repo ../app");
    let c = consumer(&v);
    assert_eq!((c["verdict"].as_str(), c["confidence"].as_str()), (Some("not-checked"), Some("syntax-only")), "{c}");
    let md = h.bit("impact --base HEAD --offline --repo ../app --markdown");
    assert!(md.contains("not checked: 1 file imports the package") && !md.contains("is safe"), "{md}");
    // (TypeScript turned off: the same)
    let r = h.run_with("impact --base HEAD --offline --repo ../app", &[("BITX_IMPACT_TYPESCRIPT", "off")]);
    let out = common::strip_ansi(&r.out);
    assert!(out.contains("not checked") && out.contains("TypeScript didn't run"), "{out}");
}
