//! `bitx scope serve`: a bare scope over HTTP, speaking what legacy's scope server (`bit start` in a scope:
//! scopes/scope/scope/routes, the express `/api` namespace and the scope's GraphQL) answers, so bitx and legacy
//! Bit export to it and import from it as from any self-hosted scope (`bitx remote add http://…`). Plus an npm
//! registry for the scope's components (`npm`, under `/npm`).
//!
//! Routes:
//! - `GET /api/_health`: `ok`
//! - `POST /api/scope/fetch`: `{ids, fetchOptions}` → a tar of the objects (`.BIT.START` / `.BIT.END` framing), as a
//!   `file://` remote answers (`file_remote::fetch`)
//! - `POST /api/scope/put`: an export's objects (a tar of `<hash>` entries; `push-options: {"clientId"}`), kept
//!   pending under `pending-objects/<clientId>` until the export's actions
//! - `POST /api/scope/action`: `ExportValidate`, `ExportPersist` (merged like an export to a scope directory:
//!   `export::persist_pending`), `RemovePendingDir`
//! - `POST /api/scope/delete`: `{ids, force, lanes}` (components or lanes removed from the scope)
//! - `POST /graphql`: the queries Bit's clients send a scope - `scope { name components hasObjects }` and
//!   `lanes { list }`
//!
//! No authentication by default: it binds to 127.0.0.1 and is meant for a local machine, CI or a trusted network.
//! Anyone who reaches it can read every object of the scope and export to it. With a required token
//! (`--require-token`), every request must carry `Authorization: Bearer <token>`, as bit.cloud's registry asks of
//! a private scope's packages (what bitx's e2e cases use it for: a stand-in for that registry).

pub mod npm;

use crate::platform::Canonical;
use crate::program::BIT;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::models::ComponentId;
use crate::repo::Repository;
use crate::ui::gql::{self, Args, Obj, Out};
use crate::ui::server::{Request, Response};

/// What `bitx scope serve` serves.
pub struct ServeOptions {
    pub dir: PathBuf,
    pub host: String,
    /// 0: a free port the system picks
    pub port: u16,
    /// the npm registry accepts `npm publish`
    pub allow_publish: bool,
    /// the npm registry redirects the packages it doesn't hold here
    pub uplink: Option<String>,
    /// every request must carry `Authorization: Bearer <token>` (401 otherwise)
    pub require_token: Option<String>,
}

pub struct ScopeServer {
    pub name: String,
    pub dir: PathBuf,
    /// the server's own URL (`http://host:port`), for the npm registry's tarball links
    pub url: String,
    npm: npm::NpmApi,
    require_token: Option<String>,
}

/// Bind and serve until the process ends. `ready` is called with the server once it listens (the CLI prints the
/// URL; a test harness reads it).
pub fn serve(opts: &ServeOptions, ready: impl FnOnce(&ScopeServer)) -> Result<()> {
    let dir = opts
        .dir
        .canonical()
        .with_context(|| format!("{} doesn't exist", opts.dir.display()))?;
    let repo = Repository::open(&dir)?;
    let name = repo
        .scope_json()?
        .and_then(|sj| sj["name"].as_str().map(String::from))
        .filter(|n| !n.is_empty())
        .ok_or_else(|| anyhow!("{} is not a bare scope (no scope name in its scope.json): create one with `{BIT} init --bare <name>`", dir.display()))?;
    if dir.join(".bitmap").exists() || dir.join("workspace.jsonc").exists() {
        bail!("{} is a workspace: `{BIT} scope serve` serves a bare scope directory (`{BIT} init --bare <name>`)", dir.display());
    }
    let listener = std::net::TcpListener::bind((opts.host.as_str(), opts.port))
        .with_context(|| format!("listening on {}:{}", opts.host, opts.port))?;
    let addr = listener.local_addr()?;
    let host = if addr.ip().is_ipv6() {
        format!("[{}]", addr.ip())
    } else {
        addr.ip().to_string()
    };
    let url = format!("http://{host}:{}", addr.port());
    let server = Arc::new(ScopeServer {
        npm: npm::NpmApi::new(&name, &dir, opts.allow_publish, opts.uplink.clone()),
        name,
        dir,
        url,
        require_token: opts.require_token.clone(),
    });
    ready(&server);
    crate::ui::server::serve(listener, server)
}

