//! `bitx scope create`, and `bitx export` to a bit.cloud scope that doesn't exist: created only for an admin of its owner who says so
//! (`--create-scopes`, `BITX_CREATE_SCOPES=1`; a terminal asks, which these non-interactive runs can't - the
//! question's decisions are scope_create's unit tests), else a message naming who can create it - before anything is
//! sent. bit.cloud's GraphQL is a stand-in on 127.0.0.1 (BITX_BIT_CLOUD=off: nothing else is reachable), with a fake
//! token and a private HOME.

use crate::common;

use common::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex};

/// bit.cloud's central API: `getScope` (missing until created), `account { isAdmin }`, `createScope` (refused for a
/// non-admin, as the scope service does) and - on a newer bit.cloud (`provision`) - Hope's `provisionScope`, which an
/// older one rejects as a field its schema doesn't have. Every request is recorded; anything but GraphQL (the
/// exporter's upload, a scope's fetch) answers 500.
struct Cloud {
    url: String,
    /// (operation or path, variables)
    requests: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Cloud {
    /// an older bit.cloud, without provisionScope: bitx falls back to createScope
    fn start(admin: bool) -> Self {
        Self::start_with(admin, false)
    }

    fn start_with(admin: bool, provision: bool) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (rec, me) = (requests.clone(), url.clone());
        std::thread::spawn(move || {
            let created: Mutex<Vec<String>> = Mutex::new(Vec::new());
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let mut len = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some(v) = h.to_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let path = first
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                let mut out = stream;
                if path != "/graphql" {
                    rec.lock().unwrap().push((path, Value::Null));
                    let _ = write!(out, "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                    continue;
                }
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let q = body["query"].as_str().unwrap_or_default().trim_start();
                let op = q
                    .strip_prefix("query ")
                    .or_else(|| q.strip_prefix("mutation "))
                    .unwrap_or(q)
                    .split(|c: char| c == '(' || c.is_whitespace())
                    .next()
                    .unwrap_or_default()
                    .to_string();
                let vars = body["variables"].clone();
                rec.lock().unwrap().push((op.clone(), vars.clone()));
                let resp = match op.as_str() {
                    "GET_SCOPE" if created.lock().unwrap().iter().any(|s| *s == vars["id"]) => json!({ "data": { "getScope": { "isLegacy": false, "apis": { "url": me } } } }),
                    "GET_SCOPE" => json!({ "errors": [{ "message": "scope not found" }] }),
                    "accountAdmin" => json!({ "data": { "account": { "isAdmin": admin } } }),
                    "createScope" if admin => {
                        let input = &vars["input"];
                        created.lock().unwrap().push(format!("{}.{}", input["owner"].as_str().unwrap_or_default(), input["scope"].as_str().unwrap_or_default()));
                        json!({ "data": { "createScope": { "__typename": "ScopeDescriptor" } } })
                    }
                    "createScope" => json!({ "errors": [{ "message": "Only admin users are allowed to create scopes." }] }),
                    "provisionScope" if !provision => json!({ "errors": [{ "message": "Cannot query field \"provisionScope\" on type \"Mutation\"." }] }),
                    "provisionScope" if admin => {
                        let input = &vars["input"];
                        let scope = format!("{}.{}", input["owner"].as_str().unwrap_or_default(), input["name"].as_str().unwrap_or_default());
                        created.lock().unwrap().push(scope.clone());
                        json!({ "data": { "provisionScope": { "scopeId": scope } } })
                    }
                    "provisionScope" => json!({ "errors": [{ "message": "Only admin users are allowed to create scopes." }] }),
                    _ => json!({ "errors": [{ "message": format!("unexpected operation {op}") }] }),
                }
                .to_string();
                let _ = write!(out, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{resp}", resp.len());
            }
        });
        Cloud { url, requests }
    }

    fn ops(&self, name: &str) -> Vec<Value> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(o, _)| o == name)
            .map(|(_, v)| v.clone())
            .collect()
    }

    /// requests other than GraphQL: what an export sends (its objects) or fetches from a scope
    fn sent(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(o, v)| o.starts_with('/') && v.is_null())
            .map(|(o, _)| o.clone())
            .collect()
    }
}

