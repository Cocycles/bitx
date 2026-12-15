//! bitx's output in CI, per provider: GitHub Actions' groups, annotations on the source lines (workspace-relative,
//! never a machine's path) and job summary; GitLab's sections and Code Quality report; Azure's groups, logged
//! issues and uploaded summary; TeamCity's blocks and build problems; the plain form for any other CI. And legacy's
//! build lines inside the build's groups (`Running build pipeline using …`, `✔ (1/10) [Aspect: CoreExporter]
//! Completed successfully in …`, `✖ Total 10 tasks. …`). Offline: Bit's core node env.

use crate::common;

use common::*;

const TS_ERROR: &str = "export const x: number = 'a';\nexport default x;\n";
const FAILING_SPEC: &str =
    "describe('comp2', () => {\n  it('adds', () => {\n    expect(1).toBe(2);\n  });\n});\n";

/// comp1 (TypeScript, a type error at 1:14) and comp2 (JavaScript, a failing Jest test at 3:15) on the node env,
/// installed.
fn ws() -> Helper {
    let h = Helper::new();
    h.write("comp1/index.ts", TS_ERROR);
    h.write("comp2/index.js", "module.exports = () => 2;\n");
    h.write("comp2/comp2.spec.js", FAILING_SPEC);
    h.bit("add comp1");
    h.bit("add comp2");
    // the workspace's own TypeScript, what check-types runs
    h.bit("install typescript@5.5.3");
    h
}

/// `bit <line>` in GitHub Actions, its step summary written to a file of the case: (output, ok, summary).
fn github(h: &Helper, line: &str) -> (String, bool, String) {
    let summary = h.root.join("step-summary.md");
    let _ = std::fs::remove_file(&summary);
    let r = h.run_with(
        line,
        &[
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_STEP_SUMMARY", summary.to_str().unwrap()),
        ],
    );
    (
        r.out,
        r.ok,
        std::fs::read_to_string(&summary).unwrap_or_default(),
    )
}

/// No workflow command or plain problem line carries a path of the machine.
fn assert_no_machine_paths(h: &Helper, out: &str) {
    let machine = h.root.to_string_lossy().to_string();
    for l in out.lines().filter(|l| {
        l.starts_with("::error")
            || l.starts_with("::warning")
            || l.starts_with("##vso")
            || l.starts_with("##teamcity")
    }) {
        assert!(
            !l.contains(&machine) && !l.contains("/capsules/"),
            "a machine path in: {l}"
        );
    }
}

#[test]
fn github_build_groups_the_tasks_annotates_a_type_error_and_writes_the_summary() {
    let h = ws();
    let (out, ok, summary) = github(&h, "build -u");
    assert!(!ok, "the type error fails the build:\n{out}");
    // legacy's lines: the pipeline's title, each task's result, the closing count
    assert!(
        out.contains("Running build pipeline using 1 environment(s), total 10 tasks"),
        "{out}"
    );
    assert!(
        out.contains("✔ (1/10) [Aspect: CoreExporter] Completed successfully in"),
        "{out}"
    );
    assert!(
        out.contains("✖ Total 10 tasks. 1 succeeded. 1 failed. 8 skipped."),
        "{out}"
    );
    // each env's results in a group, groups closed
    assert!(out.contains("::group::✖ teambit.harmony/node · 2 components · 10 tasks: 1 passed, 1 failed, 8 skipped"), "{out}");
    assert_eq!(
        out.matches("::group::").count(),
        out.matches("::endgroup::").count(),
        "{out}"
    );
    // the type error on its line, in the component's source (not the capsule)
    assert!(out.contains("::error file=comp1/index.ts,line=1,col=14,title=TS2322 · my-scope/comp1::Type 'string' is not assignable to type 'number'."), "{out}");
    assert_no_machine_paths(&h, &out);
    // the summary: the verdict, the env's row, the failed component with its first error
    assert!(summary.contains("### bitx build · ❌ failed"), "{summary}");
    assert!(
        summary.contains("| `teambit.harmony/node` | 2 | 1 | 1 | 8 |"),
        "{summary}"
    );
    assert!(summary.contains("| `my-scope/comp1` | `[Compiler: TSCompiler]` | comp1/index.ts:1:14: error TS2322: Type 'string' is not assignable to type 'number'. |"), "{summary}");
}

