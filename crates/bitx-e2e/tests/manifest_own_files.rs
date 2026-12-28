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

/// `comps/card` and `comps/button`, card's tsconfig extending the root's, whose `paths` map `@<scope>/*` to `comps/*`;
/// card imports the button through it
fn aliased_components(h: &Helper, scope: &str) {
    h.write("tsconfig.json", &json!({ "compilerOptions": { "baseUrl": ".", "paths": { format!("@{scope}/*"): ["comps/*"] } } }).to_string());
    h.write("comps/card/tsconfig.json", &json!({ "extends": "../../tsconfig.json" }).to_string());
    h.write("comps/card/index.ts", &format!("import {{ button }} from '@{scope}/button';\nexport const card = button;\n"));
    h.write("comps/button/index.ts", "export const button = 1;\n");
}

fn depends_on_button(h: &Helper, card: &str) -> bool {
    let v = h.json(&format!("cat-component {card}@latest"));
    v["dependencies"].to_string().contains("button")
}

/// A tsconfig alias pointing at a workspace component (`@acme/*` → `comps/*`, through the root config the
/// component's extends) is still that component dependency - in manifest mode and in a .bitmap workspace.
#[test]
fn an_alias_to_a_workspace_component_keeps_the_dependency() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["comps/*"] }).to_string());
    aliased_components(&h, R);
    h.write("comps/card/package.json", &json!({ "name": "@acme/card", "version": "1.0.0", "main": "index.ts" }).to_string());
    h.write("comps/button/package.json", &json!({ "name": "@acme/button", "version": "1.0.0", "main": "index.ts" }).to_string());
    h.bit("tag -m first");
    assert!(depends_on_button(&h, &format!("{R}/card")), "manifest mode");

    let b = Helper::new();
    aliased_components(&b, "my-scope");
    b.bit("add comps/card comps/button");
    b.bit("tag -m first");
    assert!(depends_on_button(&b, "my-scope/card"), ".bitmap workspace");
}

/// `baseUrl: "."` with a local folder named like a package (`lodash/`): the import is the package, not the folder.
#[test]
fn a_folder_named_like_a_package_is_not_an_alias() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    h.write("packages/util/package.json", &json!({ "name": "@acme/util", "version": "1.0.0", "main": "index.ts" }).to_string());
    h.write("packages/util/tsconfig.json", &json!({ "compilerOptions": { "baseUrl": "." } }).to_string());
    h.write("packages/util/index.ts", "import { chunk } from 'lodash';\nexport const util = chunk;\n");
    h.write("packages/util/lodash/helpers.ts", "export const h = 1;\n");
    let st = h.json("status");
    assert!(st["componentsWithIssues"].to_string().contains("lodash"), "{st}");
}

/// A package whose tests import it by its own name (as a type test imports the package, through its `exports`): no
/// dependency on itself and no issue in manifest mode, and imported fresh into a .bitmap workspace it's clean, with the
/// dependencies it had.
#[test]
fn a_package_testing_itself_by_name_imports_clean() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    h.write(".gitignore", "node_modules\n.bit/\n");
    h.write(
        "packages/self/package.json",
        &serde_json::to_string_pretty(&json!({ "name": "@acme/self", "version": "1.0.0", "main": "index.js", "exports": { ".": "./index.js" } })).unwrap(),
    );
    h.write("packages/self/index.js", "module.exports = 1;\n");
    h.write("packages/self/test/self.test.js", "const self = require('@acme/self');\nmodule.exports = self;\n");
    h.git(&["init", "-q"]);
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "init"]);
    let st = h.json("status");
    assert_eq!(st["componentsWithIssues"], json!([]), "{st}");
    h.bit("tag -m first");
    let id = format!("{R}/self");
    let deps = |h: &Helper| {
        let v = h.json(&format!("cat-component {id}@latest"));
        (v["dependencies"].clone(), v["devDependencies"].clone(), v["packageDependencies"].clone(), v["devPackageDependencies"].clone())
    };
    let source = deps(&h);
    assert!(!source.1.to_string().contains("self"), "{source:?}");
    h.bit("export");

    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {id} -x"));
    let st = b.json("status");
    assert!(!st["componentsWithIssues"].to_string().contains("SelfReference"), "{st}");
    assert!(!st["componentsWithIssues"].to_string().contains("\"isTagBlocker\":true"), "{st}");
    assert_eq!(st["modifiedComponents"], json!([]), "{st}");
    assert_eq!(deps(&b), source);
    // (a runtime file reaching itself by its package name is still legacy's SelfReference)
    b.write(&format!("{}/index.js", b.bitmap()[&id]["rootDir"].as_str().map(String::from).unwrap_or_else(|| id.clone())), "module.exports = require('@acme/self/package.json');\n");
    assert!(b.json("status")["componentsWithIssues"].to_string().contains("SelfReference"));
}

