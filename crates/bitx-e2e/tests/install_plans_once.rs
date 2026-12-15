//! A first install on a fresh machine (a CI runner, a new clone) plans once and lays node_modules out once, also when the
//! components' env is a package the install itself brings: the env is read from the package store (fetched while the
//! install plans) for its env.jsonc peers, instead of an install that lays everything out without them and a second one
//! once the env is in node_modules. Every package is laid out with its own dependencies (no "planned without" repair).

use crate::common;

use common::*;

const R: &str = "remote-scope";

/// my-env: an env component whose env.jsonc names a peer, `@ci/env-peer`, that its components don't depend on.
const MY_ENV: &str = "export class MyEnv {\n  name = 'my-env';\n}\n\nexport default new MyEnv();\n";

/// comp1 on my-env, depending on comp2 at its exported version; all exported (built: the remote serves their
/// packages). A second workspace imports comp1 only: my-env and comp2 are packages there, not installed yet.
/// (the registry is returned: it serves while it lives)
fn exported() -> (Helper, Helper, NpmRegistry) {
    let h = Helper::with_remote(R);
    let reg = h.npm_registry(&["@ci"]);
    reg.publish(&h, &Package::new("@ci/env-peer", "1.0.0"));
    reg.publish(&h, &Package::new("@ci/comp2-dep", "1.0.0"));
    h.write("my-env/my-env.bit-env.ts", MY_ENV);
    h.write(
        "my-env/index.ts",
        "export { MyEnv } from './my-env.bit-env';\n",
    );
    h.write("my-env/env.jsonc", &serde_json::to_string_pretty(&json!({ "policy": { "peers": [{ "name": "@ci/env-peer", "version": "1.0.0", "supportedRange": "^1.0.0" }] } })).unwrap());
    h.bit("add my-env");
    h.bit("env set my-env teambit.envs/env");
    h.write(
        "comp2/index.js",
        "module.exports = require('@ci/comp2-dep');\n",
    );
    h.write(
        "comp1/index.js",
        &format!("module.exports = require('@{R}/comp2');\n"),
    );
    h.bit("add comp2");
    h.bit("add comp1");
    h.bit("install @ci/comp2-dep@1.0.0");
    h.bit("tag my-env comp2 -m first");
    h.bit(&format!("env set comp1 {R}/my-env"));
    h.bit("install");
    h.bit("tag comp1 -m first");
    h.bit("export");
    let h2 = h.another_workspace("ws2", R);
    h2.bit(&format!("import {R}/comp1 --skip-dependency-installation"));
    (h, h2, reg)
}

#[test]
fn a_first_install_plans_the_envs_peers_with_everything_else() {
    let (_h, h2, _reg) = exported();
    let r = h2.run("install --log=info");
    assert!(r.ok, "{}", r.out);
    let links: Vec<&str> = r
        .out
        .lines()
        .filter(|l| l.starts_with("linking "))
        .collect();
    assert_eq!(
        links.len(),
        1,
        "one install lays out node_modules, once:\n{}",
        r.out
    );
    assert!(!r.out.contains("planned without"), "{}", r.out);
    assert!(
        h2.path("node_modules/@ci/env-peer/package.json").exists(),
        "the env's peer isn't installed:\n{}",
        r.out
    );
    assert!(
        h2.path(&format!("node_modules/@{R}/my-env/package.json"))
            .exists(),
        "the env isn't installed:\n{}",
        r.out
    );
    // nothing left for the next install
    let again = h2.run("install --log=info");
    assert!(
        again.ok && !again.out.lines().any(|l| l.starts_with("linking ")),
        "{}",
        again.out
    );
}
