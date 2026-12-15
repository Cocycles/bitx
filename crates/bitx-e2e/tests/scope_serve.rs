//! `bitx scope serve`: a bare scope over HTTP. A workspace exports to it and imports from it by URL (`bitx remote add
//! http://…`), lists it and its lanes (and removes one), and its npm registry (`/npm`) serves the scope's built components to plain
//! npm; publishing is refused unless the server allows it, and a server started with a token answers only requests
//! that carry it.

use crate::common;

use common::*;
use std::process::Command;

/// a dotless scope: `populate_in`'s components require each other as `@acme-remote/compN`
const R: &str = "acme-remote";
/// a scope with an owner: its packages are `@acme/remote.<name>`
const OWNED: &str = "acme.remote";

/// `npm <args>` in `dir` as the case's HOME: (ok, stdout + stderr).
fn npm(h: &Helper, dir: &std::path::Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(node_tool("npm"))
        .args(args)
        .current_dir(dir)
        .env("HOME", h.root.join("home"))
        .env("USERPROFILE", h.root.join("home"))
        .env(
            "LOCALAPPDATA",
            h.root.join("home").join("AppData").join("Local"),
        )
        .output()
        .unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

#[test]
fn remote_add_names_the_remote_by_the_server_and_export_import_go_over_http() {
    let h = Helper::new_with_scope(R);
    let dir = h.remote(R);
    let server = start_scope_server(&h, &dir, &[]);
    // the remote's name comes from the server
    h.bit(&format!("remote add {}", server.url));
    let sj: Value = serde_json::from_str(&h.read(".bit/scope.json")).unwrap();
    assert_eq!(sj["remotes"][R], json!(server.url), "{sj}");

    h.populate_in(R, 2);
    h.bit("tag");
    h.bit("export");
    // the objects are in the served scope directory
    let listed = h.run(&format!(
        "cat-component {R}/comp1 --scope {}",
        dir.display()
    ));
    assert!(listed.ok, "{}", listed.out);

    let w = h.another_workspace("ws2", R);
    w.connect_url(R, &server.url);
    w.bit(&format!("import {R}/comp1 -x"));
    assert_eq!(w.bitmap()["comp1"]["version"], "0.0.1");
    w.bit(&format!("import {R}/comp2 -x"));
    assert_eq!(w.bitmap()["comp2"]["version"], "0.0.1");
}

#[test]
fn list_and_lanes_of_a_served_scope() {
    let h = Helper::new_with_scope(R);
    let server = h.serve_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    h.bit("lane create dev");
    h.bit("snap --unmodified");
    h.bit("export");
    let list = h.json(&format!("list {R}"));
    assert!(list.to_string().contains(&format!("{R}/comp1")), "{list}");
    let lanes = h.json(&format!("lane list --remote {R}"));
    assert!(lanes.to_string().contains("dev"), "{lanes}");
    // and removes the lane there (not merged: forced)
    h.bit(&format!("lane remove {R}/dev --remote --force --silent"));
    let lanes = h.json(&format!("lane list --remote {R}"));
    assert!(!lanes.to_string().contains("\"dev\""), "{lanes}");
    drop(server);
}

#[test]
fn a_second_export_that_does_not_build_on_the_remote_head_is_refused() {
    let h = Helper::new_with_scope(R);
    let server = h.serve_remote(R);
    h.populate_in(R, 1);
    h.bit("tag");
    h.bit("export");
    let w = h.another_workspace("ws2", R);
    w.connect_url(R, &server.url);
    w.bit(&format!("import {R}/comp1 -x"));
    w.write(
        &format!("{R}/comp1/index.js"),
        "module.exports = () => 'from ws2';",
    );
    w.bit("tag");
    w.bit("export");
    h.write("comp1/index.js", "module.exports = () => 'from ws1';");
    h.bit("tag");
    let out = h.fails("export");
    assert!(out.contains("merge conflict on remote"), "{out}");
}

#[test]
fn the_npm_registry_serves_built_components_to_npm() {
    let h = Helper::new_with_scope(OWNED);
    let server = h.serve_remote(OWNED);
    h.write(
        "comp1/index.js",
        "module.exports = () => 'hello from comp1';",
    );
    h.bit("add comp1");
    h.bit("install");
    h.bit("tag --build");
    h.bit("export");
    let registry = format!("{}/npm/", server.url);
    let (status, packument) = http(&server.url, "GET", "/npm/@acme%2fremote.comp1", b"");
    assert_eq!(status, 200, "{packument}");
    let p: Value = serde_json::from_str(&packument).unwrap();
    assert_eq!(p["dist-tags"]["latest"], "0.0.1", "{p}");
    assert!(
        p["versions"]["0.0.1"]["dist"]["tarball"]
            .as_str()
            .unwrap()
            .starts_with(&registry),
        "{p}"
    );

    let dir = h.root.join("consumer");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        h.root.join("home/.npmrc"),
        format!("@acme:registry={registry}\n"),
    )
    .unwrap();
    assert!(npm(&h, &dir, &["init", "-y"]).0);
    let (ok, out) = npm(
        &h,
        &dir,
        &[
            "install",
            "@acme/remote.comp1@0.0.1",
            "--no-audit",
            "--no-fund",
        ],
    );
    assert!(ok, "{out}");
    let run = Command::new("node")
        .args(["-e", "console.log(require('@acme/remote.comp1')())"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "hello from comp1"
    );
}

#[test]
fn the_npm_registry_is_read_only_unless_publishing_is_allowed() {
    let h = Helper::new();
    let ro_dir = h.remote("ro");
    let ro = start_scope_server(&h, &ro_dir, &[]);
    let body = json!({ "name": "@acme/pkg", "versions": { "1.0.0": { "name": "@acme/pkg", "version": "1.0.0" } }, "dist-tags": { "latest": "1.0.0" }, "_attachments": {} });
    let (status, _) = http(
        &ro.url,
        "PUT",
        "/npm/@acme%2fpkg",
        body.to_string().as_bytes(),
    );
    assert_eq!(status, 403);

    let reg = h.npm_registry(&["@acme"]);
    reg.publish(
        &h,
        &Package::new("@acme/pkg", "1.0.0").file("index.js", "module.exports = 'v1';"),
    );
    reg.publish(
        &h,
        &Package::new("@acme/pkg", "1.1.0").file("index.js", "module.exports = 'v1.1';"),
    );
    let p = reg.packument("@acme/pkg").unwrap();
    assert_eq!(p["dist-tags"]["latest"], "1.1.0", "{p}");
    // a version is published once
    let again = json!({ "name": "@acme/pkg", "versions": { "1.0.0": { "name": "@acme/pkg", "version": "1.0.0" } }, "dist-tags": {}, "_attachments": { "pkg-1.0.0.tgz": { "data": "" } } });
    let (status, _) = http(
        &reg.url,
        "PUT",
        "/@acme%2fpkg",
        again.to_string().as_bytes(),
    );
    assert_eq!(status, 403);
    // bitx installs from it
    h.bit("install @acme/pkg@1.0.0");
    assert_eq!(
        h.read("node_modules/@acme/pkg/index.js"),
        "module.exports = 'v1';"
    );
}

#[test]
fn health_and_unknown_packages() {
    let h = Helper::new();
    let dir = h.remote("acme");
    let s = start_scope_server(&h, &dir, &[]);
    assert_eq!(
        http(&s.url, "GET", "/api/_health", b""),
        (200, "ok".to_string())
    );
    assert_eq!(http(&s.url, "GET", "/npm/left-pad", b"").0, 404);
    // with an uplink, what it doesn't hold redirects there
    let up = start_scope_server(&h, &dir, &["--uplink", "http://127.0.0.1:9/registry"]);
    let (status, _) = http(&up.url, "GET", "/npm/left-pad", b"");
    assert_eq!(status, 302);
}

#[test]
fn a_required_token_guards_every_request() {
    let h = Helper::new();
    let dir = h.remote("acme");
    let s = start_scope_server(&h, &dir, &["--require-token", "s3cret"]);
    assert_eq!(http(&s.url, "GET", "/api/_health", b"").0, 401);
    assert_eq!(http(&s.url, "GET", "/npm/left-pad", b"").0, 401);
    assert_eq!(
        http_as(&s.url, "GET", "/npm/left-pad", b"", Some("wrong")).0,
        401
    );
    assert_eq!(
        http_as(&s.url, "GET", "/api/_health", b"", Some("s3cret")),
        (200, "ok".to_string())
    );
    assert_eq!(
        http_as(&s.url, "GET", "/npm/left-pad", b"", Some("s3cret")).0,
        404
    );
}
