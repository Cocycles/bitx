//! `bit install` (e2e/harmony/install.e2e.ts): a component both in `.bitmap` and installed as a package, an old
//! (pre env.jsonc) env whose dependencies come from its code, the envs configured for the generator, `--no-optional`,
//! `--update`, the versions added to the workspace policy, a named install over an existing entry,
//! `--lockfile-only`, comment preservation in workspace.jsonc, a repeated install, and an install that re-creates a
//! workspace env's injected copy. Assertions are on state: workspace.jsonc's policy, node_modules, `status --json`
//! issues, exit codes.
//!
//! Translation notes:
//! - `setPackageManager('teambit.dependencies/pnpm')`: bitx has one package manager (pnpm's engine), dropped.
//!   `remoteScopeWithDot` only shapes package names for Verdaccio, dropped.
//! - `workspaceJsonc.read()`: workspace.jsonc parsed with comments stripped. `addKeyValToDependencyResolver`,
//!   `addKeyValToWorkspace`, `addKeyVal`, `addExtensionToVariant`: the key written into the parsed file.
//! - `setCustomEnv('env-add-dependencies', { skipCompile, skipInstall })`: the fixture's files are embedded
//!   (`ENV_ADD_DEPS_*`), then `add`, the `teambit.envs/env` variant, `link`. `scopeHelper.cloneWorkspace` /
//!   `getClonedWorkspace` (the `--recurring-install` cell starts from the cloned, empty-node_modules workspace):
//!   each test builds its own fixture.
//! - `getAnotherInstallRequiredOutput(false, [envId])`: the warning's first sentence ("Bit was not able to install
//!   all dependencies") and the env id in the install's output.
//! - `--lockfile-only` "should create pnpm-lock.yaml": bitx's lockfile is `bit.lock` (DESIGN.md: versions are
//!   recorded in the generated bit.lock), so the lockfile asserted is `bit.lock`.
//! - "repeat install with nothing changed": pnpm's "Already up to date" is bitx's "already up to date" (compared
//!   case-insensitively).
//! - `install --update` / `--no-optional` run against legacy's private registry (`NpmCiRegistry`,
//!   `@pnpm/registry-mock` dist-tags): the case's own registry (`npm_registry`, `pnpm_e2e`), ignored until bitx has
//!   the flags. "component is in .bitmap and in workspace.jsonc" installs the component's package from the bare
//!   `file://` scope (built on tag) instead.
//! - The injected-env case installs bit.cloud's `@teambit/typescript.typescript-compiler` from the case's registry,
//!   an offline stand-in (`common::standins`); `@teambit/compiler` comes from npm through its uplink.

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const DR: &str = "teambit.dependencies/dependency-resolver";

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

/// `addKeyVal(key, val)`.
fn add_key_val(h: &Helper, key: &str, val: Value) {
    edit_workspace_jsonc(h, |v| v[key] = val);
}

/// `addKeyValToDependencyResolver(key, val)`.
fn set_dr(h: &Helper, key: &str, val: Value) {
    edit_workspace_jsonc(h, |v| v[DR][key] = val);
}

/// `addKeyValToWorkspace(key, val)`.
fn set_ws(h: &Helper, key: &str, val: Value) {
    edit_workspace_jsonc(h, |v| v["teambit.workspace/workspace"][key] = val);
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

/// The workspace policy's `dependencies`.
fn policy_deps(h: &Helper) -> Value {
    workspace_jsonc(h)[DR]["policy"]["dependencies"].clone()
}

fn installed_version(h: &Helper, pkg: &str) -> String {
    let v: Value =
        serde_json::from_str(&h.read(&format!("node_modules/{pkg}/package.json"))).unwrap();
    v["version"].as_str().unwrap_or_default().to_string()
}

/// Every issue type in `status --json`.
fn all_issues(h: &Helper) -> Vec<String> {
    let status = h.status();
    status["componentsWithIssues"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["issues"].as_array().cloned().unwrap_or_default())
        .filter_map(|i| i["type"].as_str().map(str::to_string))
        .collect()
}

// ---------------------------------------------------------------- component is in .bitmap and in workspace.jsonc

/// 'install command' > 'component is in .bitmap and in workspace.jsonc' > 'bit status should show it with
/// DuplicateComponentAndPackage issue'
#[test]
fn component_in_bitmap_and_policy_duplicate_issue() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    h.bit(&format!("install @{R}/comp1"));
    let body = h.read("comp1/index.js");
    h.write("comp1/index.js", &format!("{body}\n"));
    let issues = all_issues(&h);
    assert!(
        issues.iter().any(|i| i == "DuplicateComponentAndPackage"),
        "{issues:?}"
    );
}

