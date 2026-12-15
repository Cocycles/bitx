//! `bit script` (e2e/harmony/scripts.e2e.ts): scripts an env defines (`scripts()` returning `Scripts.from({...})`:
//! shell commands and a function), allowed through `teambit.workspace/scripts` `{ envs: [...] }`: listed
//! (`--list`), run (a shell script, an async function with the components as context), shown by `env get`, a
//! non-existing script, no `envs` configured, an allowed env id with another version. bitx loads the env's
//! `scripts()` in its env host and runs a shell script itself; `env get` shows the env's scripts service.
//!
//! Translation notes:
//! - `env.setCustomEnv('env-with-scripts')`: legacy's `excluded-fixtures/extensions/env-with-scripts` (embedded
//!   below) added, the variant `"env-with-scripts": { "teambit.envs/env": {} }`, then `link`, `install`, `compile`.
//! - `extensions.addExtensionToVariant('*', id)` / `workspaceJsonc.addKeyVal(key, val)`: workspace.jsonc edited.
//! - The script's output is the record of what ran (the command's stdout: "hello from script", "executed for 3
//!   component(s)"); the listing and the run headers are asserted as legacy does, with the exit code (`runCmd`
//!   must succeed; "should throw" must fail).

#[allow(unused_imports)]
use crate::common;

use common::*;

const R: &str = "remote-scope";
const ENV: &str = "env-with-scripts";
/// bitx's message for a command it doesn't have: a failure for that reason isn't the script's.
const MISSING_MARK: &str = "doesn't have \"script\" yet";

const ENV_SOURCE: &str = r#"// @bit-no-check
// @ts-nocheck
import { Scripts } from '@teambit/scripts';

export class EnvWithScripts {
  /**
   * name of the environment. used for friendly mentions across bit.
   */
  name = 'env-with-scripts';

  /**
   * define custom scripts for this environment
   */
  scripts() {
    return Scripts.from({
      'test-script': 'echo hello from script',
      'another-script': 'echo another output',
      'async-script': async (context) => {
        return new Promise((resolve) => {
          setTimeout(() => {
            console.log('async script executed');
            console.log(`executed for ${context?.components.length || 0} component(s)`);
            resolve();
          }, 100);
        });
      },
    });
  }
}

export default new EnvWithScripts();
"#;

const ENV_INDEX: &str = r#"import { EnvWithScripts } from './env-with-scripts.bit-env';

export default EnvWithScripts;
export { EnvWithScripts };
"#;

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

/// `workspaceJsonc.addKeyVal(key, val)`.
fn add_key_val(h: &Helper, key: &str, val: Value) {
    edit_workspace_jsonc(h, |v| v[key] = val);
}

/// `env.setCustomEnv('env-with-scripts')`: the env's id.
fn set_custom_env(h: &Helper) -> String {
    h.write(&format!("{ENV}/{ENV}.bit-env.ts"), ENV_SOURCE);
    h.write(&format!("{ENV}/index.ts"), ENV_INDEX);
    h.bit(&format!("add {ENV}"));
    add_to_variant(h, ENV, "teambit.envs/env", json!({}));
    h.bit("link");
    h.bit("install");
    h.bit("compile");
    format!("{R}/{ENV}")
}

/// `custom env with scripts defined`: comp1..comp3 on the env, the env allowed in `teambit.workspace/scripts`.
fn with_scripts() -> (Helper, String) {
    let h = Helper::with_remote(R);
    let env = set_custom_env(&h);
    h.populate_in(R, 3);
    add_to_variant(&h, "*", &env, json!({}));
    add_key_val(&h, "teambit.workspace/scripts", json!({ "envs": [env] }));
    h.bit("compile");
    (h, env)
}

/// custom env with scripts defined › bit script --list › should list all available scripts
#[test]
fn list_lists_the_scripts() {
    let (h, _env) = with_scripts();
    let out = h.bit("script --list");
    assert!(out.contains("Available scripts"), "{out}");
}

/// custom env with scripts defined › bit script --list › should show the environment id
#[test]
fn list_shows_the_env_id() {
    let (h, env) = with_scripts();
    let out = h.bit("script --list");
    assert!(out.contains(&env), "{out}");
}

/// custom env with scripts defined › bit script --list › should show the script names
#[test]
fn list_shows_the_script_names() {
    let (h, _env) = with_scripts();
    let out = h.bit("script --list");
    assert!(out.contains("test-script"), "{out}");
    assert!(out.contains("another-script"), "{out}");
}

/// custom env with scripts defined › bit script --list › should show the script commands
#[test]
fn list_shows_the_script_commands() {
    let (h, _env) = with_scripts();
    let out = h.bit("script --list");
    assert!(out.contains("echo hello from script"), "{out}");
    assert!(out.contains("echo another output"), "{out}");
}