impl crate::ui::server::App for ScopeServer {
    fn http(&self, req: &Request) -> Response {
        let started = std::time::Instant::now();
        let res = self.route(req);
        crate::progress::log(&format!(
            "scope serve: {} {} → {} ({:?})",
            req.method,
            req.path,
            res.status,
            started.elapsed()
        ));
        res
    }

    fn websocket(&self, _path: &str, _socket: tungstenite::WebSocket<std::net::TcpStream>) {}
}

impl ScopeServer {
    fn route(&self, req: &Request) -> Response {
        if let Some(token) = &self.require_token {
            if req.header("authorization") != Some(format!("Bearer {token}").as_str()) {
                return Response::new(
                    401,
                    "application/json; charset=utf-8",
                    r#"{"error":"authentication required: send Authorization: Bearer <token>"}"#,
                );
            }
        }
        if let Some(rest) = req
            .path
            .strip_prefix("/npm")
            .filter(|r| r.is_empty() || r.starts_with('/'))
        {
            // tarball links on the address the client reached (a server on 0.0.0.0 is reached by another name)
            let base = match req
                .header("host")
                .filter(|h| !h.is_empty() && !h.contains(['/', ' ']))
            {
                Some(host) => format!("http://{host}/npm"),
                None => format!("{}/npm", self.url),
            };
            return self.npm.handle(req, rest, &base);
        }
        let result = match (req.method.as_str(), req.path.as_str()) {
            ("GET" | "HEAD", "/api/_health") => {
                Ok(Response::new(200, "text/plain; charset=utf-8", "ok"))
            }
            ("GET" | "HEAD", "/") => Ok(Response::new(
                200,
                "text/plain; charset=utf-8",
                format!(
                    "bitx scope server for {}\nnpm registry: {}/npm\n",
                    self.name, self.url
                ),
            )),
            ("POST", "/api/scope/fetch") => self.fetch(req),
            ("POST", "/api/scope/put") => self.put(req),
            ("POST", "/api/scope/action") => self.action(req),
            ("POST", "/api/scope/delete") => self.delete(req),
            ("POST", "/graphql" | "/api/graphql") => self.graphql(req),
            _ => Ok(Response::not_found()),
        };
        result.unwrap_or_else(|e| scope_error(&e))
    }

    /// The objects asked for, as a tar stream with legacy's start/end entries (ObjectList.fromObjectStreamToTar).
    fn fetch(&self, req: &Request) -> Result<Response> {
        let body: Value =
            serde_json::from_slice(&req.body).context("the fetch request isn't JSON")?;
        let ids: Vec<String> = body["ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| i.as_str().map(String::from))
            .collect();
        let objects =
            crate::file_remote::fetch(&self.dir, &self.name, &ids, &body["fetchOptions"])?;
        let mut tar = tar::Builder::new(Vec::new());
        let mut entry = |name: &str, bytes: &[u8]| -> Result<()> {
            let mut header = tar::Header::new_ustar();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, bytes)?;
            Ok(())
        };
        entry(
            ".BIT.START",
            json!({ "schema": "1.0.0", "scopeName": self.name })
                .to_string()
                .as_bytes(),
        )?;
        for o in &objects {
            entry(&o.hash, &o.compressed)?;
        }
        entry(
            ".BIT.END",
            json!({ "numOfFiles": objects.len(), "scopeName": self.name })
                .to_string()
                .as_bytes(),
        )?;
        Ok(Response::new(200, "application/x-tar", tar.into_inner()?))
    }

