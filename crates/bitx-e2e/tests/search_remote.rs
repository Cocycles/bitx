//! `bitx search` against bit.cloud as well as the workspace (legacy lister's search): each query asked of bit.cloud's
//! `searchComponents`, filtered by the owner of the workspace's defaultScope, by `--owners`, or not at all with
//! `--skip-auto-owner`; the results unioned. bit.cloud is a stand-in here (`symphony_url`, on loopback): it answers
//! from a fixed list and records what it was asked.

use crate::common;

use common::*;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// bit.cloud's components, as the stand-in knows them
const CLOUD: [&str; 3] = [
    "acme.billing/payments",
    "acme.billing/payment-form",
    "teambit.payments/stripe",
];

/// A stand-in for bit.cloud's API: `searchComponents` answered with the ids in CLOUD containing the query (and owned
/// by one of its owners filter's, when there is one); a query of "boom" gets a GraphQL error. Every request body is
/// kept.
fn cloud() -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut buf = vec![0; len];
            let _ = reader.read_exact(&mut buf);
            let req: Value = serde_json::from_slice(&buf).unwrap_or(Value::Null);
            log.lock().unwrap().push(req.clone());
            let q = &req["variables"]["query"];
            let text = q["queryString"].as_str().unwrap_or_default().to_lowercase();
            let owners: Vec<String> = q["filters"]["owners"]["list"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|o| o.as_str().map(String::from))
                .collect();
            let body = if text == "boom" {
                json!({ "errors": [{ "message": "search is down" }] })
            } else {
                let results: Vec<Value> = CLOUD
                    .iter()
                    .filter(|id| id.contains(&text))
                    .filter(|id| {
                        owners.is_empty() || owners.iter().any(|o| id.starts_with(&format!("{o}.")))
                    })
                    .map(|id| json!({ "componentDescriptor": { "id": id } }))
                    .collect();
                json!({ "data": { "searchComponents": { "results": results } } })
            }
            .to_string();
            let mut s = stream;
            let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
        }
    });
    (url, seen)
}

/// A workspace whose defaultScope is `acme.billing`, with a `payments` component, pointed at the stand-in.
fn workspace() -> (Helper, Arc<Mutex<Vec<Value>>>) {
    let h = Helper::new_with_scope("acme.billing");
    h.write("payments/index.js", "module.exports = () => 'pay';");
    h.bit("add payments");
    let (api, seen) = cloud();
    h.bit(&format!("config set symphony_url {api}"));
    (h, seen)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(String::from))
        .collect()
}

#[test]
fn searches_the_workspace_and_bit_cloud_filtered_by_the_default_scopes_owner() {
    let (h, seen) = workspace();
    let out = h.bit("search pay");
    assert!(
        out.contains("remote search filtered by owners: acme"),
        "{out}"
    );
    assert!(
        out.contains("Local (1)") && out.contains("Remote (2)"),
        "{out}"
    );
    assert!(
        out.contains("acme.billing/payment-form") && !out.contains("teambit.payments/stripe"),
        "{out}"
    );
    let q = seen.lock().unwrap()[0]["variables"]["query"].clone();
    assert_eq!(q["queryString"], "pay", "{q}");
    assert_eq!(q["limit"], 20, "{q}");
    assert_eq!(
        q["filters"],
        json!({ "owners": { "list": ["acme"], "operator": "or" } }),
        "{q}"
    );
    let j = h.json("search pay");
    assert_eq!(
        strings(&j["remote"]),
        vec!["acme.billing/payment-form", "acme.billing/payments"],
        "{j}"
    );
    assert_eq!(j["local"].as_array().unwrap().len(), 1, "{j}");
    assert_eq!(j["ownersUsed"], json!(["acme"]), "{j}");
    assert_eq!(j["remoteAvailable"], true, "{j}");
    assert_eq!(
        j["perQuery"][0],
        json!({ "query": "pay", "remoteCount": 2, "localCount": 1 }),
        "{j}"
    );
}

#[test]
fn owners_given_or_none() {
    let (h, seen) = workspace();
    let j = h.json("search pay --owners acme,teambit --remote-only");
    assert_eq!(strings(&j["remote"]).len(), 3, "{j}");
    assert_eq!(j["local"], json!([]), "{j}");
    assert_eq!(
        seen.lock().unwrap()[0]["variables"]["query"]["filters"]["owners"]["list"],
        json!(["acme", "teambit"])
    );
    let j = h.json("search stripe --skip-auto-owner --remote-only");
    assert_eq!(
        strings(&j["remote"]),
        vec!["teambit.payments/stripe"],
        "{j}"
    );
    assert!(j.get("ownersUsed").is_none(), "{j}");
    assert!(seen.lock().unwrap()[1]["variables"]["query"]
        .get("filters")
        .is_none());
}

#[test]
fn several_queries_are_unioned() {
    let (h, _) = workspace();
    let j = h.json("search payment pay --skip-auto-owner");
    assert_eq!(strings(&j["remote"]).len(), 3, "{j}");
    assert_eq!(j["perQuery"].as_array().unwrap().len(), 2, "{j}");
}

#[test]
fn a_failing_query_is_reported_and_the_others_still_answer() {
    let (h, _) = workspace();
    let out = h.bit("search boom pay");
    assert!(
        out.contains("Failed queries:") && out.contains("\"boom\": bit.cloud: search is down"),
        "{out}"
    );
    assert!(out.contains("Remote (2)"), "{out}");
    let j = h.json("search boom");
    assert_eq!(
        j["perQuery"][0]["error"], "bit.cloud: search is down",
        "{j}"
    );
}

#[test]
fn with_bit_cloud_off_only_the_workspace_is_searched() {
    let h = Helper::new_with_scope("acme.billing");
    h.write("payments/index.js", "module.exports = () => 'pay';");
    h.bit("add payments");
    let r = h.run_with("search pay", &[("BITX_BIT_CLOUD", "off")]);
    assert!(
        r.ok && r.out.contains("Local (1)") && r.out.contains("remote search unavailable"),
        "{}",
        r.out
    );
    let r = h.run_with("search pay --json", &[("BITX_BIT_CLOUD", "off")]);
    let j: Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap();
    assert_eq!(j["remoteAvailable"], false, "{j}");
}

#[test]
fn local_only_and_remote_only_together_fail() {
    let (h, _) = workspace();
    assert!(h
        .fails("search pay --local-only --remote-only")
        .contains("cannot be used together"));
}