// ---------------------------------------------------------------- install with old envs in the workspace

const ENV_ADD_DEPS_EXT: &str = r#"// @ts-nocheck
import { EnvsMain, EnvsAspect } from '@teambit/envs';
import { NodeMain, NodeAspect } from '@teambit/node';

export class AddDepsEnv {
  constructor(private node: NodeMain) {}

  static dependencies: any = [EnvsAspect, NodeAspect];

  static async provider([envs, node]: [EnvsMain, NodeMain]) {
    const addDepsEnv = node.compose([
      node.overrideDependencies({
        devDependencies: {
          "lodash.get": "4.4.2"
        },
        peers: [
          {
            name: "lodash.zip",
            version: '4.2.0',
            supportedRange: '^4.0.0'
          }]
      })
    ]);

    envs.registerEnv(addDepsEnv);
    return new AddDepsEnv(node);
  }
}
"#;

const ENV_ADD_DEPS_INDEX: &str = "import { AddDepsEnv } from './add-deps-env.extension';\n\nexport default AddDepsEnv;\nexport { AddDepsEnv };\n";

const ANOTHER_INSTALL_REQUIRED: &str = "Bit was not able to install all dependencies";

/// The describe's `before`: `setCustomEnv('env-add-dependencies', skipCompile, skipInstall)`, comp1 (not compiled)
/// with the env set on every component by variant, node_modules removed. Returns the env id.
fn old_env_ws() -> (Helper, String) {
    let h = Helper::with_remote(R);
    h.write(
        "env-add-dependencies/add-deps-env.extension.ts",
        ENV_ADD_DEPS_EXT,
    );
    h.write("env-add-dependencies/index.ts", ENV_ADD_DEPS_INDEX);
    h.bit("add env-add-dependencies");
    add_to_variant(&h, "env-add-dependencies", "teambit.envs/env", json!({}));
    h.bit("link");
    h.populate_in(R, 1);
    let env_id = format!("{R}/env-add-dependencies");
    add_to_variant(&h, "*", &env_id, json!({}));
    let _ = std::fs::remove_dir_all(h.path("node_modules"));
    (h, env_id)
}

/// … › 'without --recurring-install' › 'should show a warning that the workspace has old env without env.jsonc so
/// another install might be required'
#[test]
#[ignore = "bitx missing: no 'another install required' warning for an old env without env.jsonc (bitx doesn't load the env's code: comp1's env shows as node)"]
fn old_env_first_install_warns() {
    let (h, env_id) = old_env_ws();
    let out = h.bit("install");
    assert!(out.contains(ANOTHER_INSTALL_REQUIRED), "{out}");
    assert!(out.contains(&env_id), "{out}");
}

/// … › 'without --recurring-install' › 'should not install deps that were configured in the env in first install'
#[test]
fn old_env_first_install_skips_env_deps() {
    let (h, _) = old_env_ws();
    h.bit("install");
    assert!(!h.path("node_modules/lodash.get").exists());
}

/// … › 'without --recurring-install - second install' › 'should not show a warning that the workspace has old env
/// without env.jsonc so another install might be required'
#[test]
fn old_env_second_install_no_warning() {
    let (h, _) = old_env_ws();
    h.bit("install");
    let out = h.bit("install");
    assert!(!out.contains(ANOTHER_INSTALL_REQUIRED), "{out}");
}

/// … › 'without --recurring-install - second install' › 'should install deps that were configured in the env in
/// second install'
#[test]
#[ignore = "bitx missing: an old env's overrideDependencies (code-defined policy, no env.jsonc) is never applied: lodash.get isn't installed"]
fn old_env_second_install_installs_env_deps() {
    let (h, _) = old_env_ws();
    h.bit("install");
    h.bit("install");
    assert!(h.path("node_modules/lodash.get").exists());
}

/// … › 'with --recurring-install' › 'should install deps that were configured in the env'
#[test]
#[ignore = "bitx missing: install --recurring-install (and an old env's code-defined policy is never applied)"]
fn old_env_recurring_install_installs_env_deps() {
    let (h, _) = old_env_ws();
    h.bit("install --recurring-install");
    assert!(h.path("node_modules/lodash.get").exists());
}

// ---------------------------------------------------------------- install generator configured envs

