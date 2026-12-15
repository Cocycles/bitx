//! Install and compile (e2e/harmony/install-and-compile.e2e.ts): custom envs (env.jsonc, extending node and mdx)
//! compiled during installation and the dependencies they add installed, an env adding a peer not looping
//! install-compile-install, `install --skip-compile`, and an install in a workspace whose root tsconfig.json extends a
//! file inside node_modules that doesn't exist yet. Assertions are on state: node_modules (links, `dist`), exit codes.
//!
//! Translation notes:
//! - `env.setCustomNewEnv(folder, basePackages, envJsonc, runInstall, target, id)`: the fixture's files
//!   (`node-based-env`, `mdx-based-env`; "// @bit-no-check" removed as `copyFixtureExtensions` does) are embedded,
//!   then `add <target> -i <id>`, env.jsonc (`generateEnvJsoncFile`: the policy plus the default patterns), the
//!   `teambit.envs/env` variant, `env set <id> teambit.envs/env`, `link`, and `install <basePackages>` when
//!   `runInstall`.
//! - `helper.scopes.remoteWithoutOwner` is the remote's name (`remote-scope`): `create` places components in
//!   `remote-scope/<name>` (workspace.jsonc's `{scope}/{name}`).
//! - `copyFixtureDir('workspace-with-tsconfig-issue')` into a fresh directory + `init`: the workspace's `.bit` is
//!   removed, the fixture's files (embedded; long doc comments of env.jsonc dropped) written, then `init`.
//! - `@teambit/*` packages (e.g. `@teambit/mdx.mdx-env`) are on bit.cloud's registry only: legacy's CI sets
//!   `@teambit:registry` / `@bitdev:registry` to bit.cloud's registry in the npm config (`.circleci/config.yml` ›
//!   `set_bit_cloud_registry`); these cases route `@teambit` to the case's registry instead, which serves offline
//!   stand-ins of them (`common::standins`).
//! - 'environment adding a peer dependency …' runs against legacy's private registry (`NpmCiRegistry`): the env is
//!   tagged, exported, published, and installed as a package in a new workspace. Kept as written, ignored.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";

// ---------------------------------------------------------------- helpers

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

/// `addExtensionToVariant(variant, ext)`.
fn add_to_variant(h: &Helper, variant: &str, ext: &str) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    if !v["teambit.workspace/variants"].is_object() {
        v["teambit.workspace/variants"] = json!({});
    }
    if !v["teambit.workspace/variants"][variant].is_object() {
        v["teambit.workspace/variants"][variant] = json!({});
    }
    v["teambit.workspace/variants"][variant][ext] = json!({});
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// Legacy's CI (`.circleci/config.yml` › `set_bit_cloud_registry`) routes `@teambit` and `@bitdev` packages to
/// bit.cloud's registry in the npm config; here `@teambit` goes to the case's registry, with the stand-ins of the
/// packages the cases install (`extra`: other versions of them a case pins).
fn bit_cloud_registry(h: &Helper, extra: &[Package]) {
    let reg = h.npm_registry_over_npm(&[]);
    reg.publish_standins(h);
    for p in extra {
        reg.publish_standin(h, p);
    }
    h.keep(reg);
}

/// `fixtures.generateEnvJsoncFile(dir, { policy })`.
fn env_jsonc(policy: Value) -> String {
    let content = json!({
        "policy": policy,
        "patterns": {
            "compositions": ["**/*.composition.*", "**/*.preview.*"],
            "docs": ["**/*.docs.*"],
            "tests": ["**/*.spec.*", "**/*.test.*"],
        },
    });
    serde_json::to_string_pretty(&content).unwrap()
}

/// `env.setCustomNewEnv(..)`: `files` written into `target`, tracked as `id`, made an env.
fn set_custom_new_env(
    h: &Helper,
    files: &[(&str, &str)],
    base_packages: &[&str],
    policy: Value,
    run_install: bool,
    target: &str,
    id: &str,
) {
    for (name, body) in files {
        h.write(&format!("{target}/{name}"), body);
    }
    h.bit(&format!("add {target} -i {id}"));
    h.write(&format!("{target}/env.jsonc"), &env_jsonc(policy));
    add_to_variant(h, target, "teambit.envs/env");
    h.bit(&format!("env set {id} teambit.envs/env"));
    h.bit("link");
    if run_install {
        h.bit(&format!("install {}", base_packages.join(" ")));
    }
}

const NODE_ENV_FILE: &str = r#"
// @ts-nocheck
import { NodeEnv } from '@teambit/node.node';

