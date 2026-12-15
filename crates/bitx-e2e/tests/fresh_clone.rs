//! A manifest-mode workspace fresh from git: its files and bit.lock, an empty local scope. The first command that reads
//! components fetches the exported versions bit.lock records (what `bitx import` does), so `status` after
//! `git clone` + `pnpm install` lists the units instead of "objects missing".

use crate::common;

use common::Helper;
use std::fs;

const R: &str = "remote-scope";

fn files(h: &Helper) {
    h.write(
        "package.json",
        r#"{ "name": "root", "private": true, "workspaces": ["packages/*"] }"#,
    );
    h.write(
        "packages/oven/package.json",
        r#"{ "name": "oven", "version": "2.3.0", "main": "index.ts" }"#,
    );
    h.write(
        "packages/oven/index.ts",
        "export function bake(minutes: number): string { return `baked ${minutes}`; }\n",
    );
}

#[test]
fn the_first_status_after_a_clone_fetches_the_versions_bit_lock_records() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    files(&h);
    h.bit("tag -m first");
    h.bit("export");

    // the clone: the same files and bit.lock, a local scope of its own (empty), the same remote
    let c = h.another_workspace("clone", R);
    c.remove(".bitmap");
    files(&c);
    fs::copy(h.path("bit.lock"), c.path("bit.lock")).unwrap();

    // (the suite's BITX_BIT_CLOUD=off, as CI runs it: a scope directory remote is the workspace's own, still fetched)
    let first = c.run_with("status", &[("BITX_BIT_CLOUD", "off")]);
    assert!(first.ok, "{}", first.out);
    let out = first.out;
    assert!(
        out.contains("fetching 1 component version recorded in bit.lock"),
        "{out}"
    );
    assert!(!out.contains("objects missing"), "{out}");
    assert!(out.contains("oven"), "{out}");
    // fetched once: the next command has nothing to fetch
    let again = c.bit("status");
    assert!(!again.contains("fetching"), "{again}");
    assert!(!again.contains("objects missing"), "{again}");
}

/// with bit.cloud off, a scope that isn't one of the workspace's own remotes (it would be bit.cloud's) isn't fetched
#[test]
fn bit_cloud_off_fetches_nothing_from_bit_cloud() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    files(&h);
    h.bit("tag -m first");
    h.bit("export");
    let c = h.another_workspace("clone", R);
    c.remove(".bitmap");
    files(&c);
    fs::copy(h.path("bit.lock"), c.path("bit.lock")).unwrap();
    // the clone without the remote: remote-scope would be looked up on bit.cloud
    let scope_json = c.path(".bit/scope.json");
    let mut v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&scope_json).unwrap()).unwrap();
    v["remotes"] = serde_json::json!({});
    fs::write(&scope_json, v.to_string()).unwrap();
    let out = c.run_with("status", &[("BITX_BIT_CLOUD", "off")]).out;
    assert!(!out.contains("fetching"), "{out}");
    assert!(out.contains("objects missing"), "{out}");
}

