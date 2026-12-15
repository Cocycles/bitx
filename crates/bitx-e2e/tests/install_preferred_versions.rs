//! Which version a transitive range takes, as pnpm's resolver (and legacy Bit 2.2.164's install, with no lockfile)
//! picks it: a version the dependent's parent or an ancestor above it depends on is preferred (pnpm hands each level's
//! resolved versions down to the subtrees under it), a version an unrelated branch pinned is not - that range takes
//! its highest version.
//!
//! Offline: the case's own packages, from its local npm registry. @ci/t at 1.0.0, 1.1.0 and 2.0.0 (latest); roots:
//! - @ci/a: @ci/t 1.0.0 exactly and @ci/c, whose `@ci/t: ^1.0.0` sees its sibling's 1.0.0;
//! - @ci/e: @ci/t 1.0.0 exactly and @ci/f → @ci/g, whose `^1.0.0` sees its grandparent's 1.0.0;
//! - @ci/b → @ci/d, whose `^1.0.0` has no 1.0.0 above it (only cousins pin it): the highest 1.x, 1.1.0.
//!
//! (legacy's layout for this graph, from a fresh `bit install`: c → t@1.0.0, g → t@1.0.0, d → t@1.1.0)

use crate::common;

use common::*;

fn publish(h: &Helper, reg: &NpmRegistry) {
    for v in ["1.0.0", "1.1.0", "2.0.0"] {
        reg.publish(h, &Package::new("@ci/t", v));
    }
    let with = |name: &str, deps: Value| {
        Package::new(name, "1.0.0").manifest(json!({ "dependencies": deps }))
    };
    reg.publish(h, &with("@ci/c", json!({ "@ci/t": "^1.0.0" })));
    reg.publish(
        h,
        &with("@ci/a", json!({ "@ci/t": "1.0.0", "@ci/c": "1.0.0" })),
    );
    reg.publish(h, &with("@ci/d", json!({ "@ci/t": "^1.0.0" })));
    reg.publish(h, &with("@ci/b", json!({ "@ci/d": "1.0.0" })));
    reg.publish(h, &with("@ci/g", json!({ "@ci/t": "^1.0.0" })));
    reg.publish(h, &with("@ci/f", json!({ "@ci/g": "1.0.0" })));
    reg.publish(
        h,
        &with("@ci/e", json!({ "@ci/t": "1.0.0", "@ci/f": "1.0.0" })),
    );
}

/// The @ci/t version `pkg`'s own node_modules links.
fn t_of(h: &Helper, pkg: &str) -> String {
    let p = h.path(&format!(
        "node_modules/.pnpm/@ci+{pkg}@1.0.0/node_modules/@ci/t/package.json"
    ));
    let pj: Value = serde_json::from_str(
        &std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())),
    )
    .unwrap();
    pj["version"].as_str().unwrap().to_string()
}

#[test]
fn a_range_prefers_the_versions_above_it_not_an_unrelated_branchs() {
    let h = Helper::new();
    let reg = h.npm_registry(&["@ci"]);
    publish(&h, &reg);
    h.keep(reg);
    let out = h.bit("install @ci/a@1.0.0 @ci/b@1.0.0 @ci/e@1.0.0");
    for fresh in [false, true] {
        if fresh {
            h.remove("node_modules");
            h.remove("bit.lock");
            h.bit("install");
        }
        assert_eq!(
            t_of(&h, "c"),
            "1.0.0",
            "a sibling's version (fresh: {fresh}) {out}"
        );
        assert_eq!(
            t_of(&h, "g"),
            "1.0.0",
            "an ancestor's sibling's version (fresh: {fresh})"
        );
        assert_eq!(
            t_of(&h, "d"),
            "1.1.0",
            "only a cousin's: the highest (fresh: {fresh})"
        );
    }
}
