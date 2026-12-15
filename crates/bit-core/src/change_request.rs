//! bit.cloud change requests of a lane, through bit.cloud's own GraphQL (dot-lanes/change-requests,
//! `change-requests.graphql.ts`): `listChangeRequests(filters: { source: [laneId] })` finds a lane's,
//! `createChangeRequest`, `editChangeRequest`, `closeChangeRequest` and `openChangeRequest` change them. The
//! requests go where Ripple CI's do ([`crate::ripple::Client`]: `<symphony>/graphql`, the user's token).
//!
//! bit.cloud has no mutation that marks a change request merged from outside: its `merge` mutation runs the merge
//! (and the release) on bit.cloud itself. A change request whose pull request merged in git is closed, with a note.
//!
//! `gitSource` (the pull request a change request mirrors) isn't in bit.cloud's schema yet: it's sent only with
//! `BITX_CR_GIT_SOURCE=1`, ready for when the server takes it.

use anyhow::{anyhow, Result};
use serde::Serialize;
use serde_json::{json, Value};

const FIELDS: &str = "id changeRequestId slug name description status source { laneId hash }";

fn list_query() -> String {
    format!("query listChangeRequests($filters: ChangeRequestsFilters, $limit: Int) {{ listChangeRequests(filters: $filters, limit: $limit) {{ {FIELDS} }} }}")
}
fn create_mutation() -> String {
    format!("mutation createChangeRequest($changeReq: CreateChangeRequest) {{ createChangeRequest(changeReq: $changeReq) {{ {FIELDS} }} }}")
}
fn edit_mutation() -> String {
    format!("mutation editChangeRequest($scopeId: String!, $changeRequestId: Int, $editCr: EditChangeRequest) {{ editChangeRequest(scopeId: $scopeId, changeRequestId: $changeRequestId, editCr: $editCr) {{ {FIELDS} }} }}")
}
fn status_mutation(op: &str) -> String {
    format!("mutation {op}($scopeId: String, $changeRequestId: Int) {{ {op}(scopeId: $scopeId, changeRequestId: $changeRequestId) {{ {FIELDS} }} }}")
}

/// A change request as bit.cloud returns it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeRequest {
    /// the per-scope number (`changeRequestId`) the mutations take
    pub number: u64,
    pub slug: String,
    pub name: String,
    pub description: String,
    /// OPEN, CLOSED, MERGED, RELEASED or ARCHIVED (OPEN when bit.cloud has none: older change requests)
    pub status: String,
    /// the source lane, `scope/name`
    pub lane: String,
    /// the source lane's object hash: bit.cloud binds a change request to it when it's created (`sourceLaneHash`,
    /// never updated), so a lane re-created under another hash leaves its change request on the archived one
    pub lane_hash: Option<String>,
}