export class MyNodeEnv extends NodeEnv {
  /**
   * name of the environment. used for friendly mentions across bit.
   */
  name = 'my-custom-node';
}

export default new MyNodeEnv();
"#;
const NODE_ENV_INDEX: &str = "import { MyNodeEnv } from './my-node-env.bit-env';\n\nexport default MyNodeEnv;\nexport { MyNodeEnv };\n";

const MDX_ENV_FILE: &str = r#"
// @ts-nocheck
import { MdxEnv } from '@teambit/mdx.mdx-env';

export class MyMdxEnv extends MdxEnv {
  /**
   * name of the environment. used for friendly mentions across bit.
   */
  name = 'my-custom-mdx';
}

export default new MyMdxEnv();
"#;
const MDX_ENV_INDEX: &str = "import { MyMdxEnv } from './my-mdx-env.bit-env';\n\nexport default MyMdxEnv;\nexport { MyMdxEnv };\n";

// ---------------------------------------------------------------- all custom envs are compiled during installation

/// The describe's `before`: custom-env1 (node based, forces is-negative), custom-env2 (mdx based, forces is-odd),
/// `comp` (mdx file) using custom-env2, `comp1` using custom-env1, `install is-positive`.
fn custom_envs_ws() -> Helper {
    let h = Helper::with_remote(R);
    bit_cloud_registry(&h, &[]);
    set_custom_new_env(
        &h,
        &[
            ("my-node-env.bit-env.ts", NODE_ENV_FILE),
            ("index.ts", NODE_ENV_INDEX),
        ],
        &["@teambit/node.node"],
        json!({ "runtime": [{ "name": "is-negative", "version": "1.0.0", "force": true }] }),
        false,
        "custom-env1",
        "custom-env1",
    );
    set_custom_new_env(
        &h,
        &[
            ("my-mdx-env.bit-env.ts", MDX_ENV_FILE),
            ("index.ts", MDX_ENV_INDEX),
        ],
        &["@teambit/mdx.mdx-env", "@teambit/node.node"],
        json!({ "runtime": [{ "name": "is-odd", "version": "1.0.0", "force": true }] }),
        true,
        "custom-env2",
        "custom-env2",
    );
    h.bit(&format!("create module comp --env {R}/custom-env2"));
    h.write(
        &format!("{R}/comp/comp.ts"),
        "\nimport isOdd from 'is-odd';\nimport chaiFs from 'chai-fs';\nexport function comp() {\n  console.log(isOdd(17));\n}\n",
    );
    h.write(&format!("{R}/comp/comp.mdx"), "");
    h.bit(&format!("create module comp1 --env {R}/custom-env1"));
    h.bit("install is-positive");
    h
}

/// 'all custom envs are compiled during installation' > 'should use the compiled custom env to build the component'
#[test]
fn custom_envs_compile_component_with_mdx_env() {
    let h = custom_envs_ws();
    assert!(h
        .path(&format!("node_modules/@{R}/comp/dist/comp.mdx.js"))
        .exists());
}

/// 'all custom envs are compiled during installation' > 'should install the dependencies dynamically added by the
/// custom envs'
#[test]
fn custom_envs_forced_deps_installed() {
    let h = custom_envs_ws();
    assert!(h.path("node_modules/is-negative").exists());
    assert!(h.path("node_modules/is-odd").exists());
}

// ---------------------------------------------------------------- env adding a peer: no install loop

const REACT_ENV_FILE: &str = r#"
// @ts-nocheck
import { ReactEnv } from '@teambit/react.react-env';
import type { ReactEnvInterface } from '@teambit/react.react-env';

export class MyReactEnv extends ReactEnv implements ReactEnvInterface {
  /**
   * name of the environment. used for friendly mentions across bit.
   */
  name = 'my-custom-react';

  /**
   * icon for the env. use this to build a more friendly env.
   * uses react by default.
   */
  icon = 'https://static.bit.dev/extensions-icons/react.svg';
}

export default new MyReactEnv();
"#;
const REACT_ENV_INDEX: &str = "import { MyReactEnv } from './my-react-env.bit-env';\n\nexport default MyReactEnv;\nexport { MyReactEnv };\n";

/// `setCustomNewEnv`'s pin of the base react-env in the workspace policy (`addPolicyToDependencyResolver`).
fn set_dr_policy_dep(h: &Helper, name: &str, version: &str) {
    let mut v: Value = serde_json::from_str(&strip_jsonc(&h.read("workspace.jsonc"))).unwrap();
    v["teambit.dependencies/dependency-resolver"]["policy"]["dependencies"][name] = json!(version);
    h.write(
        "workspace.jsonc",
        &serde_json::to_string_pretty(&v).unwrap(),
    );
}