/// A pnpm-style monorepo of packages building themselves: `math` (its entry points in `dist`, built by its script,
/// its tsconfig extending the repo's base) and `format`, whose build script loads `math` by name.
fn monorepo() -> Helper {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    h.write(".gitignore", "node_modules\n.bit/\ndist/\n");
    h.write("tsconfig.base.json", &json!({ "compilerOptions": { "strict": true } }).to_string());
    h.write(
        "packages/math/package.json",
        &serde_json::to_string_pretty(&json!({
            "name": "@acme/math",
            "version": "1.0.0",
            "main": "dist/index.js",
            "types": "dist/index.d.ts",
            "exports": { ".": { "types": "./dist/index.d.ts", "default": "./dist/index.js" } },
            "scripts": { "build": "node build.cjs", "test": "node -e \"if (require('@acme/math').add(1, 2) !== 3) process.exit(1)\"" }
        }))
        .unwrap(),
    );
    h.write("packages/math/tsconfig.json", &json!({ "extends": "../../tsconfig.base.json", "include": ["src"] }).to_string());
    h.write("packages/math/src/index.js", "exports.add = (a, b) => a + b;\n");
    h.write(
        "packages/math/build.cjs",
        "const fs = require('fs');\nfs.mkdirSync('dist', { recursive: true });\nfs.copyFileSync('src/index.js', 'dist/index.js');\nfs.writeFileSync('dist/index.d.ts', 'export declare const add: (a: number, b: number) => number;\\n');\n",
    );
    h.write(
        "packages/format/package.json",
        &serde_json::to_string_pretty(&json!({
            "name": "@acme/format",
            "version": "1.0.0",
            "main": "dist/index.js",
            "dependencies": { "@acme/math": "workspace:*" },
            "scripts": { "build": "node build.cjs", "test": "node -e \"if (require('@acme/format') !== '3') process.exit(1)\"" }
        }))
        .unwrap(),
    );
    h.write("packages/format/src/index.js", "module.exports = String(require('@acme/math').add(1, 2));\n");
    // (the build loads math by its name: through math's own entry points, there once math has built)
    h.write(
        "packages/format/build.cjs",
        "const fs = require('fs');\nrequire('@acme/math').add(1, 2);\nfs.mkdirSync('dist', { recursive: true });\nfs.copyFileSync('src/index.js', 'dist/index.js');\n",
    );
    h.git(&["init", "-q"]);
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "init"]);
    h
}

