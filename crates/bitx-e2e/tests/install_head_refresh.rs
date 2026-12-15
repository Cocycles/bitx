//! `install` refreshes the workspace components' remote heads first, as legacy's pre-install `importCurrentObjects`
//! does - leanly: each component is asked for with the head its remote ref has (`fetchHeadIfLocalIsBehind`,
//! `returnNothingIfGivenVersionExists`), and a scope answers nothing for the ones that didn't move. It never stalls
//! the install (a remote that can't be reached is said once and skipped), and one scope that refuses doesn't keep the
//! others' heads from coming.

use crate::common;

use common::*;
use std::time::{Duration, Instant};

const R: &str = "remote-scope";
const R2: &str = "other-scope";

/// comp1 and comp2 tagged and exported to [`R`].
fn exported() -> Helper {
    let h = Helper::with_remote(R);
    h.write("comp1/index.js", "module.exports = () => 'comp1';");
    h.write("comp2/index.js", "module.exports = () => 'comp2';");
    h.bit("add comp1");
    h.bit("add comp2");
    h.bit("tag -m first");
    h.bit("export");
    h
}

/// The head refresh's fetch lines in a `--log` run: (ids asked, objects answered) per request.
fn fetches(out: &str, scope: &str) -> Vec<(usize, usize)> {
    out.lines()
        .filter(|l| {
            l.starts_with(&format!("fetch {scope} ")) || l.starts_with(&format!("fetch {scope}:"))
        })
        .filter_map(|l| {
            let tail = l.rsplit_once(": ")?.1;
            let (ids, objs) = tail.split_once(" ids → ")?;
            Some((
                ids.trim().parse().ok()?,
                objs.trim_end_matches(" objects").trim().parse().ok()?,
            ))
        })
        .collect()
}

/// Nothing moved on the remote: one request for both components, answered with nothing - no full import.
#[test]
fn a_no_op_install_fetches_no_objects() {
    let h = exported();
    let out = h.run("install --skip-compile --log").out;
    let f = fetches(&out, R);
    assert_eq!(f, vec![(2, 0)], "{out}");
    assert!(
        out.contains("head refresh: 2 components in 1 requests, 0 moved, 0 failed"),
        "{out}"
    );
}

/// A new version exported elsewhere: only that component comes back (its Component, head Version, files and
/// history), and its remote ref moves to it.
#[test]
fn only_the_moved_component_comes_back() {
    let h = exported();
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    let dir = b.bitmap()["comp1"]["rootDir"].as_str().unwrap().to_string();
    b.write(
        &format!("{dir}/index.js"),
        "module.exports = () => 'comp1 v2';",
    );
    b.bit("tag -m second");
    b.bit("export");
    let out = h.run("install --skip-compile --log").out;
    let f = fetches(&out, R);
    assert_eq!(f.len(), 1, "{out}");
    assert_eq!(f[0].0, 2, "{out}");
    assert!(f[0].1 > 0, "{out}");
    assert!(
        out.contains("head refresh: 2 components in 1 requests, 1 moved, 0 failed"),
        "{out}"
    );
    assert_eq!(
        h.status()["outdatedComponents"],
        json!([{ "id": format!("{R}/comp1"), "headVersion": "0.0.2", "latestVersion": "0.0.2" }])
    );
    // (and the next install asks again, for nothing)
    let out = h.run("install --skip-compile --log").out;
    assert_eq!(fetches(&out, R), vec![(2, 0)], "{out}");
}

/// A remote that can't be reached (a non-routable address: connecting never answers) doesn't stall the install: one
/// attempt, bounded by the connect timeout, said once.
#[test]
fn an_unreachable_remote_does_not_stall_install() {
    let h = exported();
    h.connect_url(R, "http://10.255.255.1:9");
    let t = Instant::now();
    let out = h
        .run_with(
            "install --skip-compile --log",
            &[("BITX_REMOTE_CONNECT_TIMEOUT", "2")],
        )
        .out;
    assert!(
        t.elapsed() < Duration::from_secs(30),
        "install took {:?}\n{out}",
        t.elapsed()
    );
    assert_eq!(
        out.matches("couldn't fetch the workspace's components from their remotes")
            .count(),
        1,
        "{out}"
    );
    assert!(
        out.contains("1 requests") && out.contains("unreachable"),
        "{out}"
    );
}

/// One scope denying access (a scope server requiring a token this workspace doesn't have): said, and the other
/// scope's heads still come.
#[test]
fn one_denied_scope_does_not_fail_the_refresh() {
    let h = exported();
    let dir2 = h.remote(R2);
    h.write("comp3/index.js", "module.exports = () => 'comp3';");
    h.bit(&format!("add comp3 --scope {R2}"));
    h.bit("tag -m third");
    h.bit("export");
    // another workspace moves comp1 on R
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    let dir = b.bitmap()["comp1"]["rootDir"].as_str().unwrap().to_string();
    b.write(
        &format!("{dir}/index.js"),
        "module.exports = () => 'comp1 v2';",
    );
    b.bit("tag -m second");
    b.bit("export");
    // R2 now behind a token
    let server = start_scope_server(&h, &dir2, &["--require-token", "s3cret"]);
    h.connect_url(R2, &server.url);
    h.keep(server);
    let out = h.run("install --skip-compile --log").out;
    assert!(
        out.contains("couldn't fetch the workspace's components from their remotes"),
        "{out}"
    );
    assert!(out.contains(R2), "{out}");
    assert_eq!(
        h.status()["outdatedComponents"],
        json!([{ "id": format!("{R}/comp1"), "headVersion": "0.0.2", "latestVersion": "0.0.2" }])
    );
}

