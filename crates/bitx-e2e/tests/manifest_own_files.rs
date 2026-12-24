//! A manifest-mode package's own package.json and tsconfig.json are its files: its Version records them, export ships
//! them, and a fresh import writes them back - its scripts and its tsconfig `paths` aliases come along. Imported into a
//! .bitmap workspace it stays clean, an alias isn't a missing package, and it builds with its own build script. The
//! `.env` files git tracks in a package are never recorded (they may hold secrets): tag, status and export say so.

use crate::common;

use common::Helper;
use serde_json::json;

const R: &str = "acme";

/// `packages/app`: a Vite-style app (private, its own build and test scripts, tsconfig `paths` `@/*` → `./src/*`,
/// imports through the alias); `packages/lib`: a plain package. In git.
fn repo() -> Helper {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    h.write(".gitignore", "node_modules\n.bit/\ndist/\n");
    h.write(
        "packages/app/package.json",
        &serde_json::to_string_pretty(&json!({
            "name": "@acme/app",
            "private": true,
            "version": "1.0.0",
            "type": "module",
            "scripts": { "build": "node build.cjs", "test": "node -e \"process.exit(0)\"" }
        }))
        .unwrap(),
    );
    h.write("packages/app/tsconfig.json", &serde_json::to_string_pretty(&json!({ "compilerOptions": { "baseUrl": ".", "paths": { "@/*": ["./src/*"] }, "jsx": "react-jsx" }, "include": ["src"] })).unwrap());
    h.write("packages/app/build.cjs", "require('fs').mkdirSync('dist', { recursive: true });\nrequire('fs').writeFileSync('dist/built-by-own-script.txt', 'yes');\n");
    h.write("packages/app/src/main.ts", "import { client } from '@/client';\nimport { tools } from '@/lib/tools';\nexport const app = client + tools;\n");
    h.write("packages/app/src/client.ts", "export const client = 1;\n");
    h.write("packages/app/src/lib/tools.ts", "export const tools = 2;\n");
    h.write("packages/app/.env", "SECRET=1\n");
    h.write("packages/lib/package.json", &serde_json::to_string_pretty(&json!({ "name": "@acme/lib", "version": "1.0.0", "main": "index.js" })).unwrap());
    h.write("packages/lib/index.js", "module.exports = 1;\n");
    h.git(&["init", "-q"]);
    h.git(&["add", "-A"]);
    h.git(&["add", "-f", "packages/app/.env"]);
    h.git(&["commit", "-qm", "init"]);
    h
}

fn files_of(h: &Helper, id: &str) -> Vec<String> {
    let v = h.json(&format!("cat-component {id}@latest"));
    let mut out: Vec<String> = v["files"].as_array().into_iter().flatten().filter_map(|f| f["relativePath"].as_str().map(String::from)).collect();
    out.sort();
    out
}

#[test]
fn a_manifest_packages_own_files_survive_export_and_a_fresh_import() {
    let h = repo();
    // the package's own files, its .env left out and said so
    let st = h.bit("status");
    assert!(st.contains("not recorded: packages/app/.env"), "{st}");
    let tag = h.bit("tag -m first");
    assert!(tag.contains("tagged"), "{tag}");
    assert!(tag.contains("not recorded: packages/app/.env"), "{tag}");
    let recorded = files_of(&h, &format!("{R}/app"));
    for f in ["package.json", "tsconfig.json", "build.cjs", "src/main.ts"] {
        assert!(recorded.contains(&f.to_string()), "{f} not recorded: {recorded:?}");
    }
    assert!(!recorded.iter().any(|f| f.contains(".env")), "{recorded:?}");
    assert_eq!(h.json("status")["modifiedComponents"], json!([]), "clean after the tag");
    let export = h.bit("export");
    assert!(export.contains("exported"), "{export}");

    // a fresh workspace importing it: the same files, clean, no alias read as a package, its own build script
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/app -x"));
    let dir = b.bitmap()[&format!("{R}/app")]["rootDir"].as_str().map(String::from).unwrap_or_else(|| format!("{R}/app"));
    for f in ["package.json", "tsconfig.json", "build.cjs", "src/main.ts", "src/client.ts"] {
        assert_eq!(b.read(&format!("{dir}/{f}")), h.read(&format!("packages/app/{f}")), "{f}");
    }
    assert!(!b.path(&format!("{dir}/.env")).exists());
    let st = b.json("status");
    assert_eq!(st["modifiedComponents"], json!([]), "{st}");
    assert_eq!(st["dependencyUpdateComponents"], json!([]), "{st}");
    let issues = st["componentsWithIssues"].to_string();
    assert!(!issues.contains("@/client") && !issues.contains("@/lib"), "{st}");
    let deps = b.bit(&format!("deps get {R}/app"));
    assert!(!deps.contains("@/client") && !deps.contains("@/lib"), "{deps}");
    let built = b.bit("build -u");
    assert!(built.contains("its own build script"), "{built}");
    assert!(b.path(&format!("{dir}/dist/built-by-own-script.txt")).is_file(), "{built}");
}

/// A .bitmap component whose Version never recorded a package.json keeps legacy's rule: a package.json in its folder
/// isn't a file of it.
#[test]
fn a_bitmap_components_stray_package_json_is_still_ignored() {
    let h = Helper::new();
    h.write("comp/index.js", "module.exports = 1;\n");
    h.bit("add comp");
    h.bit("tag -m first");
    h.write("comp/package.json", "{ \"name\": \"stray\" }\n");
    h.write("comp/tsconfig.json", "{}\n");
    assert_eq!(h.json("status")["modifiedComponents"], json!([]));
}