/// 'install generator configured envs' > 'should install custom envs configured for the generator aspect'
#[test]
#[ignore = "bitx missing: install doesn't add teambit.generator/generator envs to the root policy (InstallMain.addConfiguredGeneratorEnvsToWorkspacePolicy); nothing is installed"]
fn generator_envs_installed() {
    let h = Helper::with_remote(R);
    // legacy's CI routes @teambit packages to bit.cloud (.circleci/config.yml › set_bit_cloud_registry): offline
    // stand-ins from the case's registry instead (`common::standins`)
    h.serve_standins();
    add_key_val(
        &h,
        "teambit.generator/generator",
        json!({ "envs": ["teambit.react/react-env", "teambit.react/react"] }),
    );
    h.bit("install");
    assert!(h.path("node_modules/@teambit/react.react-env").exists());
}

// ---------------------------------------------------------------- install --no-optional

/// 'install --no-optional' > 'using pnpm' > 'should not install optional dependencies'
#[test]
#[ignore = "bitx missing: install --no-optional (the registry-mock packages are the case's registry's: common::pnpm_e2e)"]
fn no_optional_skips_optional_deps() {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&[]);
    reg.publish_pnpm_e2e(&h, &["@pnpm.e2e/pkg-with-good-optional"]);
    reg.publish(&h, &Package::new("is-positive", "1.0.0"));
    reg.route_all(&h);
    h.keep(reg);
    h.bit("install @pnpm.e2e/pkg-with-good-optional --no-optional");
    let dirs: Vec<String> = std::fs::read_dir(h.path("node_modules/.pnpm"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(!dirs.iter().any(|d| d == "is-positive@1.0.0"), "{dirs:?}");
    assert!(
        dirs.iter()
            .any(|d| d == "@pnpm.e2e+pkg-with-good-optional@1.0.0"),
        "{dirs:?}"
    );
}

// ---------------------------------------------------------------- install --update

/// The describe's `before`: two packages installed, the registry's latest dist-tags moved, `install --update`.
fn update_ws() -> Helper {
    let h = Helper::with_remote(R);
    set_dr(&h, "minimumReleaseAge", json!(0));
    let reg = h.npm_registry(&[]);
    reg.publish_pnpm_e2e(
        &h,
        &[
            "@pnpm.e2e/dep-of-pkg-with-1-dep",
            "@pnpm.e2e/parent-of-pkg-with-1-dep",
        ],
    );
    reg.add_dist_tag("@pnpm.e2e/pkg-with-1-dep", "100.0.0", "latest");
    reg.add_dist_tag("@pnpm.e2e/dep-of-pkg-with-1-dep", "100.0.0", "latest");
    h.bit("install @pnpm.e2e/dep-of-pkg-with-1-dep @pnpm.e2e/parent-of-pkg-with-1-dep");
    reg.add_dist_tag("@pnpm.e2e/pkg-with-1-dep", "100.1.0", "latest");
    reg.add_dist_tag("@pnpm.e2e/dep-of-pkg-with-1-dep", "101.0.0", "latest");
    h.bit("install --update");
    h.keep(reg);
    h
}

/// 'install --update' > 'using pnpm' > 'should update direct dependency inside existing range'
#[test]
#[ignore = "bitx missing: install --update (the registry-mock packages and dist-tags are the case's registry's: common::pnpm_e2e)"]
fn update_direct_dependency_in_range() {
    let h = update_ws();
    assert_eq!(
        installed_version(&h, "@pnpm.e2e/dep-of-pkg-with-1-dep"),
        "100.1.0"
    );
}

/// 'install --update' > 'using pnpm' > 'should update subdependency inside existing range'
#[test]
#[ignore = "bitx missing: install --update (the registry-mock packages and dist-tags are the case's registry's: common::pnpm_e2e)"]
fn update_subdependency_in_range() {
    let h = update_ws();
    assert!(h
        .path("node_modules/.pnpm/@pnpm.e2e+pkg-with-1-dep@100.1.0")
        .exists());
}

// ---------------------------------------------------------------- install new dependencies

fn new_deps_ws() -> Helper {
    let h = Helper::with_remote(R);
    h.bit("install is-positive@~1.0.0 is-odd@3.0.0 is-even@1 is-negative semver@2.0.0-beta");
    h
}

/// 'install new dependencies' > 'should add new dependency preserving the ~ prefix'
#[test]
fn new_deps_preserve_tilde() {
    let h = new_deps_ws();
    assert_eq!(policy_deps(&h)["is-positive"], "~1.0.0");
}

/// 'install new dependencies' > 'should add new dependency with exact version if the dependency was installed by
/// specifying the exact version'
#[test]
fn new_deps_exact_version() {
    let h = new_deps_ws();
    assert_eq!(policy_deps(&h)["is-odd"], "3.0.0");
    assert_eq!(installed_version(&h, "is-odd"), "3.0.0");
}

/// 'install new dependencies' > 'should add new dependency with ^ prefix if the dependency was installed by
/// specifying a range not using ~'
#[test]
fn new_deps_caret_for_other_range() {
    let h = new_deps_ws();
    assert_eq!(policy_deps(&h)["is-even"], "^1.0.0");
}

/// 'install new dependencies' > 'should add new dependency with ^ prefix by default'
#[test]
fn new_deps_caret_by_default() {
    let h = new_deps_ws();
    assert!(
        policy_deps(&h)["is-negative"]
            .as_str()
            .unwrap()
            .starts_with('^'),
        "{}",
        policy_deps(&h)
    );
}

/// 'install new dependencies' > 'should add prerelease version as exact version'
#[test]
fn new_deps_prerelease_exact() {
    let h = new_deps_ws();
    assert_eq!(policy_deps(&h)["semver"], "2.0.0-beta");
}

// ---------------------------------------------------------------- named install

/// 'named install' > 'should override already existing dependency with the latest version'
#[test]
fn named_install_overrides_existing_with_latest() {
    let h = Helper::with_remote(R);
    h.bit("install is-positive@1.0.0");
    h.bit("install is-positive");
    assert_eq!(policy_deps(&h)["is-positive"], "^3.1.0");
}

// ---------------------------------------------------------------- install with --lockfile-only

fn lockfile_only_ws() -> Helper {
    let h = Helper::with_remote(R);
    h.bit("install is-positive@^1.0.0 --lockfile-only");
    h
}

/// 'install with --lockfile-only' > 'should update workspace.jsonc'
#[test]
fn lockfile_only_updates_workspace_jsonc() {
    let h = lockfile_only_ws();
    assert_eq!(policy_deps(&h)["is-positive"], "^1.0.0");
}

/// 'install with --lockfile-only' > 'should create pnpm-lock.yaml'
#[test]
fn lockfile_only_writes_lockfile() {
    let h = lockfile_only_ws();
    assert!(h.path("bit.lock").is_file());
}

/// 'install with --lockfile-only' > 'should not write dependencies to node_modules'
#[test]
fn lockfile_only_no_node_modules() {
    let h = lockfile_only_ws();
    assert!(!h.path("node_modules/is-positive").exists());
}

// ---------------------------------------------------------------- comment preservation during install

const WORKSPACE_JSONC_WITH_COMMENTS: &str = r#"/**
 * this is the main configuration file of your bit workspace.
 * for full documentation, please see: https://bit.dev/reference/workspace/workspace-json
 **/
{
  "$schema": "https://static.bit.dev/teambit/schemas/schema.json",
  /**
   * main configuration of the Bit workspace.
   **/
  "teambit.workspace/workspace": {
    /**
     * the name of the component workspace. used for development purposes.
     **/
    "name": "68621823",
    /**
     * set the icon to be shown on the Bit server.
     **/
    "icon": "https://static.bit.dev/brands/bit-logo-min.png",
    /**
     * default directory to place a component during `bit import` and `bit create`.
     * the following placeholders are available:
     * name - component name includes namespace, e.g. 'ui/button'.
     * scopeId - full scope-id includes the owner, e.g. 'teambit.compilation'.
     * scope - scope name only, e.g. 'compilation'.
     * owner - owner name in bit.dev, e.g. 'teambit'.
     **/
    "defaultDirectory": "{scope}/{name}",
    /**
     * default scope for all components in workspace.
     **/
    "defaultScope": "my-scope",
    "resolveAspectsFromNodeModules": true,
    "resolveEnvsFromRoots": true
  },
  /**
  * Enable generator templates by uncommenting the desired environments below.
  * These generators scaffold components for Node, React, Vue, and Angular.
  * After uncommenting, run `bit install` to make them available in your workspace.
  * Explore more dev environments at: https://bit.dev/docs/getting-started/composing/dev-environments
  **/
  "teambit.generator/generator": {
    "envs": [
      // "bitdev.node/node-env",
      // "bitdev.react/react-env",
      // "bitdev.vue/vue-env",
      // "bitdev.angular/angular-env"
      // "bitdev.symphony/envs/symphony-env"
    ]
  },
  /**
   * main configuration for component dependency resolution.
   **/
  "teambit.dependencies/dependency-resolver": {
    "policy": {
      "dependencies": {
        // this dependency must stay pinned
        "is-odd": "1.0.0"
      },
      "peerDependencies": {}
    },
    "linkCoreAspects": true,
    "packageManager": "teambit.dependencies/pnpm",
    "rootComponents": true,
    "engineStrict": true,
    // Some comments.
    "packageImportMethod": "copy"
  },
  "teambit.workspace/workspace-config-files": {
    "enableWorkspaceConfigWrite": true
  }
}"#;

/// The describe's `before`: `reInitWorkspace`, workspace.jsonc with comments, `install lodash`. Returns the file.
fn comments_ws() -> (Helper, String) {
    let h = Helper::new();
    h.write("workspace.jsonc", WORKSPACE_JSONC_WITH_COMMENTS);
    h.bit("install lodash");
    let after = h.read("workspace.jsonc");
    (h, after)
}

/// 'comment preservation during install' > 'should preserve comments in workspace.jsonc when installing a new
/// dependency'
#[test]
fn comments_line_comment_preserved() {
    let (_h, after) = comments_ws();
    assert!(after.contains("// Some comments."), "{after}");
}

/// 'comment preservation during install' > 'should preserve block comments in workspace.jsonc'
#[test]
fn comments_block_comments_preserved() {
    let (_h, after) = comments_ws();
    assert!(after.contains("/**"), "{after}");
    assert!(
        after.contains("main configuration for component dependency resolution"),
        "{after}"
    );
}

/// 'comment preservation during install' > 'should have added the lodash dependency to policy'
#[test]
fn comments_lodash_added() {
    let (_h, after) = comments_ws();
    assert!(after.contains("\"lodash\":"), "{after}");
}

/// 'comment preservation during install' > 'should preserve a comment attached to a dependency inside the policy'
#[test]
fn comments_policy_entry_comment_preserved() {
    let (_h, after) = comments_ws();
    assert!(
        after.contains("// this dependency must stay pinned"),
        "{after}"
    );
}

// ---------------------------------------------------------------- repeat install with nothing changed

/// 'repeat install with nothing changed' > 'should let the package manager return early instead of reinstalling'
#[test]
fn repeat_install_returns_early() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 1);
    h.bit("install");
    let second = h.bit("install");
    assert!(
        second.to_lowercase().contains("already up to date"),
        "{second}"
    );
}

