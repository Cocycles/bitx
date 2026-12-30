//! A registry package's variant planned in a component's own peer context (the component has its own version of a
//! peer the package peers on) plans only what its dependencies already are: planned nodes, or variants made in the
//! same pass. A dependency that is neither - an edge target the plan left out, like another platform's binary, or an
//! id only a stored dependency graph names - was added to the plan bare, with none of its own dependencies (the plan
//! check: "N packages planned without a dependency they declare").
//!
//! Offline: the packages are the case's own, from its local npm registry; the lane is exported to a local remote.

use crate::common;

use common::*;

const R: &str = "remote-scope";

/// An OS this machine isn't: what makes `other-bin` another platform's binary.
fn other_os() -> &'static str {
    if cfg!(target_os = "windows") {
        "darwin"
    } else {
        "win32"
    }
}

/// The `.pnpm` dir names of the install.
fn pnpm_dirs(h: &Helper, out: &str) -> Vec<String> {
    assert!(!out.contains("planned without a dependency"), "{out}");
    std::fs::read_dir(h.path("node_modules/.pnpm")).unwrap_or_else(|e| panic!("no node_modules/.pnpm ({e}):\n{out}")).flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect()
}

/// comp1 (its own peerish 1.0.0, and user-pkg - which peers on peerish and has another platform's binary as an
/// optional dependency, the binary depending on a helper of its own) and comp2 (the root's peerish 2.0.0): comp1's
/// user-pkg is a variant on peerish 1.0.0, and the binary it names is never planned - nor laid out bare. Then snapped
/// on the lane `dev`, exported, and imported into a second workspace, which installs from the stored dependency graphs
/// alone (nothing locked).
#[test]
fn an_own_context_variant_never_plans_a_dependency_the_plan_left_out() {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&[]);
    for p in [
        Package::new("peerish", "1.0.0"),
        Package::new("peerish", "2.0.0"),
        Package::new("bin-helper", "1.0.0"),
        Package::new("other-bin", "1.0.0").manifest(json!({ "os": [other_os()], "dependencies": { "bin-helper": "1.0.0" } })),
        Package::new("user-pkg", "1.0.0").manifest(json!({ "optionalDependencies": { "other-bin": "1.0.0" }, "peerDependencies": { "peerish": "*" } })),
        Package::new("@types/jest", "26.0.20"),
        Package::new("@types/node", "22.10.5"),
    ] {
        reg.publish(&h, &p);
    }
    reg.route_all(&h);
    h.keep(reg);
    h.write("comp1/index.js", "require('user-pkg');\nrequire('peerish');\nmodule.exports = 1;\n");
    h.write("comp2/index.js", "require('peerish');\nmodule.exports = 2;\n");
    for c in ["comp1", "comp2"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("deps set comp1 user-pkg@1.0.0 peerish@1.0.0");
    h.bit("deps set comp2 peerish@2.0.0");
    let check = |h: &Helper, out: &str| {
        let dirs = pnpm_dirs(h, out);
        assert!(dirs.iter().any(|d| d.starts_with("user-pkg@1.0.0") && d.contains("peerish@1.0.0")), "comp1's own user-pkg variant: {dirs:?}\n{out}");
        assert!(!dirs.iter().any(|d| d.starts_with("other-bin@")), "another platform's binary planned: {dirs:?}\n{out}");
    };
    let out = h.bit("install");
    check(&h, &out);

    h.bit("lane create dev");
    h.bit("snap --skip-build -m lane");
    h.bit("export");
    let h2 = h.another_workspace("ws2", R);
    h2.bit(&format!("lane import {R}/dev -x"));
    assert!(!h2.path("bit.lock").exists(), "nothing locked: resolved from the stored graphs");
    let out = h2.bit("install");
    check(&h2, &out);
}
