//! `bit env get <component> [--services a,b]` (legacy scopes/envs/envs/envs.cmd.ts GetEnvCmd): the env's id, then
//! each env service's section - its aspect id as a title and what it renders about the env. Legacy's only e2e for it
//! is scripts.e2e.ts's (the scripts section, ported in scripts_legacy.rs); these cases cover the other services on
//! a core env (teambit.harmony/node, the default), whose answers come from Bit's own aspects.

#[allow(unused_imports)]
use crate::common;

use common::*;

/// every service the core node env implements, each with what its `render` says (compiler.service.ts,
/// tester.service.ts, linter.service.ts, formatter.service.ts, pkg.service.ts, dependencies.service.ts)
#[test]
fn every_service_of_the_env() {
    let h = Helper::new();
    h.bar_foo();
    let out = h.bit("env get bar/foo");
    assert!(
        out.starts_with("Environment: teambit.harmony/node\n"),
        "{out}"
    );
    for (service, says) in [
        (
            "teambit.compilation/compiler",
            "configured compiler: teambit.typescript/typescript (TypeScript @ ",
        ),
        ("teambit.defender/tester", "configured tester: "),
        ("teambit.defender/linter", "configured linter: "),
        ("teambit.defender/formatter", "configured formatter: "),
        ("teambit.pkg/pkg", "configured package.json properties: "),
        (
            "teambit.dependencies/dependency-resolver",
            "configured dependencies:",
        ),
    ] {
        assert!(
            out.contains(&format!("\n{service}\n\n")),
            "no {service} section: {out}"
        );
        assert!(out.contains(says), "{service}: {out}");
    }
    assert!(
        out.contains("\"compilerOptions\""),
        "the compiler's config: {out}"
    );
    assert!(
        out.contains("\"main\": \"dist/{main}.js\""),
        "pkg's package.json props: {out}"
    );
}

/// `--services`: only the sections asked for, in a comma-separated list.
#[test]
fn only_the_services_asked_for() {
    let h = Helper::new();
    h.bar_foo();
    let out = h.bit("env get bar/foo --services teambit.pkg/pkg,teambit.defender/formatter");
    assert!(
        out.contains("\nteambit.pkg/pkg\n\n") && out.contains("\nteambit.defender/formatter\n\n"),
        "{out}"
    );
    assert!(
        !out.contains("teambit.compilation/compiler") && !out.contains("teambit.defender/linter"),
        "{out}"
    );
}

/// a name no workspace component has: legacy's "component for env … was not found".
#[test]
fn an_unknown_component() {
    let h = Helper::new();
    h.bar_foo();
    let out = h.fails("env get no/such");
    assert!(
        out.contains("component for env no/such was not found"),
        "{out}"
    );
}
