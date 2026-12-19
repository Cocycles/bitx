//! Multiple compilers (e2e/harmony/multiple-compilers.e2e.ts): an env (legacy's `multiple-compilers-env`, an aspect
//! that registers a react env whose compiler is Babel, with a build pipe of Babel + a TypeScript declarations-only
//! compiler), a component on it compiled in the workspace and tagged with a build; and a dependency graph mixing that
//! env with `teambit.harmony/node`, built.
//!
//! Translation notes:
//! - `helper.env.setBabelWithTsHarmony()`: the fixture (embedded below) added, variant `teambit.harmony/aspect`,
//!   `link`, the variant's dependency-resolver policy (the Babel packages), `install`, `compile`.
//! - `fixtures.populateComponentsTS(4)`: comp1 → comp2 → comp3 → comp4 (`index.ts`, by package name), added, linked,
//!   compiled.
//! - `getArtifacts(id)` reads `teambit.pipelines/builder` data of `cat-component <id>@latest`; the artifacts come
//!   from `tag --build` running the build pipeline locally.
//! - `getCapsuleOfComponent(id)` = bitx's isolated build directory `build/<name>` (bitx builds each component on its
//!   own there, the way CI builds it).
//! - `build succeeded` is the exit code. `running pre-build/post-build for all tasks` are `bitx build`'s phase lines;
//!   `.npmignore` is written into each component's build directory, as legacy's PreparePackages writes it.
#![allow(dead_code)]

use crate::common;

use common::*;
use std::process::Command;

const R: &str = "remote";
const ENV: &str = "multiple-compilers-env";

const BABEL_CONFIG: &str = r#"{
  "presets": ["@babel/preset-env", "@babel/typescript"],
  "plugins": [
    "@babel/plugin-transform-class-properties"
  ],
  "sourceMaps": true
}
"#;

pub(crate) const ENV_FILE: &str = r#"import { EnvsMain, EnvsAspect } from '@teambit/envs';
import { ReactAspect, ReactMain } from '@teambit/react';
import { BabelAspect, BabelMain } from '@teambit/babel';
import type { CompilerMain } from '@teambit/compiler';
import { CompilerAspect } from '@teambit/compiler';

const babelConfig = require('./babel.config.json');
const tsconfig = require('./ts/tsconfig.json');

export class MultipleCompilersEnv {
  constructor(private react: ReactMain) {}

  static dependencies: any = [EnvsAspect, ReactAspect, BabelAspect, CompilerAspect];

  static async provider([envs, react, babel, compiler]: [EnvsMain, ReactMain, BabelMain, CompilerMain]) {
    const babelCompiler = babel.createCompiler(
      {
        babelTransformOptions: babelConfig,
        distDir: 'dist',
        distGlobPatterns: [`dist/**`, `!dist/**/*.d.ts`, `!dist/tsconfig.tsbuildinfo`]
      });
    const compilerOverride = envs.override({
      getCompiler: () => {
        return babelCompiler;
      },
    });

    const transformer = (config) => {
      config
        .mergeTsConfig(tsconfig)
        .setArtifactName('declaration')
        .setDistGlobPatterns([`dist/**/*.d.ts`])
        .setShouldCopyNonSupportedFiles(false);
      return config;
    };
    const tsCompiler = react.env.getTsCjsCompiler('build', [transformer]);

    const buildPipeOverride = react.overrideBuildPipe([
      compiler.createTask('BabelCompiler', babelCompiler),
      compiler.createTask('TypescriptCompiler', tsCompiler),
    ]);

    const harmonyReactEnv = react.compose([
      compilerOverride,
      buildPipeOverride
    ]);

    envs.registerEnv(harmonyReactEnv);
    return new MultipleCompilersEnv(react);
  }
}
"#;

const ENV_INDEX: &str = r#"import { MultipleCompilersEnv } from './multiple-compilers-env.extension';

export default MultipleCompilersEnv;
export { MultipleCompilersEnv };"#;