    /// An export's objects, kept pending under its client id until ExportPersist (or RemovePendingDir).
    fn put(&self, req: &Request) -> Result<Response> {
        let Some(options) = req.header("push-options") else {
            return Ok(Response::new(
                400,
                "text/plain",
                "http is missing the push-options header",
            ));
        };
        let Ok(options) = serde_json::from_str::<Value>(options) else {
            return Ok(Response::new(
                400,
                "text/plain",
                "the push-options header is not a valid JSON",
            ));
        };
        let client_id = client_id(&options)?;
        let pending = self.pending_dir(&client_id);
        let repo = {
            std::fs::create_dir_all(pending.join("objects"))?;
            Repository::open(&pending)?
        };
        // a sign's push (`bitx sign --push`): its Versions may replace the scope's copies with their build data
        if options["sign"] == true {
            std::fs::write(pending.join(crate::export::SIGN_MARKER), "")?;
        }
        let mut ids = Vec::new();
        let mut archive = tar::Archive::new(&req.body[..]);
        for entry in archive.entries().context("reading the export's objects")? {
            let mut entry = entry?;
            let name = entry.path()?.to_string_lossy().to_string();
            let hash = name.rsplit('/').next().unwrap_or(&name).to_string();
            if !crate::hash::is_hash(&hash) {
                continue;
            }
            let mut bytes = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut bytes)?;
            repo.write_compressed(&hash, &bytes)?;
            ids.push(hash);
        }
        Ok(Response::json(&json!(ids)))
    }

    fn action(&self, req: &Request) -> Result<Response> {
        let body: Value =
            serde_json::from_slice(&req.body).context("the action request isn't JSON")?;
        let options = &body["options"];
        let result = match body["name"].as_str().unwrap_or_default() {
            "ExportValidate" => {
                crate::export::validate_pending(&self.pending_dir(&client_id(options)?))?;
                json!({})
            }
            "ExportPersist" => {
                let pending = self.pending_dir(&client_id(options)?);
                let ids = crate::export::persist_pending(&self.dir, &pending)?;
                let _ = std::fs::remove_dir_all(&pending);
                json!(ids)
            }
            "RemovePendingDir" => {
                let _ = std::fs::remove_dir_all(self.pending_dir(&client_id(options)?));
                json!({})
            }
            other => bail!("the action \"{other}\" is not supported by this scope server"),
        };
        Ok(Response::json(&result))
    }

    /// legacy's `scope.delete({ids, force, lanes})`: lanes (`lanes: true`, ids as `scope/name`) or components removed.
    fn delete(&self, req: &Request) -> Result<Response> {
        let body: Value =
            serde_json::from_slice(&req.body).context("the delete request isn't JSON")?;
        let ids: Vec<&str> = body["ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| i.as_str())
            .collect();
        let force = body["force"] == true;
        if body["lanes"] == true {
            let mut removed = Vec::new();
            for id in &ids {
                let (scope, name) = id.split_once('/').unwrap_or((self.name.as_str(), id));
                crate::file_remote::delete_lane(
                    &self.dir,
                    &crate::heads::LaneId {
                        scope: scope.to_string(),
                        name: name.to_string(),
                    },
                    force,
                )?;
                removed.push(id.to_string());
            }
            return Ok(Response::json(
                &json!({ "removedComponentIds": [], "missingComponents": [], "dependentBits": {}, "removedFromLane": [], "removedLanes": removed }),
            ));
        }
        let comps: Vec<ComponentId> = ids
            .iter()
            .map(|i| self.component_id(i.rsplit_once('@').map_or(*i, |(i, _)| i)))
            .collect();
        let out = crate::file_remote::delete_components(&self.dir, &comps, force)?;
        let dependents: serde_json::Map<String, Value> = out
            .dependents
            .iter()
            .map(|(id, users)| {
                (
                    id.to_string(),
                    json!(users.iter().map(|u| u.to_string()).collect::<Vec<_>>()),
                )
            })
            .collect();
        Ok(Response::json(&json!({
            "removedComponentIds": out.removed.iter().map(|i| i.to_string()).collect::<Vec<_>>(),
            "missingComponents": out.missing.iter().map(|i| i.to_string()).collect::<Vec<_>>(),
            "dependentBits": dependents,
            "removedFromLane": [],
            "removedLanes": [],
        })))
    }

    fn graphql(&self, req: &Request) -> Result<Response> {
        let body: Value =
            serde_json::from_slice(&req.body).context("the GraphQL request isn't JSON")?;
        let one = |q: &Value| -> Value {
            let src = q["query"].as_str().unwrap_or_default();
            let doc = match gql::parse(src) {
                Ok(d) => d,
                Err(e) => return json!({ "errors": [{ "message": format!("{e:#}") }] }),
            };
            let op = match gql::operation(&doc, q["operationName"].as_str()) {
                Ok(o) => o,
                Err(e) => return json!({ "errors": [{ "message": format!("{e:#}") }] }),
            };
            // the schema's `hasObjects(hashes: [String]!)`: a nullable list variable can't go there (as a Bit
            // scope's GraphQL server rejects it)
            if let Some(t) = src
                .split("$hashes")
                .nth(1)
                .and_then(|r| r.trim_start().strip_prefix(':'))
                .map(|r| {
                    r.trim_start()
                        .split(|c: char| c == ')' || c == ',' || c == '=' || c.is_whitespace())
                        .next()
                        .unwrap_or_default()
                        .to_string()
                })
            {
                if src.contains("hasObjects") && !t.ends_with('!') {
                    return json!({ "errors": [{ "message": format!("Variable \"$hashes\" of type \"{t}\" used in position expecting type \"[String]!\".") }] });
                }
            }
            let vars = q["variables"].as_object().cloned().unwrap_or_default();
            gql::execute(&op, &vars, &Root { server: self }).to_json()
        };
        Ok(Response::json(&match &body {
            Value::Array(batch) => Value::Array(batch.iter().map(one).collect()),
            q => one(q),
        }))
    }

    fn pending_dir(&self, client_id: &str) -> PathBuf {
        self.dir.join("pending-objects").join(client_id)
    }

    /// `name` or `scope/name` (this scope's name has no dot to tell it apart: it's known here)
    fn component_id(&self, id: &str) -> ComponentId {
        match id.strip_prefix(&format!("{}/", self.name)) {
            Some(name) => ComponentId::new(&self.name, name),
            None => ComponentId::parse(id).0,
        }
    }
}