/// A workspace whose new component goes to `acme.billing`, which no remote names: bit.cloud's
fn snapped() -> Helper {
    let h = Helper::new_with_scope("acme.billing");
    h.write("comp1/index.js", "module.exports = () => 'comp1';\n");
    h.bit("add comp1");
    h.bit("snap -m first");
    h
}

fn export(h: &Helper, cloud: &Cloud, args: &str, env: &[(&str, &str)]) -> Run {
    let mut all = vec![
        ("BITX_BIT_CLOUD", "off"),
        ("BIT_CONFIG_SYMPHONY_URL", cloud.url.as_str()),
        ("BIT_CONFIG_USER_TOKEN", "fake-token"),
    ];
    all.extend_from_slice(env);
    h.run_with(&format!("export {args}"), &all)
}

#[test]
fn a_non_admin_gets_who_can_create_it_and_nothing_is_sent() {
    let h = snapped();
    let cloud = Cloud::start(false);
    for args in ["", "--create-scopes"] {
        let r = export(&h, &cloud, args, &[]);
        assert!(!r.ok, "{}", r.out);
        assert!(r.out.contains("Scope acme.billing doesn't exist on bit.cloud, and only admins of acme can create it"), "{}", r.out);
        assert!(
            r.out.contains("bit.scope") && r.out.contains("defaultScope"),
            "{}",
            r.out
        );
    }
    assert!(cloud.ops("createScope").is_empty());
    assert!(cloud.sent().is_empty(), "sent: {:?}", cloud.sent());
    // still staged: the export can run again once the scope exists
    assert!(h.bit("status").contains("comp1"));
}

#[test]
fn an_admin_without_a_terminal_needs_create_scopes() {
    let h = snapped();
    let cloud = Cloud::start(true);
    let r = export(&h, &cloud, "", &[]);
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out
            .contains("Scope acme.billing doesn't exist on bit.cloud")
            && r.out.contains("--create-scopes"),
        "{}",
        r.out
    );
    assert!(cloud.ops("createScope").is_empty());
    assert!(cloud.sent().is_empty(), "sent: {:?}", cloud.sent());
}

#[test]
fn an_admin_with_create_scopes_gets_the_scope_created_before_the_export() {
    let h = snapped();
    let cloud = Cloud::start(true);
    // (the stand-in has no exporter: the export itself goes on and fails there, after the scope was created)
    let r = export(&h, &cloud, "--create-scopes", &[]);
    assert!(
        r.out.contains("created scope acme.billing on bit.cloud"),
        "{}",
        r.out
    );
    // an older bit.cloud: provisionScope first, then createScope
    assert_eq!(cloud.ops("provisionScope").len(), 1);
    let created = cloud.ops("createScope");
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(
        created[0]["input"],
        json!({ "scope": "billing", "owner": "acme", "visibility": false, "harmony": true })
    );
}

#[test]
fn ci_says_yes_through_the_environment() {
    let h = snapped();
    let cloud = Cloud::start(true);
    let r = export(&h, &cloud, "", &[("BITX_CREATE_SCOPES", "1")]);
    assert!(
        r.out.contains("created scope acme.billing on bit.cloud"),
        "{}",
        r.out
    );
    assert_eq!(cloud.ops("createScope").len(), 1);
    // the CI commands take the flag (and hand it to their export that way)
    for cmd in ["ci pr", "ci merge", "ci run"] {
        assert!(
            h.bit(&format!("{cmd} --help")).contains("--create-scopes"),
            "{cmd}"
        );
    }
}

#[test]
fn ci_denied_stops_before_sending_anything() {
    let h = snapped();
    let cloud = Cloud::start(false);
    let r = export(&h, &cloud, "", &[("BITX_CREATE_SCOPES", "1")]);
    assert!(
        !r.ok && r.out.contains("only admins of acme can create it"),
        "{}",
        r.out
    );
    assert!(cloud.ops("createScope").is_empty());
    assert!(cloud.sent().is_empty(), "sent: {:?}", cloud.sent());
}

fn scope_create(h: &Helper, cloud: &Cloud, args: &str) -> Run {
    h.run_with(
        &format!("scope create {args}"),
        &[
            ("BITX_BIT_CLOUD", "off"),
            ("BIT_CONFIG_SYMPHONY_URL", cloud.url.as_str()),
            ("BIT_CONFIG_USER_TOKEN", "fake-token"),
        ],
    )
}