const TS_CONFIG: &str = r#"{
  "compilerOptions": {
    "lib": [
      "es2019", "DOM", "ES6" ,"DOM.Iterable", "ScriptHost"
    ],
    "target": "es2015",
    "module": "commonjs",
    "jsx": "react",
    "composite": true,
    "emitDeclarationOnly": true,
    "declaration": true,
    "sourceMap": true,
    "skipLibCheck": true,
    "outDir": "dist",
    "esModuleInterop": true,
    "experimentalDecorators": true,
    "emitDecoratorMetadata": true,
    "strictPropertyInitialization": false,
    "strict": true,
    "moduleResolution": "node",
    "noImplicitAny": false,
    "rootDir": ".",
    "removeComments": true,
    "preserveConstEnums": true,
    "resolveJsonModule": true
  },
  "exclude": [
    "dist"
  ]
}
"#;

/// workspace.jsonc without its comments.
fn strip_jsonc(s: &str) -> String {
    let (mut out, mut chars) = (String::new(), s.chars().peekable());
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

fn workspace_jsonc(h: &Helper) -> Value {
    serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap()
}

/// `extensions.addExtensionToVariant(variant, ext, config)`.
pub(crate) fn add_ext_to_variant(h: &Helper, variant: &str, ext: &str, config: Value) {
    let mut v = workspace_jsonc(h);
    v["teambit.workspace/variants"][variant][ext] = config;
    h.write("workspace.jsonc", &serde_json::to_string_pretty(&v).unwrap());
}

/// `env.setBabelWithTsHarmony()`: returns the env name.
fn set_babel_with_ts(h: &Helper) -> &'static str {
    set_babel_with_ts_from(h, ENV_FILE)
}

/// [`set_babel_with_ts`] with `env_file` as the env's code (a variant of [`ENV_FILE`]).
pub(crate) fn set_babel_with_ts_from(h: &Helper, env_file: &str) -> &'static str {
    h.write(&format!("{ENV}/babel.config.json"), BABEL_CONFIG);
    h.write(&format!("{ENV}/multiple-compilers-env.extension.ts"), env_file);
    h.write(&format!("{ENV}/index.ts"), ENV_INDEX);
    h.write(&format!("{ENV}/ts/tsconfig.json"), TS_CONFIG);
    h.bit(&format!("add {ENV}"));
    add_ext_to_variant(h, ENV, "teambit.harmony/aspect", json!({}));
    h.bit("link");
    add_ext_to_variant(
        h,
        ENV,
        "teambit.dependencies/dependency-resolver",
        json!({ "policy": { "dependencies": {
            "@babel/runtime": "^7.8.4",
            "@babel/core": "7.11.6",
            "@babel/preset-env": "7.23.2",
            "@babel/preset-typescript": "7.22.15",
            "@babel/plugin-transform-class-properties": "7.22.5"
        } } }),
    );
    h.bit("install");
    h.bit("compile");
    ENV
}

/// `fixtures.populateComponentsTS(n)`.
pub(crate) fn populate_ts(h: &Helper, n: usize) {
    for i in 1..=n {
        let body = if i == n {
            format!("export default () => 'comp{i}';")
        } else {
            let next = i + 1;
            format!("import comp{next} from '@{R}/comp{next}';\nexport default () => 'comp{i} and ' + comp{next}();")
        };
        h.write(&format!("comp{i}/index.ts"), &body);
    }
    for i in (1..=n).rev() {
        h.bit(&format!("add comp{i}"));
    }
    h.bit("link");
    h.write("app.js", &format!("const comp1 = require('@{R}/comp1').default;\nconsole.log(comp1())"));
    h.bit("compile");
}

/// `compile simple ts component`: bar/foo.ts on the multiple-compilers env, compiled.
fn simple_ts() -> Helper {
    let h = Helper::with_remote(R);
    let env = set_babel_with_ts(&h);
    h.write("bar/foo.ts", "export function sayHello(name: string) { console.log(`hello ${name}`); }; sayHello(\"David\");");
    h.bit("add bar");
    add_ext_to_variant(&h, "bar", &format!("{R}/{env}"), json!({}));
    h.bit("compile");
    h
}

/// `getArtifacts(id)`: the builder's artifacts of `<id>@latest`.
fn artifacts(h: &Helper, id: &str) -> Vec<Value> {
    let comp = h.json(&format!("cat-component {id}@latest"));
    let builder = comp["extensions"].as_array().into_iter().flatten().find(|e| e["name"] == "teambit.pipelines/builder").cloned().unwrap_or_else(|| panic!("no builder data for {id}: {comp}"));
    builder["data"]["artifacts"].as_array().cloned().unwrap_or_else(|| panic!("no artifacts data for {id}: {builder}"))
}

