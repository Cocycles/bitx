//! The native build's tasks' output, as the build through Bit's runtime shows its builder's: when the build shows
//! everything (CI and other non-terminal output, `--log`, BITX_BUILD_OUTPUT=all) a natively run task's console streams
//! as it's printed under legacy's task line (`[Tester: StandInTest] testing components`) and its result after, a CI
//! group of its own; BITX_BUILD_OUTPUT=compact shows the phases only. Either way the build's output log has it, and a
//! failed task's output is shown once - not streamed and then again with the failure.

use crate::common;

use common::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const R: &str = "remote-scope";

/// An env whose pipeline is its own tester's task, run natively by the sign: the tester prints a line per component
/// and passes - or, for a spec saying FAIL, prints it and throws before it reports (a run that fails without results:
/// what a failure shows its output with).
const ENV: &str = r#"const fs = require('fs');
class StandInTester {
  async test(context: any) {
    const components = context.patterns.toArray().map(([component, entry]: any) => {
      console.log(`stand-in tester: testing ${component.id.toStringWithoutVersion()}`);
      if (entry.paths.some((p: any) => fs.readFileSync(p.path, 'utf8').includes('FAIL'))) {
        console.log('stand-in tester: about to fail');
        throw new Error('the stand-in tester broke');
      }
      return { componentId: component.id, results: { testFiles: entry.paths.map((p: any) => ({ file: p.relative, pass: 1, failed: 0, pending: 0, tests: [] })) } };
    });
    return { components };
  }
}
export class MyEnv {
  name = 'my-env';
  tester() {
    return () => new StandInTester();
  }
  build() {
    return { tasks: [{ aspectId: 'teambit.defender/tester', name: 'StandInTest', description: 'tests with the stand-in tester' }] };
  }
}

export default new MyEnv();
"#;

/// comp1 on my-env, with a spec (`spec`), snapped without its build and exported: (the case, comp1's `id@hash`).
fn exported(spec: &str) -> (Helper, String) {
    let h = Helper::with_remote(R);
    h.write("my-env/my-env.bit-env.ts", ENV);
    h.write("my-env/index.ts", "export { MyEnv } from './my-env.bit-env';\n");
    h.bit("add my-env");
    h.bit("env set my-env teambit.envs/env");
    h.write("comp1/index.js", "module.exports = 1;\n");
    h.write("comp1/comp1.spec.js", spec);
    h.bit("add comp1");
    h.bit("snap my-env -m first");
    h.bit(&format!("env set comp1 {R}/my-env"));
    h.bit("install");
    h.bit("snap comp1 --skip-build -m first");
    h.bit("export");
    let out = h.run(&format!("cat-component {R}/comp1"));
    let v: Value = serde_json::from_str(&out.out[out.out.find('{').unwrap_or(0)..]).unwrap_or_else(|e| panic!("{e}: {}", out.out));
    let head = v["head"].as_str().unwrap().to_string();
    (h, format!("{R}/comp1@{head}"))
}

/// A fresh bare scope connected to the remote.
fn signer(h: &Helper) -> PathBuf {
    let dir = h.root.join("signer");
    fs::create_dir_all(&dir).unwrap();
    let (ok, out, _) = bitx(h, &dir, "init --bare signer", &[]);
    assert!(ok, "{out}");
    let p = dir.join("scope.json");
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    v["remotes"][R] = Value::String(format!("file://{}", h.root.join(R).display()));
    fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    dir
}

/// `bitx <line>` in `dir`, its output redirected (not a terminal): (succeeded, stdout, stdout and stderr).
fn bitx(h: &Helper, dir: &Path, line: &str, env: &[(&str, &str)]) -> (bool, String, String) {
    let home = h.root.join("home");
    let out = Command::new(bin())
        .current_dir(dir)
        .args(line.split_whitespace())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("LOCALAPPDATA", home.join("AppData").join("Local"))
        .envs(toolchain_env())
        .env_remove("BITX_DEBUG")
        .env_remove("BITX_BUILD_OUTPUT")
        .env_remove("GITHUB_ACTIONS")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let stdout = strip_ansi(&String::from_utf8_lossy(&out.stdout));
    (out.status.success(), stdout.clone(), format!("{stdout}{}", strip_ansi(&String::from_utf8_lossy(&out.stderr))))
}