impl ChangeRequest {
    fn from_value(v: &Value) -> Option<Self> {
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        Some(ChangeRequest {
            number: v["changeRequestId"].as_u64()?,
            slug: s("slug"),
            name: s("name"),
            description: s("description"),
            status: v["status"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("OPEN")
                .to_string(),
            lane: v["source"]["laneId"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            lane_hash: v["source"]["hash"]
                .as_str()
                .filter(|h| crate::hash::is_hash(h))
                .map(String::from),
        })
    }

    pub fn is_open(&self) -> bool {
        self.status == "OPEN"
    }

    /// Its scope (the mutations' `scopeId`): the source lane's.
    pub fn scope(&self) -> &str {
        self.lane
            .split_once('/')
            .map(|(s, _)| s)
            .unwrap_or(&self.lane)
    }

    /// Its bit.cloud page: `https://<domain>/<owner>/<scope>/~change-requests/<slug>`.
    pub fn url(&self, cloud_domain: &str) -> String {
        let scope = self.scope();
        let path = scope
            .split_once('.')
            .map(|(o, n)| format!("{o}/{n}"))
            .unwrap_or_else(|| scope.to_string());
        let slug = if self.slug.is_empty() {
            self.number.to_string()
        } else {
            self.slug.clone()
        };
        format!("https://{cloud_domain}/{path}/~change-requests/{slug}")
    }
}

/// The git pull request a change request mirrors (`gitSource`, sent with BITX_CR_GIT_SOURCE=1 only).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSource {
    pub provider: String,
    pub repo: Option<String>,
    pub pr_number: Option<u64>,
    pub pr_url: Option<String>,
    pub branch: String,
    pub base_branch: Option<String>,
}

/// Whether bit.cloud takes `gitSource` / `createdVia: "git"` (BITX_CR_GIT_SOURCE=1): off until the server has them.
pub fn git_source_enabled() -> bool {
    std::env::var("BITX_CR_GIT_SOURCE").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// `createChangeRequest`'s input: the lane, title and description, and the pull request when enabled.
pub fn create_input(
    lane: &str,
    name: &str,
    description: &str,
    git: Option<&GitSource>,
    send_git: bool,
) -> Value {
    let mut input = json!({ "sourceId": lane, "name": name, "description": description });
    if let (true, Some(g)) = (send_git, git) {
        input["createdVia"] = "git".into();
        input["gitSource"] = serde_json::to_value(g).unwrap_or(Value::Null);
    }
    input
}

/// The change request API of bit.cloud.
pub struct ChangeRequests {
    client: crate::ripple::Client,
}

impl ChangeRequests {
    /// From Bit's global config, as Ripple CI's client (`BITX_BIT_CLOUD=off` allows only a loopback API).
    pub fn new() -> Result<Self> {
        Ok(ChangeRequests {
            client: crate::ripple::Client::new()?,
        })
    }

    pub fn logged_in(&self) -> bool {
        self.client.logged_in()
    }

    pub fn cloud_domain(&self) -> &str {
        self.client.cloud_domain()
    }

    fn gql(&self, query: &str, variables: Value) -> Result<Value> {
        self.client
            .graphql("bit.cloud change request", query, variables)
    }

    fn one(data: &Value, op: &str) -> Result<ChangeRequest> {
        ChangeRequest::from_value(&data[op])
            .ok_or_else(|| anyhow!("bit.cloud's {op} returned no change request"))
    }

    /// The lane's change request: its open one, else its latest; None when it never had one.
    pub fn find_by_lane(&self, lane: &str) -> Result<Option<ChangeRequest>> {
        let data = self
            .gql(
                &list_query(),
                json!({ "filters": { "source": [lane] }, "limit": 50 }),
            )
            .map_err(|e| self.explain_denied(e, lane))?;
        let mut all: Vec<ChangeRequest> = data["listChangeRequests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(ChangeRequest::from_value)
            .filter(|c| c.lane.is_empty() || c.lane == lane)
            .collect();
        all.sort_by_key(|c| (c.is_open(), c.number));
        Ok(all.pop())
    }

    pub fn create(
        &self,
        lane: &str,
        name: &str,
        description: &str,
        git: Option<&GitSource>,
    ) -> Result<ChangeRequest> {
        let input = create_input(lane, name, description, git, git_source_enabled());
        match self.gql(&create_mutation(), json!({ "changeReq": input })) {
            Ok(data) => Self::one(&data, "createChangeRequest"),
            Err(e) => Err(self.explain_denied(e, lane)),
        }
    }

    /// An "access denied" answer, with bit.cloud's own reason (its createChangeRequestAccess query: the org's
    /// createChangeRequestPermission setting that applied, and why the user isn't allowed), or a note that bit.cloud
    /// didn't recognize the token as a user. Any other error as is.
    fn explain_denied(&self, e: anyhow::Error, lane: &str) -> anyhow::Error {
        if !e.to_string().to_lowercase().contains("access denied") {
            return e;
        }
        let scope = lane.split_once('/').map_or(lane, |(s, _)| s);
        let q = "query createChangeRequestAccess($scopeId: String!) { createChangeRequestAccess(scopeId: $scopeId) { allowed permission reason } }";
        let why = match self.gql(q, json!({ "scopeId": scope })) {
            Ok(d) => {
                let a = &d["createChangeRequestAccess"];
                match (a["allowed"].as_bool(), a["permission"].as_str(), a["reason"].as_str()) {
                    (Some(true), ..) => format!("bit.cloud says this user may create change requests on {scope}; the refusal came from another check"),
                    (_, Some(p), Some(r)) => format!("the {} org's change request permission is \"{p}\": {r}", scope.split('.').next().unwrap_or(scope)),
                    (_, Some(p), None) => format!("the org's change request permission is \"{p}\", and this user doesn't meet it"),
                    _ => "bit.cloud didn't recognize the token as a user (check that BIT_CLOUD_TOKEN - or the legacy BIT_CONFIG_USER_TOKEN - is a bit.cloud user token)".to_string(),
                }
            }
            Err(_) => return e,
        };
        anyhow!("{e}\n  {why}")
    }

    pub fn edit(&self, cr: &ChangeRequest, name: &str, description: &str) -> Result<ChangeRequest> {
        let vars = json!({ "scopeId": cr.scope(), "changeRequestId": cr.number, "editCr": { "name": name, "description": description } });
        Self::one(&self.gql(&edit_mutation(), vars)?, "editChangeRequest")
    }

    pub fn close(&self, cr: &ChangeRequest) -> Result<ChangeRequest> {
        Self::one(
            &self.gql(
                &status_mutation("closeChangeRequest"),
                json!({ "scopeId": cr.scope(), "changeRequestId": cr.number }),
            )?,
            "closeChangeRequest",
        )
    }

    pub fn reopen(&self, cr: &ChangeRequest) -> Result<ChangeRequest> {
        Self::one(
            &self.gql(
                &status_mutation("openChangeRequest"),
                json!({ "scopeId": cr.scope(), "changeRequestId": cr.number }),
            )?,
            "openChangeRequest",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_source_is_sent_only_when_enabled() {
        let g = GitSource {
            provider: "github".into(),
            repo: Some("acme/shop".into()),
            pr_number: Some(7),
            pr_url: Some("https://github.com/acme/shop/pull/7".into()),
            branch: "fix/cart".into(),
            base_branch: Some("main".into()),
        };
        let off = create_input("acme.shop/fix-cart", "Cart fix", "why", Some(&g), false);
        assert_eq!(
            off,
            json!({ "sourceId": "acme.shop/fix-cart", "name": "Cart fix", "description": "why" })
        );
        let on = create_input("acme.shop/fix-cart", "Cart fix", "why", Some(&g), true);
        assert_eq!(on["createdVia"], "git");
        assert_eq!(
            on["gitSource"],
            json!({ "provider": "github", "repo": "acme/shop", "prNumber": 7, "prUrl": "https://github.com/acme/shop/pull/7", "branch": "fix/cart", "baseBranch": "main" })
        );
    }

    #[test]
    fn change_request_fields_and_url() {
        let cr = ChangeRequest::from_value(&json!({ "changeRequestId": 3, "slug": "3", "name": "n", "status": null, "source": { "laneId": "acme.shop/fix-cart" } })).unwrap();
        assert!(cr.is_open());
        assert_eq!(cr.scope(), "acme.shop");
        assert_eq!(
            cr.url("bit.cloud"),
            "https://bit.cloud/acme/shop/~change-requests/3"
        );
        assert_eq!(cr.lane_hash, None);
        let h = "a".repeat(40);
        let bound = ChangeRequest::from_value(&json!({ "changeRequestId": 4, "source": { "laneId": "acme.shop/fix-cart", "hash": h } })).unwrap();
        assert_eq!(bound.lane_hash.as_deref(), Some(h.as_str()));
        assert_eq!(
            ChangeRequest::from_value(&json!({ "name": "no number" })),
            None
        );
    }
}
