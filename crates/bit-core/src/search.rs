//! `bitx search`'s remote half: bit.cloud's component search, as legacy's lister asks it (`Http.search`): the
//! `searchComponents` query, at most 20 results a query, filtered by owners when there are any.

use anyhow::Result;
use serde_json::{json, Value};

/// results bit.cloud returns for one query (legacy's limit)
pub const REMOTE_LIMIT: u32 = 20;

const SEARCH_COMPONENTS: &str = "query SearchComponents($query: ComponentSearchQuery) { searchComponents(query: $query) { results { componentDescriptor { id } } } }";

/// The owner of a scope name, as legacy's `parseScope`: `acme.billing` → `acme`; a scope without an owner is its
/// own (`billing` → `billing`).
pub fn scope_owner(scope: &str) -> String {
    scope
        .split_once('.')
        .map_or(scope, |(owner, _)| owner)
        .to_string()
}

/// Whether bit.cloud may be asked: always, but with `BITX_BIT_CLOUD=off` only a local stand-in of its API
/// (loopback, for tests).
pub fn bit_cloud_allowed() -> bool {
    if crate::remote::bit_cloud_off() {
        return crate::ripple::is_loopback(&crate::remote::GlobalConfig::load().symphony_url());
    }
    true
}

/// The ids of bit.cloud's components matching `query`, filtered by `owners` (any of them) when there are some.
pub fn remote(query: &str, owners: &[String]) -> Result<Vec<String>> {
    let data = crate::impact::symphony(
        SEARCH_COMPONENTS,
        json!({ "query": search_query(query, owners) }),
    )?;
    Ok(ids(&data))
}

fn search_query(query: &str, owners: &[String]) -> Value {
    let mut q = json!({ "queryString": query, "limit": REMOTE_LIMIT });
    if !owners.is_empty() {
        q["filters"] = json!({ "owners": { "list": owners, "operator": "or" } });
    }
    q
}

fn ids(data: &Value) -> Vec<String> {
    data["searchComponents"]["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["componentDescriptor"]["id"].as_str().map(String::from))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_of_scopes() {
        assert_eq!(scope_owner("acme.billing"), "acme");
        assert_eq!(scope_owner("billing"), "billing");
    }

    #[test]
    fn the_query_bit_cloud_gets() {
        assert_eq!(
            search_query("pay", &[]),
            json!({ "queryString": "pay", "limit": 20 })
        );
        let q = search_query("pay", &["acme".into(), "teambit".into()]);
        assert_eq!(
            q["filters"],
            json!({ "owners": { "list": ["acme", "teambit"], "operator": "or" } })
        );
    }

    #[test]
    fn ids_from_the_response() {
        let data = json!({ "searchComponents": { "results": [{ "componentDescriptor": { "id": "acme.billing/payments@1.0.0" } }, { "componentDescriptor": {} }] } });
        assert_eq!(ids(&data), vec!["acme.billing/payments@1.0.0".to_string()]);
        assert!(ids(&json!({})).is_empty());
    }
}