#[test]
fn scope_create_creates_it_for_an_admin_then_finds_it_there() {
    let h = Helper::new();
    let cloud = Cloud::start(true);
    let r = scope_create(
        &h,
        &cloud,
        "acme.billing --description Invoices --display-name Billing",
    );
    assert!(
        r.ok && r.out.contains("created scope acme.billing"),
        "{}",
        r.out
    );
    assert!(r.out.contains("private"), "{}", r.out);
    let created = cloud.ops("createScope");
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(
        created[0]["input"],
        json!({ "scope": "billing", "owner": "acme", "visibility": false, "harmony": true, "description": "Invoices", "displayName": "Billing" })
    );
    // again: there already - exit 0, nothing created (CI can run it every time)
    let r = scope_create(&h, &cloud, "acme.billing");
    assert!(
        r.ok && r.out.contains("scope acme.billing already exists"),
        "{}",
        r.out
    );
    let r = scope_create(&h, &cloud, "acme.billing --json");
    assert!(r.ok, "{}", r.out);
    let v: Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap();
    assert_eq!(
        v,
        json!({ "scope": "acme.billing", "created": false, "alreadyExists": true })
    );
    assert_eq!(cloud.ops("createScope").len(), 1);
    // --public
    assert!(scope_create(&h, &cloud, "acme.docs --public").ok);
    assert_eq!(cloud.ops("createScope")[1]["input"]["visibility"], true);
}

#[test]
fn scope_create_refuses_a_non_admin_with_who_can() {
    let h = Helper::new();
    let cloud = Cloud::start(false);
    let r = scope_create(&h, &cloud, "acme.billing");
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out.contains(
            "Scope acme.billing doesn't exist on bit.cloud, and only admins of acme can create it"
        ),
        "{}",
        r.out
    );
    assert!(cloud.ops("createScope").is_empty());
}

#[test]
fn a_newer_bit_cloud_provisions_the_scope_from_the_exported_packages() {
    let h = snapped();
    let cloud = Cloud::start_with(true, true);
    let r = export(&h, &cloud, "--create-scopes", &[]);
    assert!(
        r.out.contains("created scope acme.billing on bit.cloud"),
        "{}",
        r.out
    );
    let provisioned = cloud.ops("provisionScope");
    assert_eq!(provisioned.len(), 1, "{provisioned:?}");
    assert_eq!(
        provisioned[0]["input"],
        json!({ "owner": "acme", "name": "billing", "private": true, "packages": [{ "packageName": "@acme/billing.comp1" }] })
    );
    assert!(cloud.ops("createScope").is_empty());
}

#[test]
fn scope_create_provisions_with_the_workspaces_packages_on_that_scope() {
    let h = Helper::new_with_scope("acme.docs");
    h.write("guide/index.js", "module.exports = 1;\n");
    h.write("guide/package.json", &json!({ "name": "@acme/docs.guide", "description": "Guides", "keywords": ["docs", "how-to"] }).to_string());
    h.bit("add guide");
    let cloud = Cloud::start_with(true, true);
    let r = scope_create(
        &h,
        &cloud,
        "acme.docs --description Handbooks --display-name Docs",
    );
    assert!(
        r.ok && r.out.contains("created scope acme.docs"),
        "{}",
        r.out
    );
    let p = cloud.ops("provisionScope");
    assert_eq!(
        p[0]["input"],
        json!({ "owner": "acme", "name": "docs", "private": true, "description": "Handbooks", "displayName": "Docs", "packages": [{ "packageName": "@acme/docs.guide", "description": "Guides", "keywords": ["docs", "how-to"] }] })
    );
    // another scope: none of the workspace's packages; --public
    assert!(scope_create(&h, &cloud, "acme.other --public").ok);
    assert_eq!(
        cloud.ops("provisionScope")[1]["input"],
        json!({ "owner": "acme", "name": "other", "private": false })
    );
    assert!(cloud.ops("createScope").is_empty());
    // a non-admin is refused by provisionScope too
    let denied = Cloud::start_with(false, true);
    let r = scope_create(&h, &denied, "acme.docs");
    assert!(
        !r.ok && r.out.contains("only admins of acme can create it"),
        "{}",
        r.out
    );
}
