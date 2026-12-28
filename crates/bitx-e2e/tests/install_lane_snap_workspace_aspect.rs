//! A workspace aspect is linked from the workspace for every dependent - also a registry package's variant planned in a
//! component's own peer context (pnpm's per-project peers: the component has its own version of a peer the package
//! peers on). Before, that variant's dependency on the aspect's link node (`name@<snap hash>` for an aspect snapped on
//! a lane, `name@0.0.0` for a new one) was planned as a package, looked up in the registry at that version, and the
//! install failed: "isn't published". A lane imported into a fresh workspace installs it the same way.
//!
//! Offline: the packages are the case's own, from its local npm registry; the lane is exported to a local remote.

use crate::common;

use common::*;

const R: &str = "remote-scope";
const ASPECT: &str = "@remote-scope/my-aspect";

fn aspect_pkg(version: &str) -> Package {
    Package::new(ASPECT, version)
        .manifest(json!({ "componentId": { "scope": R, "name": "my-aspect", "version": version } }))
        .file("dist/my-aspect.aspect.js", &format!("exports.version = '{version}';\n"))
        .file("index.js", &format!("exports.version = '{version}';\n"))
}

/// The workspace aspect (`ASPECT` in node_modules: the component's files) and, as dir names, the `.pnpm` nodes of user-pkg.
fn linked_aspect(h: &Helper, component_dir: &str, out: &str) -> (std::path::PathBuf, Vec<String>) {
    assert!(!out.contains("couldn't be fetched"), "{out}");
    let aspect = h.path(&format!("node_modules/{ASPECT}")).canonicalize().unwrap_or_else(|_| panic!("the aspect isn't linked:\n{out}"));
    // (the component's package dir: its files linked to the component's)
    let index = aspect.join("index.js").canonicalize().unwrap();
    assert!(index.starts_with(h.path(component_dir).canonicalize().unwrap()), "the aspect is the workspace component: {}", index.display());
    let pnpm = h.path("node_modules/.pnpm");
    let names: Vec<String> = std::fs::read_dir(&pnpm).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    // no registry copy of the aspect, at any version form
    assert!(!names.iter().any(|n| n.starts_with("@remote-scope+my-aspect@")), "{names:?}");
    (aspect, names.into_iter().filter(|d| d.starts_with("user-pkg@1.0.0")).collect())
}

/// The aspect, comp1 (its own peerish 1.0.0, and user-pkg - which depends on a published version of the aspect and
/// peers on peerish) and comp2 (the root's peerish 2.0.0), installed with nothing locked; then snapped on the lane
/// `dev`, exported, and imported into a second workspace, which installs from scratch.
#[test]
fn a_workspace_aspect_is_linked_in_a_components_own_peer_context() {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&[]);
    for p in [
        aspect_pkg("0.0.1"),
        Package::new("peerish", "1.0.0"),
        Package::new("peerish", "2.0.0"),
        Package::new("user-pkg", "1.0.0").manifest(json!({ "dependencies": { ASPECT: "0.0.1" }, "peerDependencies": { "peerish": "*" } })),
        Package::new("@types/jest", "26.0.20"),
        Package::new("@types/node", "22.10.5"),
    ] {
        reg.publish(&h, &p);
    }
    reg.route_all(&h);
    reg.route_scope(&h, "@remote-scope");
    h.keep(reg);
    h.write("my-aspect/my-aspect.aspect.js", "module.exports.MyAspect = { id: 'my-aspect' };\n");
    h.write("my-aspect/index.js", "module.exports = require('./my-aspect.aspect');\n");
    h.write("comp1/index.js", "require('user-pkg');\nrequire('peerish');\nmodule.exports = 1;\n");
    h.write("comp2/index.js", "require('peerish');\nmodule.exports = 2;\n");
    for c in ["my-aspect", "comp1", "comp2"] {
        h.bit(&format!("add {c}"));
    }
    h.bit("deps set comp1 user-pkg@1.0.0 peerish@1.0.0");
    h.bit("deps set comp2 peerish@2.0.0");
    let out = h.bit("install");
    let (aspect, variants) = linked_aspect(&h, "my-aspect", &out);
    // comp1's own user-pkg (its peerish 1.0.0 variant) and the root's both link the workspace aspect
    assert!(variants.iter().any(|d| d.contains("peerish@1.0.0")), "comp1's own user-pkg variant: {variants:?}");
    for v in &variants {
        let dep = h.path(&format!("node_modules/.pnpm/{v}/node_modules/{ASPECT}")).canonicalize().unwrap_or_else(|_| panic!("{v} has no {ASPECT}"));
        assert_eq!(dep, aspect, "{v}'s aspect is the workspace component");
    }

    h.bit("lane create dev");
    h.bit("snap --skip-build -m lane");
    h.bit("export");
    let h2 = h.another_workspace("ws2", R);
    h2.bit(&format!("lane import {R}/dev -x"));
    assert!(!h2.path("bit.lock").exists(), "nothing locked: resolved from scratch");
    let out = h2.bit("install");
    linked_aspect(&h2, &format!("{R}/my-aspect"), &out);
}