fn files_with_a_dependency(h: &Helper) {
    h.write(
        "package.json",
        r#"{ "name": "root", "private": true, "workspaces": ["packages/*"] }"#,
    );
    h.write("packages/oven/package.json", r#"{ "name": "oven", "version": "2.3.0", "main": "index.ts", "dependencies": { "@ci/heat": "1.0.0" } }"#);
    h.write("packages/oven/index.ts", "import { heat } from '@ci/heat';\n\nexport function bake(minutes: number): string { return heat(minutes); }\n");
}

/// A clone whose scope refuses it at first (a scope server requiring a token it doesn't send): its first install can't
/// fetch the versions bit.lock records, and plans those components from their files and manifests (as new ones)
/// instead of writing a lock without what they need - their env's packages too; the next install, with access (the scope itself), asks again at once - an unanswered lookup isn't an
/// answer to remember - and installs from the same, full bit.lock.
#[test]
fn an_install_refused_by_the_scope_keeps_bit_lock_and_the_next_one_asks_again() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    let reg = h.npm_registry(&["@ci"]);
    reg.publish(
        &h,
        &common::Package::new("@ci/heat", "1.0.0")
            .file("index.js", "exports.heat = (m) => `baked ${m}`;\n"),
    );
    files_with_a_dependency(&h);
    h.bit("install");
    h.bit("tag -m first");
    h.bit("export");
    // (the lock as the tagged version installs: its env's packages too)
    h.bit("install");
    let lock = fs::read_to_string(h.path("bit.lock")).unwrap();
    assert!(
        lock.contains("@ci/heat@1.0.0") && lock.contains("@types/node"),
        "{lock}"
    );

    // the clone reaches the scope over HTTP, behind a token
    let server = common::start_scope_server(&h, &h.root.join(R), &["--require-token", "s3cret"]);
    let c = h.another_workspace("clone", R);
    c.remove(".bitmap");
    files_with_a_dependency(&c);
    fs::copy(h.path("bit.lock"), c.path("bit.lock")).unwrap();
    c.connect_url(R, &server.url);
    h.keep(server);

    let refused = c.run_with("install", &[("BITX_BIT_CLOUD", "off")]);
    assert!(
        refused.ok && refused.out.contains("couldn't be fetched"),
        "{}",
        refused.out
    );
    assert_eq!(
        fs::read_to_string(c.path("bit.lock")).unwrap(),
        lock,
        "{}",
        refused.out
    );

    c.connect(R, &h.root.join(R));
    let with_access = c.run_with("install", &[("BITX_BIT_CLOUD", "off")]);
    assert!(with_access.ok, "{}", with_access.out);
    assert!(
        with_access
            .out
            .contains("fetching 1 component version recorded in bit.lock"),
        "{}",
        with_access.out
    );
    assert_eq!(
        fs::read_to_string(c.path("bit.lock")).unwrap(),
        lock,
        "{}",
        with_access.out
    );
    let status = c.run_with("status", &[("BITX_BIT_CLOUD", "off")]).out;
    assert!(
        !status.contains("objects missing"),
        "{status}\n{}",
        with_access.out
    );
}

/// While the scope refuses the clone, the install still records deliberate changes to a component it couldn't fetch:
/// an upgrade and a removed dependency, beside its env's packages, which stay.
#[test]
fn an_install_refused_by_the_scope_still_records_deliberate_changes() {
    let h = Helper::with_remote(R);
    h.remove(".bitmap");
    let reg = h.npm_registry(&["@ci"]);
    for v in ["1.0.0", "1.1.0"] {
        reg.publish(
            &h,
            &common::Package::new("@ci/heat", v)
                .file("index.js", "exports.heat = (m) => `baked ${m}`;\n"),
        );
    }
    reg.publish(
        &h,
        &common::Package::new("@ci/smoke", "1.0.0").file("index.js", "exports.smoke = 1;\n"),
    );
    let manifest = |heat: &str, smoke: bool| {
        let smoke = if smoke {
            r#", "@ci/smoke": "1.0.0""#
        } else {
            ""
        };
        format!(
            r#"{{ "name": "oven", "version": "2.3.0", "main": "index.ts", "dependencies": {{ "@ci/heat": "{heat}"{smoke} }} }}"#
        )
    };
    let write = |w: &Helper, heat: &str, smoke: bool| {
        w.write(
            "package.json",
            r#"{ "name": "root", "private": true, "workspaces": ["packages/*"] }"#,
        );
        w.write("packages/oven/package.json", &manifest(heat, smoke));
        let import = if smoke {
            "import { smoke } from '@ci/smoke';\n"
        } else {
            ""
        };
        w.write("packages/oven/index.ts", &format!("import {{ heat }} from '@ci/heat';\n{import}\nexport function bake(minutes: number): string {{ return heat(minutes); }}\n"));
    };
    write(&h, "1.0.0", true);
    h.bit("install");
    h.bit("tag -m first");
    h.bit("export");
    h.bit("install");

    let server = common::start_scope_server(&h, &h.root.join(R), &["--require-token", "s3cret"]);
    let c = h.another_workspace("clone", R);
    c.remove(".bitmap");
    write(&c, "1.1.0", false);
    fs::copy(h.path("bit.lock"), c.path("bit.lock")).unwrap();
    c.connect_url(R, &server.url);
    h.keep(server);

    let out = c.run_with("install --log", &[("BITX_BIT_CLOUD", "off")]);
    assert!(
        out.ok && out.out.contains("couldn't be fetched"),
        "{}",
        out.out
    );
    let lock = fs::read_to_string(c.path("bit.lock")).unwrap();
    assert!(
        lock.contains("\"@ci/heat@1.1.0\"") && !lock.contains("@ci/heat@1.0.0"),
        "the upgrade: {lock}"
    );
    assert!(
        !lock.contains("@ci/smoke"),
        "the removed dependency: {lock}"
    );
    assert!(
        lock.contains("@types/node"),
        "the env's packages: {lock}\n{}",
        out.out
    );
}