// ---------------------------------------------------------------- compile simple ts component

#[test]
fn simple_ts_generates_dists_on_the_workspace_and_runs_the_dist_file() {
    let h = simple_ts();
    let foo = h.path(&format!("node_modules/@{R}/bar/dist/foo.js"));
    assert!(foo.is_file(), "{} is missing", foo.display());
    let out = Command::new("node").arg(&foo).current_dir(&h.ws).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("hello"));
}

#[test]
fn simple_ts_tag_saves_js_files_under_dist_artifact() {
    let h = simple_ts();
    h.bit("tag --build");
    let arts = artifacts(&h, "bar");
    let dist = arts.iter().find(|a| a["name"] == "dist").expect("dist artifact");
    let files: Vec<&str> = dist["files"].as_array().unwrap().iter().map(|f| f["relativePath"].as_str().unwrap()).collect();
    assert_eq!(files, vec!["dist/foo.js", "dist/foo.js.map"]);
    assert_eq!(dist["generatedBy"], "teambit.compilation/babel");
}

#[test]
fn simple_ts_tag_saves_d_ts_files_under_declaration_artifact() {
    let h = simple_ts();
    h.bit("tag --build");
    let arts = artifacts(&h, "bar");
    let decl = arts.iter().find(|a| a["name"] == "declaration").expect("declaration artifact");
    let files = decl["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["relativePath"], "dist/foo.d.ts");
    assert_eq!(decl["generatedBy"], "teambit.typescript/typescript");
}

// ---------------------------------------------------------------- different envs in the dependency graph

/// comp1, comp3 on the multiple-compilers env; comp2, comp4 on `teambit.harmony/node`; compiled (comp1 imports
/// `@remote/comp2`, and so on).
pub(crate) fn mixed_graph_ws() -> Helper {
    let h = Helper::with_remote(R);
    populate_ts(&h, 4);
    let env = set_babel_with_ts(&h);
    add_ext_to_variant(&h, "comp1", &format!("{R}/{env}"), json!({}));
    add_ext_to_variant(&h, "comp2", "teambit.harmony/node", json!({}));
    add_ext_to_variant(&h, "comp3", &format!("{R}/{env}"), json!({}));
    add_ext_to_variant(&h, "comp4", "teambit.harmony/node", json!({}));
    h.bit("compile");
    h
}

/// [`mixed_graph_ws`]; the build's result.
fn mixed_graph() -> (Helper, Run) {
    let h = mixed_graph_ws();
    let run = h.run("build --dir build");
    (h, run)
}

/// `helper.command.build()` in the describe's `before`: it must succeed.
fn built_mixed_graph() -> Helper {
    let (h, run) = mixed_graph();
    assert!(run.ok, "bit build failed:\n{}", run.out);
    h
}

#[test]
fn mixed_graph_builds_successfully() {
    built_mixed_graph();
}

#[test]
fn mixed_graph_runs_pre_build_and_post_build() {
    let (_h, run) = mixed_graph();
    assert!(run.out.contains("running pre-build for all tasks"), "{}", run.out);
    assert!(run.out.contains("running post-build for all tasks"), "{}", run.out);
}

#[test]
fn mixed_graph_writes_npmignore_with_babel_compiler() {
    let h = built_mixed_graph();
    assert!(h.path("build/comp1/.npmignore").is_file());
}

#[test]
fn mixed_graph_typescript_does_not_override_babel_dists() {
    let h = built_mixed_graph();
    let dist = h.read("build/comp3/dist/index.js");
    assert!(dist.contains("interopRequireDefault"), "{dist}");
    assert!(!dist.contains("exports.default"), "{dist}");
}

#[test]
fn mixed_graph_babel_does_not_override_typescript_dists() {
    let h = built_mixed_graph();
    let dist = h.read("build/comp2/dist/index.js");
    assert!(dist.contains("exports.default"), "{dist}");
    assert!(!dist.contains("interopRequireDefault"), "{dist}");
}