/// 'environment adding a peer dependency should not cause an infinite lop of install compile install' > 'should not
/// run install indefinitely'
#[test]
fn env_adding_peer_no_install_loop() {
    let h = Helper::with_remote(R);
    // (bit.cloud's react env from the case's registry: an offline stand-in, `common::standins`)
    bit_cloud_registry(&h, &[]);
    set_dr_policy_dep(&h, "@teambit/react.react-env", "1.3.5");
    set_custom_new_env(
        &h,
        &[
            ("my-react-env.bit-env.ts", REACT_ENV_FILE),
            ("index.ts", REACT_ENV_INDEX),
        ],
        &["@teambit/react.react-env@1.3.5"],
        json!({ "peers": [{ "name": "react", "supportedRange": "^16.8.0", "version": "16.14.0" }] }),
        true,
        "custom-react/env1",
        "custom-react/env1",
    );
    h.bit("tag");
    h.bit("export");
    let h2 = h.another_workspace("ws2", R);
    h2.bit("create react comp1 --env teambit.react/react");
    h2.bit("create react comp2 --env teambit.react/react");
    h2.bit(&format!("env set comp1 {R}/custom-react/env1"));
    h2.bit("install");
}

// ---------------------------------------------------------------- skipping compilation on install

fn skip_compile_ws() -> Helper {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("install --skip-compile");
    h
}

/// 'skipping compilation on install' > 'should link the component'
#[test]
fn skip_compile_links_component() {
    let h = skip_compile_ws();
    assert!(h
        .path(&format!("node_modules/@{R}/comp1/package.json"))
        .exists());
}

/// 'skipping compilation on install' > 'should not compile the component'
#[test]
fn skip_compile_no_dist() {
    let h = skip_compile_ws();
    assert!(!h.path(&format!("node_modules/@{R}/comp1/dist")).exists());
}

// ---------------------------------------------------------------- env loading files from a missing node_modules path

const TSCONFIG_ISSUE_WORKSPACE_JSONC: &str = r#"{
  "$schema": "https://static.bit.dev/teambit/schemas/schema.json",
  "teambit.workspace/workspace": {
    "name": "my-workspace",
    "icon": "https://static.bit.dev/bit-logo.svg",
    "defaultDirectory": "{scope}/{name}",
    "defaultScope": "my-org.my-scope"
  },
  "teambit.dependencies/dependency-resolver": {
    "packageManager": "teambit.dependencies/pnpm",
    "policy": {
      "dependencies": {
        "@teambit/mdx.ui.mdx-scope-context": "1.0.7",
        "@teambit/react.react-env": "1.2.0",
        "@teambit/typescript.typescript-compiler": "2.0.64"
      },
      "peerDependencies": {}
    },
    "linkCoreAspects": true,
    "rootComponents": true
  },
  "teambit.generator/generator": {
    "envs": [
      "my-org.my-scope/envs/my-react-env"
    ]
  }
}
"#;

const TSCONFIG_ISSUE_BITMAP: &str = r#"/* THIS IS A BIT-AUTO-GENERATED FILE. DO NOT EDIT THIS FILE DIRECTLY. */

{
    "buttons/js-button": {
        "scope": "",
        "version": "",
        "mainFile": "index.js",
        "rootDir": "my-scope/buttons/js-button",
        "config": {
            "my-org.my-scope/envs/my-react-env": {},
            "teambit.envs/envs": {
                "env": "my-org.my-scope/envs/my-react-env"
            }
        }
    },
    "envs/my-react-env": {
        "scope": "",
        "version": "",
        "defaultScope": "my-org.my-scope",
        "mainFile": "index.ts",
        "rootDir": "my-scope/envs/my-react-env",
        "config": {
            "teambit.envs/envs": {
                "env": "teambit.envs/env"
            }
        }
    },
    "$schema-version": "15.0.0"
}
"#;

const TSCONFIG_ISSUE_ROOT_TSCONFIG: &str = r#"/**
 * this is NOT the config for your components.
 * it is only used by your IDE, for a better development experience.
 * to change your component compilation, customize your env.
 * @see https://bit.dev/reference/typescript/typescript-config
 */
{
  "extends": "./node_modules/@teambit/react.react-env/config/tsconfig.json",
  "compilerOptions": {
    "noEmit": true,
    "allowJs": true,
    "jsx": "react",
  },
  "include": [
    "**/*.js"
  ],
  "exclude": [
    "dist"
  ]
}"#;

