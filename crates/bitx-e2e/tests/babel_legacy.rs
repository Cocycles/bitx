//! Babel compiler (e2e/harmony/babel.e2e.ts): a workspace env (an aspect composing the react env with a Babel
//! compiler, `babel-env`) compiles `bar` into its package's `dist`, with source maps pointing at the sources.
//!
//! Translation notes:
//! - `copyFixtureExtensions('babel-env')`: the fixture's three files (excluded-fixtures/extensions/babel-env)
//!   written inline.
//! - `addExtensionToVariant(...)`, `addComponent`, `link`, `install`, `compile`: the same commands; the variant
//!   entries in workspace.jsonc.
//! - `getCapsuleOfComponent('bar')` after `bit build`: by design bitx has no local capsules; `bitx build` builds each
//!   component isolated under `build/<name>` (the full pipeline runs on Ripple CI). That case is ignored by design.

#[allow(unused_imports)]
use crate::common;

use common::*;
use std::process::Command;

const R: &str = "remote-scope";
const ENV: &str = "babel-env";

fn strip_jsonc(s: &str) -> String {
    let mut out = String::new();
    let (mut in_str, mut esc) = (false, false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// `workspaceJsonc.read()`.
fn workspace_jsonc(h: &Helper) -> Value {
    let s = h.read("workspace.jsonc");
    serde_json::from_str(&strip_jsonc(&s)).unwrap_or_else(|e| panic!("workspace.jsonc: {e}\n{s}"))
}

fn edit_workspace_jsonc(h: &Helper, f: impl FnOnce(&mut Value)) {
    let mut v = workspace_jsonc(h);
    f(&mut v);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// `addExtensionToVariant(variant, ext, config)`.
fn add_to_variant(h: &Helper, variant: &str, ext: &str, config: Value) {
    edit_workspace_jsonc(h, |v| {
        if !v["teambit.workspace/variants"].is_object() {
            v["teambit.workspace/variants"] = json!({});
        }
        if !v["teambit.workspace/variants"][variant].is_object() {
            v["teambit.workspace/variants"][variant] = json!({});
        }
        v["teambit.workspace/variants"][variant][ext] = config;
    });
}

const BABEL_CONFIG: &str = r#"{
  "presets": ["@babel/preset-env"],
  "sourceMaps": true
}"#;

const EXTENSION: &str = r#"import { EnvsMain, EnvsAspect } from '@teambit/envs';
import { ReactAspect, ReactMain } from '@teambit/react';
import { BabelAspect, BabelMain } from '@teambit/babel';
import { CompilerAspect, CompilerMain } from '@teambit/compiler';

const  babelConfig = require('./babel.config.json');

export class BabelEnv {
  constructor(private react: ReactMain) {}

  static dependencies: any = [EnvsAspect, ReactAspect, BabelAspect, CompilerAspect];

  static async provider([envs, react, babel, compiler]: [EnvsMain, ReactMain, BabelMain, CompilerMain]) {
    const babelCompiler = babel.createCompiler({ babelTransformOptions: babelConfig });

    const harmonyReactEnv = react.compose([
      react.overrideCompiler(babelCompiler),
      react.overrideCompilerTasks([compiler.createTask('BabelCompiler', babelCompiler)])
    ]);

    envs.registerEnv(harmonyReactEnv);
    return new BabelEnv(react);
  }
}
"#;

const INDEX: &str = "import { BabelEnv } from './babel-env.extension';\n\nexport default BabelEnv;\nexport { BabelEnv };\n";

/// compile simple javascript component (the shared `before`): the env added, configured, installed and compiled;
/// `bar` added with the env and compiled.
fn setup() -> Helper {
    let h = Helper::with_remote(R);
    h.write(&format!("{ENV}/babel.config.json"), BABEL_CONFIG);
    h.write(&format!("{ENV}/babel-env.extension.ts"), EXTENSION);
    h.write(&format!("{ENV}/index.ts"), INDEX);
    h.bit(&format!("add {ENV}"));
    add_to_variant(&h, ENV, "teambit.harmony/aspect", json!({}));
    h.bit("link");
    add_to_variant(
        &h,
        ENV,
        "teambit.dependencies/dependency-resolver",
        json!({ "policy": { "dependencies": { "@babel/runtime": "^7.12.0", "@babel/core": "7.11.6", "@babel/preset-env": "7.22.15" } } }),
    );
    h.bit("install");
    h.bit("compile");
    h.write(
        "bar/foo.js",
        r#"export function sayHello() { console.log("hello"); }; sayHello();"#,
    );
    h.bit("add bar");
    add_to_variant(&h, "bar", &format!("{R}/{ENV}"), json!({}));
    h.bit("compile");
    h
}

fn dist(h: &Helper) -> std::path::PathBuf {
    h.path(&format!("node_modules/@{R}/bar/dist"))
}

/// should generate dists on the workspace
#[test]
fn generates_dists_on_the_workspace() {
    let h = setup();
    assert!(dist(&h).is_dir());
    assert!(dist(&h).join("foo.js").is_file());
}

/// should generate source maps correctly with the paths to the sources
#[test]
fn generates_source_maps_with_the_paths_to_the_sources() {
    let h = setup();
    let map: Value =
        serde_json::from_str(&std::fs::read_to_string(dist(&h).join("foo.js.map")).unwrap())
            .unwrap();
    let root = map["sourceRoot"]
        .as_str()
        .unwrap_or_else(|| panic!("no sourceRoot: {map}"));
    // (legacy's `path.sep`: `\bar` on Windows, where Babel writes the component dir as the OS spells it)
    assert!(
        root.trim_end_matches(['/', '\\'])
            .ends_with(&format!("{}bar", std::path::MAIN_SEPARATOR))
            || root.trim_end_matches('/').ends_with("/bar"),
        "{map}"
    );
    assert!(map.get("sources").is_some(), "{map}");
}

/// should be able to run the dist file
#[test]
fn the_dist_file_runs() {
    let h = setup();
    let out = Command::new("node")
        .arg(dist(&h).join("foo.js"))
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("hello"),
        "{out:?}"
    );
}

/// compile on capsules › should generate the dists on the capsule
#[test]
#[ignore = "by design: bitx has no local capsules (bitx build builds each component isolated under build/<name>; the capsule pipeline runs on Ripple CI)"]
fn build_generates_the_dists_on_the_capsule() {
    let h = setup();
    h.bit("build --dir build");
    let capsule = h.path("build/bar");
    assert!(capsule.join("dist").is_dir());
    assert!(capsule.join("dist/foo.js").is_file());
}