/// A package building itself is linked as pnpm links a `workspace:*` dependency - its own package.json, entry points
/// and version - so its dependents resolve its build output; builds run dependencies first, and `tag --build` builds
/// with the packages' own scripts, recording their output. A tsconfig extending a file outside the package is warned
/// about at the tag (a build from the scope can't read it).
#[test]
fn a_package_building_itself_links_and_builds_as_its_own_package() {
    let h = monorepo();
    h.bit("install");
    let link: serde_json::Value = serde_json::from_str(&h.read("node_modules/@acme/math/package.json")).unwrap();
    assert_eq!(link["main"], "dist/index.js", "{link}");
    assert_eq!(link["types"], "dist/index.d.ts", "{link}");
    assert_eq!(link["version"], "1.0.0", "{link}");
    assert_eq!(link["exports"]["."]["default"], "./dist/index.js", "{link}");
    let built = h.bit("build -u");
    assert!(built.contains("its own build script"), "{built}");
    let tag = h.bit("tag --build -m first");
    assert!(tag.contains("tagged"), "{tag}");
    assert!(tag.contains("its tsconfig.json extends ../../tsconfig.base.json, outside the component"), "{tag}");
    assert!(tag.contains("own build scripts"), "{tag}");
    let arts = h.bit(&format!("artifacts {R}/math"));
    assert!(arts.contains("dist/index.js") && arts.contains("dist/index.d.ts"), "{arts}");
}

/// `bitx sign` from a bare scope builds a package that builds itself with its own build script, as `bitx build` does:
/// dependencies first, their output recorded.
#[test]
fn sign_builds_a_package_building_itself_with_its_own_script() {
    let h = monorepo();
    h.bit("install");
    h.bit("tag --skip-build -m first");
    h.bit("export");
    let head = |name: &str| h.json(&format!("cat-component {R}/{name}"))["head"].as_str().unwrap().to_string();
    let (math, format) = (format!("{R}/math@{}", head("math")), format!("{R}/format@{}", head("format")));
    let signer = h.root.join("signer");
    std::fs::create_dir_all(&signer).unwrap();
    let run = |line: &str| {
        let out = std::process::Command::new(common::bin()).current_dir(&signer).args(line.split_whitespace()).env("HOME", h.root.join("home")).env("CI", "1").output().unwrap();
        (out.status.success(), common::strip_ansi(&format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))))
    };
    assert!(run("init --bare signer").0);
    let p = signer.join("scope.json");
    let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][R] = json!(format!("file://{}", h.root.join(R).display()));
    std::fs::write(&p, v.to_string()).unwrap();
    let (ok, out) = run(&format!("sign {math} {format} --save-locally --legacy-output"));
    assert!(ok, "{out}");
    assert!(out.contains("were signed with build-status \"succeed\""), "{out}");
    let (ok, v) = run(&format!("cat-component {math} --scope {}", signer.display()));
    assert!(ok, "{v}");
    let v: serde_json::Value = serde_json::from_str(&v[v.find('{').unwrap_or(0)..]).unwrap();
    let builder = v["extensions"].as_array().into_iter().flatten().find(|e| e["name"] == "teambit.pipelines/builder").map(|e| e["data"].to_string()).unwrap_or_default();
    assert!(builder.contains("dist/index.js") && builder.contains("bitx.package/script"), "{builder}");
}

/// A single Vite-style app at the repository root (its own build and test scripts, tsconfig `paths` `@/*` → `src`), in
/// git with no origin remote: `ci merge --build --skip-push` tags it, builds it with its own scripts (not the env's
/// compiler, which can't resolve the alias) and exports - nothing to pull, nothing pushed.
#[test]
fn ci_merge_builds_an_app_with_its_own_scripts() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    h.write(".gitignore", "node_modules\n.bit/\ndist/\n");
    h.write(
        "package.json",
        &serde_json::to_string_pretty(&json!({
            "name": "site",
            "private": true,
            "version": "0.1.0",
            "type": "module",
            "scripts": { "build": "node build.cjs", "test": "node -e \"process.exit(0)\"" }
        }))
        .unwrap(),
    );
    h.write("tsconfig.json", &json!({ "compilerOptions": { "baseUrl": ".", "paths": { "@/*": ["./src/*"] } }, "include": ["src"] }).to_string());
    h.write("index.html", "<script type=\"module\" src=\"/src/main.ts\"></script>\n");
    h.write("src/main.ts", "import { greet } from '@/greet';\nexport const msg: string = greet('x');\n");
    h.write("src/greet.ts", "export const greet = (n: string): string => `hi ${n}`;\n");
    h.write("build.cjs", "const fs = require('fs');\nfs.mkdirSync('dist', { recursive: true });\nfs.writeFileSync('dist/index.html', '<html></html>');\n");
    h.git(&["init", "-q", "-b", "main"]);
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "init"]);
    let r = h.run("ci merge --build --skip-push");
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("no origin remote: nothing to pull"), "{}", r.out);
    assert!(r.out.contains("[Script: build]") && r.out.contains("[Script: test]"), "{}", r.out);
    assert!(!r.out.contains("@/greet"), "{}", r.out);
    let arts = h.bit(&format!("artifacts {R}/site"));
    assert!(arts.contains("dist/index.html"), "{arts}");
}