/// An export's client id from its push options: a plain token (it names a directory).
fn client_id(options: &Value) -> Result<String> {
    let id = options["clientId"]
        .as_str()
        .ok_or_else(|| anyhow!("the request has no clientId"))?;
    if id.is_empty()
        || id.len() > 128
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        || id.starts_with('.')
    {
        bail!("invalid clientId \"{id}\"");
    }
    Ok(id.to_string())
}

/// A failed request as legacy's scope server answers one: 500 with `{message, code}` (127: a component it doesn't
/// have, 138: a lane), which Bit's clients turn into their own errors.
fn scope_error(e: &anyhow::Error) -> Response {
    let message = format!("{e:#}");
    let code = if message.contains("lane") && message.contains("was not found") {
        Some(138)
    } else if message.contains("was not found") {
        Some(127)
    } else {
        None
    };
    let status = if code.is_some() { 404 } else { 500 };
    Response::new(
        status,
        "application/json; charset=utf-8",
        serde_json::to_vec(&json!({ "message": message, "code": code })).unwrap_or_default(),
    )
}

/// The GraphQL root: `scope` and `lanes`.
struct Root<'a> {
    server: &'a ScopeServer,
}

impl Obj for Root<'_> {
    fn typename(&self) -> &str {
        "Query"
    }

    fn field(&self, name: &str, _args: &Args) -> Result<Out> {
        let s = self.server;
        Ok(match name {
            "scope" => Out::obj(ScopeObj {
                name: s.name.clone(),
                dir: s.dir.clone(),
            }),
            "lanes" => Out::obj(LanesObj { dir: s.dir.clone() }),
            other => bail!("Cannot query field \"{other}\" on type \"Query\""),
        })
    }
}

struct ScopeObj {
    name: String,
    dir: PathBuf,
}

impl Obj for ScopeObj {
    fn typename(&self) -> &str {
        "Scope"
    }