/// custom env with scripts defined › bit script test-script › should run the script successfully
#[test]
fn runs_a_shell_script() {
    let (h, _env) = with_scripts();
    let out = h.bit("script test-script");
    assert!(out.contains("Running script \"test-script\""), "{out}");
}

/// custom env with scripts defined › bit script test-script › should show the script output
#[test]
fn shows_the_script_output() {
    let (h, _env) = with_scripts();
    let out = h.bit("script test-script");
    assert!(out.contains("hello from script"), "{out}");
}

/// custom env with scripts defined › bit script test-script › should mention the env in the output
#[test]
fn the_run_mentions_the_env() {
    let (h, env) = with_scripts();
    let out = h.bit("script test-script");
    assert!(out.contains(&env), "{out}");
}

/// custom env with scripts defined › bit script async-script › should run the async script successfully
#[test]
fn runs_an_async_function_script() {
    let (h, _env) = with_scripts();
    let out = h.bit("script async-script");
    assert!(out.contains("Running script \"async-script\""), "{out}");
}

/// custom env with scripts defined › bit script async-script › should show the async script output
#[test]
fn shows_the_async_script_output() {
    let (h, _env) = with_scripts();
    let out = h.bit("script async-script");
    assert!(out.contains("async script executed"), "{out}");
}

/// custom env with scripts defined › bit script async-script › should show the component count in the context
#[test]
fn the_async_script_gets_the_components() {
    let (h, _env) = with_scripts();
    let out = h.bit("script async-script");
    assert!(out.contains("executed for 3 component(s)"), "{out}");
}

/// custom env with scripts defined › bit script async-script › should show success message
#[test]
fn the_async_script_succeeds() {
    let (h, _env) = with_scripts();
    let out = h.bit("script async-script");
    assert!(
        out.contains("✓ Script function executed successfully"),
        "{out}"
    );
}

/// custom env with scripts defined › bit env get should show scripts › should show scripts section
#[test]
fn env_get_has_a_scripts_section() {
    let (h, _env) = with_scripts();
    let out = h.bit("env get comp1");
    assert!(out.contains("available scripts"), "{out}");
}

/// custom env with scripts defined › bit env get should show scripts › should list the scripts
#[test]
fn env_get_lists_the_scripts() {
    let (h, _env) = with_scripts();
    let out = h.bit("env get comp1");
    assert!(out.contains("test-script"), "{out}");
    assert!(out.contains("echo hello from script"), "{out}");
}

/// custom env with scripts defined › running non-existent script › should throw an error
#[test]
fn a_non_existent_script_fails() {
    let (h, _env) = with_scripts();
    let r = h.run("script non-existent-script");
    assert!(!r.ok, "{}", r.out);
    assert!(
        !r.out.contains(MISSING_MARK),
        "the command itself is missing: {}",
        r.out
    );
}

/// environment without scripts config › bit script --list without config › should show config warning
#[test]
fn list_without_config_warns() {
    let h = Helper::with_remote(R);
    h.populate_in(R, 2);
    add_to_variant(&h, "*", "teambit.react/react", json!({}));
    h.bit("compile");
    let out = h.bit("script --list");
    assert!(out.contains("no envs configured"), "{out}");
    assert!(out.contains("\"teambit.workspace/scripts\""), "{out}");
    assert!(out.contains("\"envs\""), "{out}");
}

/// `env version mismatch`: the env allowed only as `<id>@0.0.1`, while the workspace uses it unversioned.
fn version_mismatch() -> Helper {
    let h = Helper::with_remote(R);
    let env = set_custom_env(&h);
    h.populate_in(R, 2);
    add_to_variant(&h, "*", &env, json!({}));
    add_key_val(
        &h,
        "teambit.workspace/scripts",
        json!({ "envs": [format!("{env}@0.0.1")] }),
    );
    h.bit("compile");
    h
}

/// env version mismatch › bit script --list with version mismatch › should not list scripts from env with different
/// version
#[test]
fn list_skips_an_env_of_another_version() {
    let h = version_mismatch();
    let out = h.bit("script --list");
    assert!(
        out.contains("no scripts defined in the configured environments"),
        "{out}"
    );
}

/// env version mismatch › bit script test-script with version mismatch › should not run scripts
#[test]
fn does_not_run_scripts_of_an_env_of_another_version() {
    let h = version_mismatch();
    let out = h.bit("script test-script");
    assert!(!out.contains("Running script"), "{out}");
    assert!(!out.contains("hello from script"), "{out}");
}