/// A manifest-mode package's package.json `description` and `keywords` are its docs' description and labels (what Bit
/// Cloud shows), unless its docs file sets them.
#[test]
fn a_packages_description_and_keywords_are_its_docs() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    h.write(".gitignore", "node_modules\n.bit/\n");
    h.write("packages/plain/package.json", &json!({ "name": "@acme/plain", "version": "1.0.0", "main": "index.js", "description": "Adds numbers", "keywords": ["math", "add"] }).to_string());
    h.write("packages/plain/index.js", "module.exports = 1;\n");
    h.write("packages/documented/package.json", &json!({ "name": "@acme/documented", "version": "1.0.0", "main": "index.js", "description": "From the manifest", "keywords": ["x"] }).to_string());
    h.write("packages/documented/index.js", "module.exports = 1;\n");
    h.write("packages/documented/documented.docs.mdx", "---\ndescription: From the docs\n---\n\n# Documented\n");
    h.git(&["init", "-q"]);
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "init"]);
    h.bit("tag -m first");
    let props = |name: &str| {
        let v = h.json(&format!("cat-component {R}/{name}@latest"));
        v["extensions"].as_array().into_iter().flatten().find(|e| e["name"] == "teambit.docs/docs").map(|e| e["data"]["doc"].clone()).unwrap_or_default()
    };
    let doc = props("plain");
    assert_eq!(doc["filePath"], "package.json", "{doc}");
    assert_eq!(doc["props"], json!([{ "name": "description", "value": "Adds numbers" }, { "name": "labels", "value": ["math", "add"] }]), "{doc}");
    let doc = props("documented");
    let p = doc["props"].as_array().cloned().unwrap_or_default();
    assert!(p.contains(&json!({ "name": "description", "value": "From the docs" })) && p.contains(&json!({ "name": "labels", "value": ["x"] })), "{doc}");
    assert!(!doc.to_string().contains("From the manifest"), "{doc}");
}

/// A plain .bitmap component (no package.json of its own recorded) whose spec file imports it by its package name is
/// legacy's SelfReference, a tag blocker - tests included.
#[test]
fn a_bitmap_components_test_importing_itself_is_a_self_reference() {
    let h = Helper::new();
    h.write("comp/index.js", "module.exports = 1;\n");
    h.write("comp/index.spec.js", "module.exports = 1;\n");
    h.bit("add comp");
    h.bit("tag -m first");
    h.bit("install");
    h.write("comp/index.spec.js", "const c = require('@my-scope/comp');\nmodule.exports = c;\n");
    let st = h.json("status");
    assert!(st["componentsWithIssues"].to_string().contains("SelfReference"), "{st}");
}