    fn field(&self, name: &str, args: &Args) -> Result<Out> {
        Ok(match name {
            "name" => self.name.clone().into(),
            "components" => {
                let namespaces: Vec<String> = args
                    .get("namespaces")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|n| n.as_str().map(String::from))
                    .collect();
                let patterns = namespace_matchers(&namespaces)?;
                let list = crate::file_remote::list(&self.dir)?;
                Out::List(
                    list.into_iter()
                        .filter(|(id, _, _)| {
                            patterns.is_empty() || patterns.iter().any(|p| p.is_match(&id.name))
                        })
                        .map(|(id, deprecated, version)| {
                            tree(json!({
                                "id": { "scope": id.scope, "name": id.name, "version": version },
                                "deprecation": { "isDeprecate": deprecated },
                                "aspects": [],
                            }))
                        })
                        .collect(),
                )
            }
            "hasObjects" => {
                let repo = Repository::open(&self.dir)?;
                let hashes: Vec<Value> = args
                    .get("hashes")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|h| h.as_str())
                    .filter(|h| crate::hash::is_hash(h) && repo.has(h))
                    .map(|h| json!(h))
                    .collect();
                Out::Json(Value::Array(hashes))
            }
            other => bail!("Cannot query field \"{other}\" on type \"Scope\""),
        })
    }
}

/// `ui/**`-style namespaces (legacy's wildcard list) as matchers on component names.
fn namespace_matchers(namespaces: &[String]) -> Result<Vec<globset::GlobMatcher>> {
    namespaces
        .iter()
        .map(|n| {
            Ok(globset::GlobBuilder::new(n)
                .literal_separator(false)
                .build()
                .with_context(|| format!("namespace \"{n}\""))?
                .compile_matcher())
        })
        .collect()
}

struct LanesObj {
    dir: PathBuf,
}

impl Obj for LanesObj {
    fn typename(&self) -> &str {
        "Lanes"
    }

    fn field(&self, name: &str, args: &Args) -> Result<Out> {
        Ok(match name {
            "list" => {
                let ids: Vec<String> = args
                    .get("ids")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|i| i.as_str().map(String::from))
                    .collect();
                let lanes = crate::file_remote::list_lanes(&self.dir, &ids)?;
                Out::List(
                    lanes
                        .into_iter()
                        .map(|(id, comps)| {
                            let comps: Vec<Value> = comps.iter().map(|(c, head)| json!({ "scope": c.scope, "name": c.name, "version": head })).collect();
                            tree(json!({ "id": { "name": id.name, "scope": id.scope }, "laneComponentIds": comps }))
                        })
                        .collect(),
                )
            }
            other => bail!("Cannot query field \"{other}\" on type \"Lanes\""),
        })
    }
}

/// A JSON object as a GraphQL object: its keys are its fields (so selections and aliases apply at every level).
struct Tree(serde_json::Map<String, Value>);

fn tree(v: Value) -> Out {
    match v {
        Value::Object(m) => Out::obj(Tree(m)),
        Value::Array(items) => Out::List(items.into_iter().map(tree).collect()),
        v => Out::Json(v),
    }
}

impl Obj for Tree {
    fn typename(&self) -> &str {
        "Object"
    }

    fn field(&self, name: &str, _args: &Args) -> Result<Out> {
        Ok(tree(self.0.get(name).cloned().unwrap_or(Value::Null)))
    }
}

/// The scope directory `bitx scope serve [dir]` serves (default: the current directory): one with a scope.json.
pub fn scope_dir(arg: Option<&Path>) -> Result<PathBuf> {
    let dir = match arg {
        Some(d) => d.to_path_buf(),
        None => std::env::current_dir()?,
    };
    if dir.join("scope.json").is_file() {
        return Ok(dir);
    }
    bail!(
        "{} is not a bare scope (no scope.json): create one with `{BIT} init --bare <name>`",
        dir.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_ids_are_plain_tokens() {
        assert!(client_id(&json!({ "clientId": "1730000000000-00ab" })).is_ok());
        assert!(client_id(&json!({ "clientId": "../x" })).is_err());
        assert!(client_id(&json!({ "clientId": ".hidden" })).is_err());
        assert!(client_id(&json!({})).is_err());
    }

    #[test]
    fn namespaces_match_component_names() {
        let m = namespace_matchers(&["ui/**".to_string()]).unwrap();
        assert!(m[0].is_match("ui/button"));
        assert!(m[0].is_match("ui/forms/input"));
        assert!(!m[0].is_match("utils/x"));
    }
}
