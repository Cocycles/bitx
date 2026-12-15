//! The bit.cloud side of the UI: the logged-in user, scope styles, the login link. Answers are cached for a
//! minute (the UI asks on every page), and a network failure is "not logged in", as in Bit.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const TTL: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Cloud {
    user: Mutex<Option<(Instant, Value)>>,
    scopes: Mutex<HashMap<String, (Instant, Value)>>,
}

impl Cloud {
    /// `{ displayName, username, profileImage }`, or null when not logged in (or offline)
    pub fn current_user(&self) -> Value {
        if let Some((at, v)) = self.user.lock().unwrap().as_ref() {
            if at.elapsed() < TTL {
                return v.clone();
            }
        }
        let has_token = crate::remote::GlobalConfig::load().token().is_some();
        let v = if !has_token {
            Value::Null
        } else {
            crate::impact::symphony("query GET_ME { me { id username image displayName } }", json!({}))
                .ok()
                .map(|d| d["me"].clone())
                .filter(|me| me.is_object())
                .map(|me| json!({ "displayName": me["displayName"], "username": me["username"], "profileImage": me["image"] }))
                .unwrap_or(Value::Null)
        };
        *self.user.lock().unwrap() = Some((Instant::now(), v.clone()));
        v
    }

    /// bit.cloud scopes' styles: `[{ id, icon, backgroundIconColor, stripColor, displayName }]`
    pub fn scopes(&self, ids: &[String]) -> Value {
        let key = ids.join(",");
        if let Some((at, v)) = self.scopes.lock().unwrap().get(&key) {
            if at.elapsed() < TTL {
                return v.clone();
            }
        }
        let valid: Vec<&String> = ids
            .iter()
            .filter(|i| i.contains('.') && !i.contains('/'))
            .collect();
        let v = if valid.is_empty() {
            json!([])
        } else {
            crate::impact::symphony("query GET_SCOPES($ids: [String]!) { getScopes(ids: $ids) { id scopeStyle { icon backgroundIconColor stripColor } } }", json!({ "ids": valid }))
                .ok()
                .and_then(|d| d["getScopes"].as_array().cloned())
                .map(|list| {
                    Value::Array(
                        list.iter()
                            .map(|s| json!({ "id": s["id"], "icon": s["scopeStyle"]["icon"], "backgroundIconColor": s["scopeStyle"]["backgroundIconColor"], "stripColor": s["scopeStyle"]["stripColor"], "displayName": null }))
                            .collect(),
                    )
                })
                .unwrap_or(json!([]))
        };
        self.scopes
            .lock()
            .unwrap()
            .insert(key, (Instant::now(), v.clone()));
        v
    }

    /// bit.cloud's login page, returning to bitx's login listener (port 8888, as `bitx login` uses)
    pub fn login_url(&self) -> String {
        let cfg = crate::remote::GlobalConfig::load();
        let domain = cfg
            .get("cloud_domain_login")
            .unwrap_or_else(|| cfg.cloud_domain());
        let host = std::process::Command::new("hostname")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let enc = |s: &str| {
            s.bytes()
                .map(|b| {
                    if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                        (b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect::<String>()
        };
        format!("https://{domain}/bit-login?port=8888&clientId={}&responseType=token&deviceName={}&os={}", uuid::Uuid::new_v4(), enc(&host), node_os())
    }
}

/// process.platform's name for this OS
fn node_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}