/// A plain `tag` (no `--build`) in a workspace with a file:// remote compiles and packs as before: it never runs a
/// package's own build or test script - `--build` does.
#[test]
fn a_plain_tag_runs_no_own_scripts() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    h.write(".gitignore", "node_modules\n.bit/\ndist/\n");
    h.write(
        "packages/app/package.json",
        &serde_json::to_string_pretty(&json!({ "name": "@acme/app", "version": "1.0.0", "main": "dist/index.js",
            "scripts": { "build": "node -e \"require('fs').mkdirSync('dist',{recursive:true});require('fs').writeFileSync('dist/index.js','1');require('fs').appendFileSync('../../build-ran.txt','b')\"",
                         "test": "node -e \"require('fs').appendFileSync('../../test-ran.txt','t')\"" } }))
        .unwrap(),
    );
    h.write("packages/app/src/index.js", "module.exports = 1;\n");
    h.git(&["init", "-q"]);
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "init"]);
    let out = h.bit("tag -m first");
    assert!(out.contains("tagged"), "{out}");
    let (b, t) = (h.path("build-ran.txt").exists(), h.path("test-ran.txt").exists());
    assert!(!b && !t, "a plain tag ran the package's own scripts: build={b} test={t}\n{out}");
    h.write("packages/app/src/index.js", "module.exports = 2;\n");
    h.bit("tag --build -m second");
    assert!(h.path("build-ran.txt").exists() && h.path("test-ran.txt").exists());
}

/// The order of a package.json's `exports` conditions is how Node and TypeScript resolve it (`types` first): a
/// reordered `exports` is a modified package, not a release-only difference.
#[test]
fn reordered_exports_conditions_are_a_change() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    h.write(".gitignore", "node_modules\n.bit/\n");
    h.write(
        "packages/lib/package.json",
        &serde_json::to_string_pretty(&json!({ "name": "@acme/lib", "version": "1.0.0", "main": "index.js", "exports": { ".": { "default": "./index.js", "types": "./index.d.ts" } } })).unwrap(),
    );
    h.write("packages/lib/index.js", "module.exports = 1;\n");
    h.write("packages/lib/index.d.ts", "declare const x: number; export = x;\n");
    h.git(&["init", "-q"]);
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "init"]);
    h.bit("tag -m first");
    assert_eq!(h.json("status")["modifiedComponents"], json!([]), "clean after the tag");
    // (its own version bumped, as a release writes it: still clean)
    let pj = h.read("packages/lib/package.json");
    let mut v: serde_json::Value = serde_json::from_str(&pj).unwrap();
    v["version"] = json!("1.0.1");
    h.write("packages/lib/package.json", &serde_json::to_string_pretty(&v).unwrap());
    assert_eq!(h.json("status")["modifiedComponents"], json!([]), "a release-only difference");
    v["exports"]["."] = json!({ "types": "./index.d.ts", "default": "./index.js" });
    h.write("packages/lib/package.json", &serde_json::to_string_pretty(&v).unwrap());
    let st = h.json("status");
    assert!(st["modifiedComponents"].to_string().contains("lib"), "{st}");
}

/// Builds with the packages' own scripts skip a package whose dependency's build failed, naming it.
#[test]
fn a_dependents_own_build_is_skipped_when_its_dependency_fails() {
    let h = monorepo();
    h.write("packages/math/build.cjs", "process.exit(1);\n");
    h.write("packages/format/build.cjs", "require('fs').writeFileSync('../../format-built.txt', 'x');\n");
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "math fails"]);
    h.bit("install");
    let r = h.run("tag --build -m first");
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("its dependency acme/math failed to build"), "{}", r.out);
    assert!(!h.path("format-built.txt").exists(), "{}", r.out);
}

/// A pnpm-style monorepo of `packages/<dir>` with these package.jsons and files, committed.
fn packages(pkgs: &[(&str, serde_json::Value, &[(&str, &str)])]) -> Helper {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    h.write("package.json", &json!({ "name": "root", "private": true, "workspaces": ["packages/*"] }).to_string());
    h.write(".gitignore", "node_modules\n.bit/\ndist/\n");
    for (dir, pj, files) in pkgs {
        h.write(&format!("packages/{dir}/package.json"), &serde_json::to_string_pretty(pj).unwrap());
        for (f, c) in *files {
            h.write(&format!("packages/{dir}/{f}"), c);
        }
    }
    h.git(&["init", "-q"]);
    h.git(&["add", "-A"]);
    h.git(&["commit", "-qm", "init"]);
    h
}