fn output_log(h: &Helper) -> String {
    fs::read_to_string(h.root.join("home").join(".bitx").join("logs").join("build-output.log")).unwrap_or_default()
}

fn node() -> bool {
    Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success())
}

/// A sign in CI streams the natively run tester's console line under its task's line, in order, then the task's
/// result; the output log has it. BITX_BUILD_OUTPUT=compact leaves it out of the job's log, not out of the output log.
#[test]
fn a_native_tasks_output_streams_under_its_task_line() {
    if !node() {
        return;
    }
    let (h, id) = exported("// passes\n");
    let scope = signer(&h);
    let line = format!("sign {id} --always-succeed");
    let (ok, stdout, all) = bitx(&h, &scope, &line, &[("CI", "1")]);
    assert!(ok, "{all}");
    let lines: Vec<&str> = stdout.lines().collect();
    let at =|what: &str| lines.iter().position(|l| l.contains(what)).unwrap_or_else(|| panic!("no {what:?} in the job's log:\n{all}"));
    let header = at("==> [Tester: StandInTest] testing components");
    let printed = at("stand-in tester: testing remote-scope/comp1");
    let result = at("✔ [Tester: StandInTest] Completed successfully in ");
    assert!(header < printed && printed < result, "the task's line, its output, its result - in order:\n{all}");
    assert_eq!(lines.iter().filter(|l| l.contains("stand-in tester: testing")).count(), 1, "{all}");
    let log = output_log(&h);
    assert!(log.contains("[Tester: StandInTest] testing components\nstand-in tester: testing remote-scope/comp1\n"), "{log}");

    // compact: the phases only - the output log still has it
    let (ok, stdout, all) = bitx(&h, &scope, &format!("{line} --rebuild"), &[("CI", "1"), ("BITX_BUILD_OUTPUT", "compact")]);
    assert!(ok, "{all}");
    assert!(!stdout.contains("stand-in tester: testing") && !stdout.contains("[Tester: StandInTest] testing components"), "{all}");
    assert!(output_log(&h).contains("stand-in tester: testing remote-scope/comp1"), "{}", output_log(&h));

    // GitHub Actions: the task's output in a collapsible group of its own, the result after it
    let (ok, stdout, all) = bitx(&h, &scope, &format!("{line} --rebuild"), &[("CI", "1"), ("GITHUB_ACTIONS", "true")]);
    assert!(ok, "{all}");
    let lines: Vec<&str> = stdout.lines().collect();
    let group = lines.iter().position(|l| *l == "::group::[Tester: StandInTest] testing components").unwrap_or_else(|| panic!("no group:\n{all}"));
    assert!(lines[group + 1].contains("stand-in tester: testing remote-scope/comp1"), "{all}");
    let end = lines[group..].iter().position(|l| *l == "::endgroup::").map(|e| group + e).unwrap_or_else(|| panic!("the group isn't closed:\n{all}"));
    assert!(lines[end + 1].starts_with("✔ [Tester: StandInTest] Completed successfully in "), "{all}");
}

/// A tester that fails before it reports: its output streamed, and not repeated with the failure (it was, as the
/// output's tail, when the build didn't stream it).
#[test]
fn a_failed_native_tasks_output_is_shown_once() {
    if !node() {
        return;
    }
    let (h, id) = exported("// FAIL\n");
    let scope = signer(&h);
    let (ok, stdout, all) = bitx(&h, &scope, &format!("sign {id}"), &[("CI", "1")]);
    assert!(!ok, "{all}");
    assert_eq!(all.matches("stand-in tester: about to fail").count(), 1, "the tester's output is shown once:\n{all}");
    assert!(stdout.contains("✖ [Tester: StandInTest] task \"teambit.defender/tester:StandInTest\" has failed in "), "{all}");
    assert!(output_log(&h).contains("stand-in tester: about to fail"), "{}", output_log(&h));
    // not streamed (compact): the output's tail is shown with the failure instead, once
    let (ok, stdout, all) = bitx(&h, &scope, &format!("sign {id} --rebuild"), &[("CI", "1"), ("BITX_BUILD_OUTPUT", "compact")]);
    assert!(!ok, "{all}");
    assert!(!stdout.contains("[Tester: StandInTest] task"), "{all}");
    assert_eq!(all.matches("stand-in tester: about to fail").count(), 1, "the tester's output is shown with the failure:\n{all}");
}