/// One host that can't be connected to drops only its own requests: another remote's moved head still comes.
#[test]
fn an_unreachable_host_does_not_stop_the_other_remotes() {
    let h = exported();
    h.remote(R2);
    h.write("comp3/index.js", "module.exports = () => 'comp3';");
    h.bit(&format!("add comp3 --scope {R2}"));
    h.bit("tag -m third");
    h.bit("export");
    let b = h.another_workspace("ws2", R);
    b.bit(&format!("import {R}/comp1 -x"));
    let dir = b.bitmap()["comp1"]["rootDir"].as_str().unwrap().to_string();
    b.write(
        &format!("{dir}/index.js"),
        "module.exports = () => 'comp1 v2';",
    );
    b.bit("tag -m second");
    b.bit("export");
    // R2 blackholed
    h.connect_url(R2, "http://10.255.255.1:9");
    let t = Instant::now();
    let out = h
        .run_with(
            "install --skip-compile --log",
            &[("BITX_REMOTE_CONNECT_TIMEOUT", "2")],
        )
        .out;
    assert!(
        t.elapsed() < Duration::from_secs(30),
        "install took {:?}\n{out}",
        t.elapsed()
    );
    assert_eq!(
        out.matches("couldn't fetch the workspace's components from their remotes")
            .count(),
        1,
        "{out}"
    );
    assert!(out.contains("1 moved"), "{out}");
    assert_eq!(
        h.status()["outdatedComponents"],
        json!([{ "id": format!("{R}/comp1"), "headVersion": "0.0.2", "latestVersion": "0.0.2" }])
    );
}

/// A stand-in for bit.cloud's scope lookup (`getScope(id) { apis { url } }` on `/graphql`): each scope at the URL
/// `urls` gives it. Returns its URL.
fn lookup_server(urls: std::collections::HashMap<String, String>) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut c in l.incoming().flatten() {
            let urls = urls.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(c.try_clone().unwrap());
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let id = v["variables"]["id"].as_str().unwrap_or_default();
                let answer = match urls.get(id) {
                    Some(u) => json!({ "data": { "getScope": { "isLegacy": false, "apis": { "url": u } } } }),
                    None => json!({ "data": { "getScope": null } }),
                }
                .to_string();
                let _ = c.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}", answer.len()).as_bytes());
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

/// Scopes behind a lookup, each on a host of its own (as bit.cloud's are): one whose host is dead drops only its own
/// requests - the others, looked up after it failed, still come.
#[test]
fn a_dead_scope_host_does_not_drop_the_scopes_behind_the_lookup() {
    const ALPHA: &str = "org.alpha";
    const BETA: &str = "org.beta";
    const GAMMA: &str = "org.gamma";
    let h = Helper::new_with_scope(BETA);
    let dirs: Vec<std::path::PathBuf> = [ALPHA, BETA, GAMMA].iter().map(|s| h.remote(s)).collect();
    for (name, scope) in [("comp1", BETA), ("comp2", GAMMA), ("comp3", ALPHA)] {
        h.write(
            &format!("{name}/index.js"),
            &format!("module.exports = () => '{name}';"),
        );
        h.bit(&format!("add {name} --scope {scope}"));
    }
    h.bit("tag -m first");
    h.bit("export");
    // another workspace moves comp1 and comp2
    let b = h.another_workspace("ws2", BETA);
    b.bit(&format!("import {BETA}/comp1 {GAMMA}/comp2 -x"));
    for name in ["comp1", "comp2"] {
        let dir = b.bitmap()[name]["rootDir"].as_str().unwrap().to_string();
        b.write(
            &format!("{dir}/index.js"),
            &format!("module.exports = () => '{name} v2';"),
        );
    }
    b.bit("tag -m second");
    b.bit("export");
    // the workspace knows the scopes by bit.cloud's lookup only: beta and gamma served, alpha's host dead
    let beta = start_scope_server(&h, &dirs[1], &[]);
    let gamma = start_scope_server(&h, &dirs[2], &[]);
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = format!("http://127.0.0.1:{}", closed.local_addr().unwrap().port());
    drop(closed);
    let lookup = lookup_server(
        [
            (ALPHA.to_string(), dead),
            (BETA.to_string(), beta.url.clone()),
            (GAMMA.to_string(), gamma.url.clone()),
        ]
        .into_iter()
        .collect(),
    );
    h.keep(beta);
    h.keep(gamma);
    let p = h.path(".bit/scope.json");
    let mut v: Value = serde_json::from_str(&h.read(".bit/scope.json")).unwrap();
    for s in [ALPHA, BETA, GAMMA] {
        v["remotes"].as_object_mut().unwrap().remove(s);
    }
    std::fs::write(p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    let out = h
        .run_with(
            "install --skip-compile --log",
            &[("BIT_CONFIG_SYMPHONY_URL", &lookup)],
        )
        .out;
    assert_eq!(
        out.matches("couldn't fetch the workspace's components from their remotes")
            .count(),
        1,
        "{out}"
    );
    assert!(out.contains("2 moved"), "{out}");
    let mut outdated: Vec<String> = h.status()["outdatedComponents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    outdated.sort();
    assert_eq!(
        outdated,
        vec![format!("{BETA}/comp1"), format!("{GAMMA}/comp2")]
    );
}