/// a build script line appending the package's name to `order.txt` at the repo's root
const MARK: &str = "require('fs').appendFileSync('../../order.txt', require('./package.json').name + '\\n');";

/// An app building itself on an env-built workspace package (no build script of its own): `tag --build` builds the
/// package first, so the app's build finds it.
#[test]
fn an_app_building_itself_builds_after_the_env_built_package_it_uses() {
    let h = packages(&[
        ("lib", json!({ "name": "@acme/lib", "private": true, "version": "1.0.0", "main": "index.js" }), &[("index.js", "module.exports = 41;\n")]),
        (
            "app",
            json!({ "name": "@acme/app", "private": true, "version": "1.0.0", "main": "dist/index.js", "dependencies": { "@acme/lib": "workspace:*" },
                "scripts": { "build": format!("node -e \"{MARK} require('@acme/lib'); require('fs').mkdirSync('dist',{{recursive:true}}); require('fs').writeFileSync('dist/index.js','1')\"") } }),
            &[("src/index.js", "module.exports = require('@acme/lib') + 1;\n")],
        ),
    ]);
    h.bit("install");
    let r = h.run("tag --build -m first");
    assert!(r.ok, "{}", r.out);
    assert_eq!(std::fs::read_to_string(h.path("order.txt")).unwrap_or_default(), "@acme/app\n", "{}", r.out);
}

/// A package building itself that fails: an env-built package depending on it isn't built, naming it.
#[test]
fn an_env_built_dependent_of_a_failed_own_build_is_not_built() {
    let h = packages(&[
        ("lib", json!({ "name": "@acme/lib", "private": true, "version": "1.0.0", "main": "dist/index.js", "scripts": { "build": "node -e \"process.exit(3)\"" } }), &[("src/index.js", "module.exports = 1;\n")]),
        ("site", json!({ "name": "@acme/site", "private": true, "version": "1.0.0", "main": "index.js", "dependencies": { "@acme/lib": "workspace:*" } }), &[("index.js", "module.exports = require('@acme/lib');\n")]),
        ("free", json!({ "name": "@acme/free", "private": true, "version": "1.0.0", "main": "index.js" }), &[("index.js", "module.exports = 2;\n")]),
    ]);
    h.bit("install");
    let r = h.run("tag --build -m first");
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("its dependency acme/lib failed to build"), "{}", r.out);
}

/// A dependency whose test script fails: its dependents aren't built - with `--loose` (tests left out of the verdict)
/// they are.
#[test]
fn a_failed_test_script_skips_dependents_unless_loose() {
    let mk = || {
        let built = |n: &str| format!("node -e \"{MARK} require('fs').mkdirSync('dist',{{recursive:true}});require('fs').writeFileSync('dist/index.js','{n}')\"");
        packages(&[
            (
                "a",
                json!({ "name": "@acme/a", "private": true, "version": "1.0.0", "main": "dist/index.js", "scripts": { "build": "node -e \"require('fs').mkdirSync('dist',{recursive:true});require('fs').writeFileSync('dist/index.js','module.exports=1')\"", "test": "node -e \"process.exit(1)\"" } }),
                &[("src/index.js", "module.exports = 1;\n")],
            ),
            ("b", json!({ "name": "@acme/b", "private": true, "version": "1.0.0", "main": "dist/index.js", "dependencies": { "@acme/a": "workspace:*" }, "scripts": { "build": built("2") } }), &[("src/index.js", "module.exports = 2;\n")]),
            ("c", json!({ "name": "@acme/c", "private": true, "version": "1.0.0", "main": "dist/index.js", "dependencies": { "@acme/b": "workspace:*" }, "scripts": { "build": built("3") } }), &[("src/index.js", "module.exports = 3;\n")]),
        ])
    };
    let h = mk();
    h.bit("install");
    let r = h.run("tag --build -m first");
    let order = std::fs::read_to_string(h.path("order.txt")).unwrap_or_default();
    assert!(!r.ok && order.is_empty(), "b and c built after a's tests failed: {order:?}\n{}", r.out);
    let h = mk();
    h.bit("install");
    let r = h.run("tag --build --loose -m first");
    let order = std::fs::read_to_string(h.path("order.txt")).unwrap_or_default();
    assert!(r.ok && order.contains("@acme/b") && order.contains("@acme/c"), "{order:?}\n{}", r.out);
}

