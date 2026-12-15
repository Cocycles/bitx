//! `bitx scope update`: a bit.cloud scope's display name, description and visibility, through the scope service's
//! `editScope` (the website's scope settings page), sent with the scope's other settings as they are. bit.cloud's
//! GraphQL is a stand-in on 127.0.0.1 (BITX_BIT_CLOUD=off: nothing else is reachable), with a fake token and a
//! private HOME.

use crate::common;

use common::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex};

/// bit.cloud's central API: `getScope` (acme.billing, private, "Billing" / "Invoices"; anything else: access denied,
/// as the scope service answers a scope one can't see) and `editScope` (refused for a non-admin with the scope
/// service's "access denied"; else it takes what's given, as the scope service does). Every request is recorded.
struct Cloud {
    url: String,
    /// (operation, variables)
    requests: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Cloud {
    fn start(admin: bool) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let rec = requests.clone();
        std::thread::spawn(move || {
            let mut scope =
                json!({ "displayName": "Billing", "description": "Invoices", "visibility": false });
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
                let mut out = stream;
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
                    "scopeSettings" if vars["id"] == "acme.billing" => {
                        json!({ "data": { "getScope": scope } })
                    }
                    "scopeSettings" => json!({ "errors": [{ "message": "access denied" }] }),
                    "editScope" if admin && vars["input"]["id"] == "acme.billing" => {
                        for (k, v) in vars["input"].as_object().unwrap() {
                            if k != "id" {
                                scope[k] = v.clone();
                            }
                        }
                        json!({ "data": { "editScope": scope } })
                    }
                    "editScope" => json!({ "errors": [{ "message": "access denied" }] }),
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
}

fn scope_update(h: &Helper, cloud: &Cloud, args: &str) -> Run {
    h.run_with(
        &format!("scope update {args}"),
        &[
            ("BITX_BIT_CLOUD", "off"),
            ("BIT_CONFIG_SYMPHONY_URL", cloud.url.as_str()),
            ("BIT_CONFIG_USER_TOKEN", "fake-token"),
        ],
    )
}

#[test]
fn scope_update_changes_one_setting_and_sends_the_rest_as_they_are() {
    let h = Helper::new();
    let cloud = Cloud::start(true);
    let r = scope_update(&h, &cloud, "acme.billing --description Payments");
    assert!(
        r.ok && r.out.contains("updated scope acme.billing"),
        "{}",
        r.out
    );
    assert!(
        r.out.contains("description: \"Invoices\" → \"Payments\""),
        "{}",
        r.out
    );
    let edits = cloud.ops("editScope");
    assert_eq!(edits.len(), 1, "{edits:?}");
    // as the settings page sends it: bit.cloud keeps a display name only along with a visibility
    assert_eq!(
        edits[0]["input"],
        json!({ "id": "acme.billing", "displayName": "Billing", "description": "Payments", "visibility": false })
    );

    // all three, as JSON
    let r = scope_update(
        &h,
        &cloud,
        "acme.billing --display-name Pay --description \"\" --visibility public --json",
    );
    assert!(r.ok, "{}", r.out);
    let v: Value = serde_json::from_str(&r.out[r.out.find('{').unwrap()..]).unwrap();
    assert_eq!(
        v,
        json!({
            "scope": "acme.billing",
            "changed": true,
            "before": { "displayName": "Billing", "description": "Payments", "visibility": "private" },
            "after": { "displayName": "Pay", "description": "", "visibility": "public" },
        })
    );
    assert_eq!(
        cloud.ops("editScope")[1]["input"],
        json!({ "id": "acme.billing", "displayName": "Pay", "description": "", "visibility": true })
    );

    // settings it has already: nothing sent, exit 0
    let r = scope_update(&h, &cloud, "acme.billing --visibility public");
    assert!(
        r.ok && r
            .out
            .contains("scope acme.billing already has those settings"),
        "{}",
        r.out
    );
    assert_eq!(cloud.ops("editScope").len(), 2);
}

#[test]
fn scope_update_refuses_a_non_admin_clearly() {
    let h = Helper::new();
    let cloud = Cloud::start(false);
    let r = scope_update(&h, &cloud, "acme.billing --visibility public");
    assert!(!r.ok, "{}", r.out);
    assert!(
        r.out
            .contains("only admins of scope acme.billing can change its settings"),
        "{}",
        r.out
    );
    // a scope one can't see
    let r = scope_update(&h, &cloud, "acme.other --visibility public");
    assert!(
        !r.ok
            && r.out.contains(
                "scope acme.other was not found on bit.cloud, or you don't have access to it"
            ),
        "{}",
        r.out
    );
    assert_eq!(cloud.ops("editScope").len(), 1);
}

#[test]
fn scope_update_needs_something_to_change_and_a_valid_visibility() {
    let h = Helper::new();
    let cloud = Cloud::start(true);
    let r = scope_update(&h, &cloud, "acme.billing");
    assert!(
        !r.ok
            && r.out
                .contains("nothing to change: pass --display-name, --description or --visibility"),
        "{}",
        r.out
    );
    let r = scope_update(&h, &cloud, "acme.billing --visibility internal");
    assert!(
        !r.ok && r.out.contains("public") && r.out.contains("private"),
        "{}",
        r.out
    );
    let r = scope_update(&h, &cloud, "billing --visibility public");
    assert!(!r.ok && r.out.contains("<owner>.<name>"), "{}", r.out);
    assert!(cloud.requests.lock().unwrap().is_empty());
    // not logged in
    let r = h.run_with(
        "scope update acme.billing --visibility public",
        &[
            ("BITX_BIT_CLOUD", "off"),
            ("BIT_CONFIG_SYMPHONY_URL", cloud.url.as_str()),
        ],
    );
    assert!(!r.ok && r.out.contains("not logged in"), "{}", r.out);
    let help = h.bit("scope update --help");
    for flag in ["--display-name", "--description", "--visibility", "--json"] {
        assert!(help.contains(flag), "{help}");
    }
    assert!(h.bit("scope --help").contains("update"));
}