const TSCONFIG_ISSUE_ENV_JSONC: &str = r#"{
  "policy": {
    "peers": [
      { "name": "react", "version": "^18.0.0", "supportedRange": "^17.0.0 || ^18.0.0" },
      { "name": "react-dom", "version": "^18.0.0", "supportedRange": "^17.0.0 || ^18.0.0" },
      { "name": "graphql", "version": "14.7.0", "supportedRange": "^14.7.0" },
      { "name": "react-router-dom", "version": "6.8.1", "supportedRange": "^6.8.1" },
      { "name": "@mdx-js/react", "version": "^3.1.1", "supportedRange": "^3.1.1" },
      { "name": "@teambit/mdx.ui.mdx-scope-context", "version": "1.0.0", "supportedRange": "^1.0.0" }
    ],
    "dev": [
      { "name": "@types/react", "version": "^18.0.0", "hidden": true, "force": true },
      { "name": "@types/react-dom", "version": "^18.0.0", "hidden": true, "force": true },
      { "name": "@types/jest", "version": "^29.2.2", "hidden": true, "force": true },
      { "name": "@testing-library/react", "version": "^13.4.0" },
      { "name": "@testing-library/react-hooks", "version": "^8.0.1" }
    ]
  },
  "patterns": {
    "compositions": ["**/*.composition.*", "**/*.preview.*"],
    "docs": ["**/*.docs.*"],
    "tests": ["**/*.spec.*", "**/*.test.*"]
  }
}
"#;

const TSCONFIG_ISSUE_ENV_FILE: &str = r#"// @ts-nocheck

/**
 * this env extends react-env
 * @see https://bit.cloud/teambit/react/react-env
 */
import { ReactEnv } from '@teambit/react.react-env';

import { Compiler } from '@teambit/compiler';
import { EnvHandler } from '@teambit/envs';
import {
  TypescriptCompiler,
  resolveTypes,
} from '@teambit/typescript.typescript-compiler';

export class MyReactEnv extends ReactEnv {
  /* a shorthand name for the env */
  name = 'my-react-env';

  /* the compiler to use during development */
  compiler(): EnvHandler<Compiler> {
    /**
     * @see https://bit.dev/reference/typescript/using-typescript
     * */
    return TypescriptCompiler.from({
      tsconfig: require.resolve('./config/tsconfig.json'),
      types: resolveTypes(__dirname, ['./types']),
    });
  }
}

export default new MyReactEnv();
"#;

/// 'do not fail on environment loading files from a location inside node_modules that does not exist' > 'should
/// not fail'
#[test]
fn tsconfig_issue_workspace_install_succeeds() {
    let h = Helper::new();
    // (the versions the fixture's workspace policy pins)
    bit_cloud_registry(&h, &[react_env("1.2.0"), typescript_compiler("2.0.64")]);
    h.remove(".bit");
    h.write("workspace.jsonc", TSCONFIG_ISSUE_WORKSPACE_JSONC);
    h.write(".bitmap", TSCONFIG_ISSUE_BITMAP);
    h.write(".gitignore", "dist\n");
    h.write("tsconfig.json", TSCONFIG_ISSUE_ROOT_TSCONFIG);
    h.write(
        "my-scope/buttons/js-button/js-button.jsx",
        "import React from 'react';\n\nexport function JsButton({ children }) {\n  return (\n    <div>\n      {children}\n    </div>\n  );\n}\n",
    );
    h.write(
        "my-scope/buttons/js-button/index.js",
        "export { JsButton } from './js-button';\n",
    );
    h.write(
        "my-scope/buttons/js-button/js-button.composition.jsx",
        "import React from 'react';\nimport { JsButton } from './js-button';\n\nexport const BasicJsButton = () => {\n  return (\n    <JsButton>hello world!</JsButton>\n  );\n}\n",
    );
    h.write(
        "my-scope/envs/my-react-env/env.jsonc",
        TSCONFIG_ISSUE_ENV_JSONC,
    );
    h.write(
        "my-scope/envs/my-react-env/my-react-env.bit-env.ts",
        TSCONFIG_ISSUE_ENV_FILE,
    );
    h.write("my-scope/envs/my-react-env/index.ts", "import { MyReactEnv } from './my-react-env.bit-env';\nexport { MyReactEnv };\nexport default MyReactEnv;\n");
    h.write(
        "my-scope/envs/my-react-env/config/tsconfig.json",
        "/**\n * @see https://bit.dev/reference/typescript/typescript-config\n */\n{\n  \"extends\": \"@teambit/react.react-env/config/tsconfig.json\",\n  \"include\": [\"**/*\", \"**/*.json\"]\n}\n",
    );
    h.bit("init");
    h.bit("install");
}