/// A cycle across the two kinds (an env-built package dev-depending on an app building itself, which depends on it)
/// still builds: the env-built one first.
#[test]
fn a_cycle_across_the_kinds_builds() {
    let h = packages(&[
        ("lib", json!({ "name": "@acme/lib", "private": true, "version": "1.0.0", "main": "index.js", "devDependencies": { "@acme/app": "workspace:*" } }), &[("index.js", "module.exports = 1;\n")]),
        (
            "app",
            json!({ "name": "@acme/app", "private": true, "version": "1.0.0", "main": "dist/index.js", "dependencies": { "@acme/lib": "workspace:*" },
                "scripts": { "build": "node -e \"require('fs').mkdirSync('dist',{recursive:true});require('fs').writeFileSync('dist/index.js','1')\"" } }),
            &[("src/index.js", "module.exports = 2;\n")],
        ),
    ]);
    h.bit("install");
    let r = h.run("tag --build -m first");
    assert!(r.ok, "{}", r.out);
}

/// A published env-built package (`@ci/lib`, its own name: the env's tag pipeline publishes it, to the case's
/// registry) and an app building itself on it.
fn published_lib_and_app(app_build: &str) -> (Helper, common::NpmRegistry) {
    let h = packages(&[
        ("lib", json!({ "name": "@ci/lib", "version": "1.0.0", "main": "index.js" }), &[("index.js", "module.exports = 1;\n")]),
        (
            "app",
            json!({ "name": "@acme/app", "private": true, "version": "1.0.0", "main": "dist/index.js", "dependencies": { "@ci/lib": "workspace:*" }, "scripts": { "build": app_build } }),
            &[("src/index.js", "module.exports = require('@ci/lib');\n")],
        ),
    ]);
    let reg = h.npm_registry(&["@ci"]);
    h.bit("install");
    (h, reg)
}

/// The tag pipeline (PublishComponents among its tasks) never runs after an env-built wave while a later wave can
/// still fail: the app building itself after the package fails, so nothing is published and no tag pipeline task ran.
#[test]
fn no_tag_pipeline_runs_when_a_later_wave_fails() {
    let (h, reg) = published_lib_and_app("node -e \"process.exit(4)\"");
    let r = h.run("tag --build -m first");
    assert!(!r.ok, "{}", r.out);
    assert!(r.out.contains("build script"), "{}", r.out);
    // (PreparePackages is the build pipeline's; PublishComponents the tag pipeline's)
    assert!(!r.out.contains("PublishComponents"), "a tag pipeline task ran:\n{}", r.out);
    assert!(reg.packument("@ci/lib").is_none(), "@ci/lib was published before the app's build failed");
}

/// When every wave built, the tag pipeline runs once, after them: the env-built package is published.
#[test]
fn the_tag_pipeline_runs_once_every_wave_built() {
    let (h, reg) = published_lib_and_app("node -e \"require('fs').mkdirSync('dist',{recursive:true});require('fs').writeFileSync('dist/index.js','1')\"");
    let r = h.run("tag --build -m first");
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("PublishComponents"), "{}", r.out);
    assert!(reg.packument("@ci/lib").is_some(), "@ci/lib wasn't published:\n{}", r.out);
}