#[test]
fn github_build_groups_a_tasks_output_and_annotates_a_failing_test() {
    let h = ws();
    h.write(
        "comp1/index.ts",
        "export const x: number = 1;\nexport default x;\n",
    );
    let (out, ok, summary) = github(&h, "build -u");
    assert!(!ok, "the failing test fails the build:\n{out}");
    // Jest's output in its task's group, titled with legacy's progress line
    let at = out
        .find("::group::(3/10) [Tester: JestTest] testing components using Jest")
        .unwrap_or_else(|| panic!("no tester group:\n{out}"));
    let end = out[at..].find("::endgroup::").map(|i| at + i).unwrap();
    assert!(
        out[at..end].contains("Tests:       1 failed, 1 total"),
        "{out}"
    );
    assert!(
        out.contains("✔ (2/10) [Compiler: TSCompiler] Completed successfully in"),
        "{out}"
    );
    assert!(out.contains("::error file=comp2/comp2.spec.js,line=3,col=15,title=Test failed · comp2 › adds · my-scope/comp2::expect(received).toBe(expected)"), "{out}");
    assert_no_machine_paths(&h, &out);
    assert!(summary.contains("| `my-scope/comp2` | `[Tester: JestTest]` | comp2/comp2.spec.js:3:15: error: expect(received).toBe(expected)"), "{summary}");
}

#[test]
fn github_test_and_check_types_annotate_their_problems() {
    let h = ws();
    let (out, ok, summary) = github(&h, "test -u");
    assert!(!ok, "{out}");
    assert!(
        out.contains("::group::"),
        "the runner's output in a group:\n{out}"
    );
    assert!(out.contains("::error file=comp2/comp2.spec.js,line=3,col=15,title=Test failed · adds · my-scope/comp2::Error: expect(received).toBe(expected)"), "{out}");
    assert!(summary.contains("### bitx test · ❌ failed"), "{summary}");
    assert_no_machine_paths(&h, &out);

    let (out, _, summary) = github(&h, "check-types -u");
    assert!(out.contains("::error file=comp1/index.ts,line=1,col=14,title=TS2322 · check-types::Type 'string' is not assignable to type 'number'."), "{out}");
    assert!(
        summary.contains("### bitx check-types · ❌ type errors")
            && summary.contains("| `comp1/index.ts:1:14` | TS2322 |"),
        "{summary}"
    );
}

/// A new component on the default env (`teambit.harmony/node`, as legacy gives it) whose spec file can't load: legacy
/// reports "no test counts reported (tester reported errors)" and fails, and bitx says the same apart from a failed test
/// - in the terminal, the job summary and the run's failure (the pull request's comment).
#[test]
fn a_spec_file_that_does_not_load_is_not_called_a_failed_test() {
    let h = ws();
    h.write("comp3/index.js", "module.exports = 3;\n");
    h.write("comp3/comp3.spec.js", "const { three } = require('./missing.js');\nit('is three', () => {\n  expect(three).toBe(3);\n});\n");
    h.bit("add comp3");
    let r = h.run("test comp3");
    assert!(
        !r.ok,
        "a spec file that couldn't run fails, as legacy: {}",
        r.out
    );
    assert!(
        r.out
            .contains("1 component · 1 spec file couldn't run: no tests ran"),
        "{}",
        r.out
    );
    let (out, ok, summary) = github(&h, "test comp3");
    assert!(!ok, "{out}");
    assert!(out.lines().any(|l| l.starts_with("::error file=comp3/comp3.spec.js") && l.contains("title=Test failed · the spec file couldn't run · my-scope/comp3::Cannot find module './missing.js'")), "{out}");
    assert!(
        summary.contains("❌ failed: 1 spec file couldn't run: no tests ran"),
        "{summary}"
    );
}

#[test]
fn github_lint_annotates_a_lint_error() {
    let h = ws();
    h.write(
        "comp2/index.js",
        "var unused = 1;\nmodule.exports = () => 2;\n",
    );
    let (out, _, summary) = github(&h, "lint comp2");
    let line = out
        .lines()
        .find(|l| {
            l.starts_with("::error file=comp2/index.js,line=1,")
                || l.starts_with("::warning file=comp2/index.js,line=1,")
        })
        .unwrap_or_else(|| panic!("no lint annotation:\n{out}"));
    assert!(line.contains("· my-scope/comp2::"), "{line}");
    assert!(summary.contains("### bitx lint"), "{summary}");
    assert_no_machine_paths(&h, &out);
}

#[test]
fn github_masks_the_token_and_plain_output_never_prints_it() {
    let h = Helper::new();
    let r = h.run_with(
        "status",
        &[
            ("GITHUB_ACTIONS", "true"),
            ("BIT_CONFIG_USER_TOKEN", "tok-1234567890"),
        ],
    );
    assert!(r.out.contains("::add-mask::tok-1234567890"), "{}", r.out);
    let r = h.run_with("status", &[("BIT_CONFIG_USER_TOKEN", "tok-1234567890")]);
    assert!(!r.out.contains("tok-1234567890"), "{}", r.out);
}