// ---------------------------------------------------------------- injected copy of a workspace env

const INJECTED_ENV_TSCONFIG: &str = r#"{
  "compilerOptions": {
    "target": "es2019",
    "module": "nodenext",
    "moduleResolution": "nodenext",
    "declaration": true,
    "sourceMap": true,
    "skipLibCheck": true,
    "esModuleInterop": true,
    "outDir": "./dist"
  },
  "exclude": ["artifacts", "public", "dist", "node_modules"]
}"#;

/// 'install when the package manager re-creates the injected copy of a workspace env' > 'should restore the env
/// files before compiling with it'
#[test]
fn injected_env_copy_recreated_install_succeeds() {
    let h = Helper::with_remote(R);
    set_dr(&h, "rootComponents", json!(true));
    set_ws(&h, "resolveEnvsFromRoots", json!(true));
    add_key_val(
        &h,
        "teambit.workspace/workspace-config-files",
        json!({ "enableWorkspaceConfigWrite": true }),
    );
    // (bit.cloud's TypeScript compiler from the case's registry: an offline stand-in, `common::standins`)
    let reg = h.npm_registry_over_npm(&[]);
    reg.publish_standins(&h);
    h.keep(reg);
    h.bit("install @teambit/typescript.typescript-compiler@3.0.0 @teambit/compiler");
    let env_code = format!(
        r#"import {{ TypescriptCompiler }} from '@teambit/typescript.typescript-compiler';
import {{ compName }} from '@{R}/comp1';

export class MyEnv {{
  name = compName;

  compiler() {{
    return TypescriptCompiler.from({{
      tsconfig: require.resolve('./config/tsconfig.json'),
    }});
  }}
}}

export default new MyEnv();
"#
    );
    h.write("comp1/index.ts", "export const compName = 'my-env';");
    h.write("my-env/my-env.bit-env.ts", &env_code);
    h.write(
        "my-env/index.ts",
        "export { MyEnv } from './my-env.bit-env';",
    );
    h.write("my-env/config/tsconfig.json", INJECTED_ENV_TSCONFIG);
    h.bit("add comp1");
    h.bit("add my-env");
    h.bit("env set my-env teambit.envs/env");
    h.bit("install");
    h.bit("env set comp1 my-env");
    h.bit("install");
}