/// Packages building themselves build in the component graph's order: one importing another it doesn't declare in its
/// package.json still builds after it.
#[test]
fn own_builds_follow_the_component_graph_not_only_package_json() {
    let h = packages(&[
        (
            "a",
            json!({ "name": "@acme/a", "private": true, "version": "1.0.0", "main": "dist/index.js",
                "scripts": { "build": format!("node -e \"setTimeout(() => {{ {MARK} require('fs').mkdirSync('dist',{{recursive:true}}); require('fs').writeFileSync('dist/index.js','module.exports=1') }}, 1500)\"") } }),
            &[("src/index.js", "module.exports = 1;\n")],
        ),
        (
            "b",
            json!({ "name": "@acme/b", "private": true, "version": "1.0.0", "main": "dist/index.js",
                "scripts": { "build": format!("node -e \"{MARK} if (!require('fs').existsSync('../a/dist/index.js')) process.exit(5); require('fs').mkdirSync('dist',{{recursive:true}}); require('fs').writeFileSync('dist/index.js','1')\"") } }),
            &[("src/index.js", "module.exports = require('@acme/a');\n")],
        ),
    ]);
    h.bit("install");
    let r = h.run("tag --build -m first");
    assert!(r.ok, "{}", r.out);
    assert_eq!(std::fs::read_to_string(h.path("order.txt")).unwrap_or_default(), "@acme/a\n@acme/b\n", "{}", r.out);
}

/// `id@latest`'s buildStatus and its artifacts' files (`<artifact name>:<path>`)
fn build_record(h: &Helper, id: &str) -> (String, Vec<String>) {
    let v = h.json(&format!("cat-component {id}@latest"));
    let files = v["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|e| e["data"]["artifacts"].as_array().cloned().unwrap_or_default())
        .flat_map(|a| a["files"].as_array().cloned().unwrap_or_default().into_iter().map(move |f| format!("{}:{}", a["name"].as_str().unwrap_or(""), f["relativePath"].as_str().unwrap_or(""))))
        .collect();
    (v["buildStatus"].as_str().unwrap_or("").to_string(), files)
}

/// `--ignore-build-errors` keeps the versions when an app building itself fails after an env-built wave: the
/// env-built package's tag pipeline never ran, so it isn't recorded as built (no `succeed` without its package) - its
/// Version is as the tag left it, for a later build - and the command counts it among the unbuilt.
#[test]
fn a_kept_version_whose_tag_pipeline_never_ran_is_not_recorded_as_built() {
    let h = packages(&[
        ("lib", json!({ "name": "@acme/lib", "private": true, "version": "1.0.0", "main": "index.js" }), &[("index.js", "module.exports = 41;\n")]),
        (
            "app",
            json!({ "name": "@acme/app", "private": true, "version": "1.0.0", "main": "dist/index.js", "dependencies": { "@acme/lib": "workspace:*" }, "scripts": { "build": "node -e \"process.exit(4)\"" } }),
            &[("src/index.js", "module.exports = 1;\n")],
        ),
    ]);
    h.bit("install");
    let r = h.run("tag --build --ignore-build-errors -m first");
    assert!(r.ok, "{}", r.out);
    assert!(r.out.contains("--ignore-build-errors: the versions are kept"), "{}", r.out);
    assert!(!r.out.contains("built 1 component locally"), "lib reported as built:\n{}", r.out);
    assert!(r.out.contains("acme/lib") && r.out.contains("the tag pipeline didn't run"), "{}", r.out);
    let (status, files) = build_record(&h, "acme/lib");
    assert_ne!(status, "succeed", "lib recorded as built with no package: {files:?}");
    assert!(files.is_empty(), "lib keeps build artifacts from a build whose tag pipeline never ran: {files:?}");
}