#[test]
fn gitlab_sections_and_the_code_quality_report() {
    let h = ws();
    let report = h.root.join("gl-code-quality-report.json");
    let env = [
        ("GITLAB_CI", "true"),
        ("BITX_CODEQUALITY_REPORT", report.to_str().unwrap()),
    ];
    // (the harness strips the markers' `ESC[0K`)
    let out = h.run_with("install", &env).out;
    assert!(
        out.contains("section_start:")
            && out.contains(":bitx_1_bitx_install[collapsed=true]\rbitx install"),
        "{out:?}"
    );
    assert!(
        out.contains("section_end:") && out.contains(":bitx_1_bitx_install\r"),
        "{out:?}"
    );
    let out = h.run_with("check-types -u", &env).out;
    assert!(
        out.contains(
            "comp1/index.ts:1:14: error TS2322: Type 'string' is not assignable to type 'number'."
        ),
        "{out}"
    );
    let entries: Value = serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
    let e = &entries[0];
    assert_eq!(
        e["description"],
        "Type 'string' is not assignable to type 'number'."
    );
    assert_eq!(e["check_name"], "TS2322");
    assert_eq!(e["severity"], "major");
    assert_eq!(e["location"]["path"], "comp1/index.ts");
    assert_eq!(e["location"]["lines"]["begin"], 1);
    assert_eq!(e["fingerprint"].as_str().unwrap().len(), 40);
    // a second step of the job adds to it, each problem once
    h.run_with("check-types -u", &env);
    let again: Value = serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
    assert_eq!(
        again.as_array().unwrap().len(),
        entries.as_array().unwrap().len()
    );
}

#[test]
fn azure_groups_logged_issues_and_the_uploaded_summary() {
    let h = ws();
    let temp = h.root.join("agent-temp");
    std::fs::create_dir_all(&temp).unwrap();
    let env = [
        ("TF_BUILD", "True"),
        ("AGENT_TEMPDIRECTORY", temp.to_str().unwrap()),
    ];
    let out = h.run_with("install", &env).out;
    assert!(
        out.contains("##[group]bitx install") && out.contains("##[endgroup]"),
        "{out}"
    );
    let out = h.run_with("check-types -u", &env).out;
    assert!(out.contains("##vso[task.logissue type=error;sourcepath=comp1/index.ts;linenumber=1;columnnumber=14;code=TS2322]TS2322 · check-types: Type 'string' is not assignable to type 'number'."), "{out}");
    let upload = out
        .lines()
        .find_map(|l| l.strip_prefix("##vso[task.uploadsummary]"))
        .unwrap_or_else(|| panic!("no summary uploaded:\n{out}"));
    assert!(
        std::fs::read_to_string(upload)
            .unwrap()
            .contains("### bitx check-types"),
        "{upload}"
    );
}

#[test]
fn teamcity_blocks_messages_and_a_build_problem() {
    let h = ws();
    let env = [("TEAMCITY_VERSION", "2024.1")];
    let out = h.run_with("install", &env).out;
    assert!(
        out.contains("##teamcity[blockOpened name='bitx install']")
            && out.contains("##teamcity[blockClosed name='bitx install']"),
        "{out}"
    );
    let out = h.run_with("check-types -u", &env).out;
    assert!(out.contains("##teamcity[message text='comp1/index.ts:1:14: error TS2322: Type |'string|' is not assignable to type |'number|'.' status='ERROR']"), "{out}");
    assert!(out.contains("##teamcity[buildProblem description='bitx check-types: 1 error' identity='bitx-check-types']"), "{out}");
}

#[test]
fn plain_ci_sections_with_timings_and_standard_problem_lines() {
    let h = ws();
    let out = h.bit("install");
    assert!(
        out.lines().any(|l| l == "==> bitx install")
            && out.lines().any(|l| l.starts_with("==> bitx install · ")),
        "{out}"
    );
    assert!(
        !out.contains("::group::") && !out.contains("\x1b["),
        "plain and uncolored:\n{out:?}"
    );
    // a known CI without its own markers (Jenkins), or the plain format forced: problems as standard lines
    let out = h
        .run_with("check-types -u", &[("JENKINS_URL", "http://jenkins")])
        .out;
    assert!(
        out.contains(
            "comp1/index.ts:1:14: error TS2322: Type 'string' is not assignable to type 'number'."
        ),
        "{out}"
    );
    let out = h
        .run_with("check-types -u", &[("BITX_CI_FORMAT", "plain")])
        .out;
    assert!(
        out.contains(
            "comp1/index.ts:1:14: error TS2322: Type 'string' is not assignable to type 'number'."
        ),
        "{out}"
    );
    // any other CI: the command's own report only, each problem once
    let out = h.run("check-types -u").out;
    assert!(!out.contains("comp1/index.ts:1:14: error TS2322"), "{out}");
    // a forced format wins over the provider's
    let out = h
        .run_with(
            "install",
            &[("GITHUB_ACTIONS", "true"), ("BITX_CI_FORMAT", "plain")],
        )
        .out;
    assert!(
        out.lines().any(|l| l == "==> bitx install") && !out.contains("::group::"),
        "{out}"
    );
}
