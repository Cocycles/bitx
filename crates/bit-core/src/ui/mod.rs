//! `bitx start`, natively: Bit's prebuilt workspace UI (static files from the installed @teambit/ui) served
//! with bitx's own GraphQL API over the workspace, no Bit runtime.

pub mod artifacts;
pub mod cloud;
pub mod compare;
pub mod console;
pub mod docs;
pub mod gql;
pub mod graph;
pub mod lanes;
pub mod model;
pub mod preview;
pub mod runtime;
pub mod schema;
pub mod server;

use crate::program::BIT;
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use serde_json::{json, Value};

use self::server::{Request, Response};
use crate::workspace::Workspace;

pub struct Ui {
    pub model: model::Model,
    /// the prebuilt UI: workspace.html, static/…
    pub public: PathBuf,
    /// subscription connections: each gets every event
    subscribers: Mutex<Vec<mpsc::Sender<Event>>>,
    pub cloud: cloud::Cloud,
    logged: Mutex<std::collections::HashSet<String>>,
    /// API schemas bitx extracted (component, version, files → schema)
    pub schemas: Mutex<std::collections::HashMap<String, Value>>,
    /// the envs' preview servers (planned at start - a new env's when a component on it is added - each started
    /// on its first request)
    pub previews: std::sync::OnceLock<preview::Previews>,
}

#[derive(Clone)]
pub enum Event {
    ComponentChanged(String),
    ComponentAdded(String),
    /// scope/name and the version it had
    ComponentRemoved(String, String),
}

impl Ui {
    pub fn new(ws: Workspace) -> Result<Ui> {
        let public = runtime::ui_bundle(&ws.root)?;
        let model = model::Model::load(ws)?;
        Ok(Ui {
            model,
            public,
            subscribers: Mutex::new(Vec::new()),
            cloud: cloud::Cloud::default(),
            logged: Mutex::new(Default::default()),
            schemas: Mutex::new(Default::default()),
            previews: std::sync::OnceLock::new(),
        })
    }

    /// where an env's preview is served
    pub fn preview_url(&self, env: &str) -> String {
        format!("/preview/{env}/")
    }

    /// the env whose dev server serves `env`'s components
    pub fn dev_server_for(&self, env: &str) -> Option<String> {
        self.previews.get()?.server_for(env)
    }

    pub fn publish(&self, e: Event) {
        self.subscribers
            .lock()
            .unwrap()
            .retain(|s| s.send(e.clone()).is_ok());
    }

    fn graphql(self: &Arc<Self>, body: &Value) -> Value {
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
            let vars = q["variables"].as_object().cloned().unwrap_or_default();
            let res = match op.kind {
                gql::OpKind::Mutation => gql::execute(&op, &vars, &schema::Mutation),
                _ => gql::execute(&op, &vars, &schema::Query { ui: self.clone() }),
            };
            // each unserved field once (the UI asks on every page)
            for e in &res.errors {
                let key: String = e.chars().filter(|c| !c.is_ascii_digit()).collect();
                if self.logged.lock().unwrap().insert(key) {
                    console::get().detail(&format!("ui: {e}"));
                }
            }
            res.to_json()
        };
        match body {
            Value::Array(batch) => Value::Array(batch.iter().map(one).collect()),
            q => one(q),
        }
    }

    fn file(&self, rel: &str) -> Option<Response> {
        let rel = rel.trim_start_matches('/');
        if rel.split('/').any(|s| s == "..") {
            return None;
        }
        let p = self.public.join(rel);
        let body = std::fs::read(&p).ok().filter(|_| p.is_file())?;
        let mut res = Response::new(200, server::content_type(rel), body);
        // the bundle's hashed assets never change
        if rel.starts_with("static/") {
            res = res.with_header("Cache-Control", "public, max-age=31536000, immutable");
        }
        Some(res)
    }
}

/// A preview frame while its server starts: waits, then loads the preview (the hash - the component - is kept)
const STARTING: &str = r#"<!doctype html><html><body style="font-family:system-ui,sans-serif;color:#9ca3af;display:flex;align-items:center;justify-content:center;height:100vh;margin:0;font-size:13px">Starting preview…<script>
(function poll(){fetch("/__bitx/preview-status?path="+encodeURIComponent("__PATH__"),{cache:"no-store"}).then(function(r){return r.text()}).then(function(t){if(t==="ready")location.reload();else if(t.indexOf("failed")===0)document.body.textContent="This preview couldn't start ("+t.slice(8)+")";else setTimeout(poll,400)}).catch(function(){setTimeout(poll,1000)})})();
</script></body></html>"#;

/// Start preview server `i` on its own thread (it compiles for seconds; nothing waits on it)
fn start_preview(ui: &Arc<Ui>, i: usize) {
    let ui = ui.clone();
    std::thread::spawn(move || {
        if let Some(p) = ui.previews.get() {
            if let Err(e) = p.ensure(i, &ui.model.snapshot()) {
                console::get().detail(&format!("preview server failed: {e:#}"));
            }
        }
    });
}

/// Envs new since start (a component added on one, or an env installed since) are planned off the watch thread -
/// Node runs each env's code - without touching running servers; then a new server starts, a server the env
/// joined rebuilds, and the UI refetches the env's components (their preview server changed).
fn plan_new_envs(ui: &Arc<Ui>, snap: &model::Snapshot) {
    let Some(envs) = ui
        .previews
        .get()
        .map(|p| p.unplanned(snap))
        .filter(|e| !e.is_empty())
    else {
        return;
    };
    let ui = ui.clone();
    std::thread::spawn(move || {
        let Some(p) = ui.previews.get() else { return };
        let snap = ui.model.snapshot();
        let planned = p.plan_new(&snap, &envs);
        let console = console::get();
        for e in &planned.missing {
            console.line(&format!(
                " {} new env {e} isn't installed: run {BIT} install to preview its components",
                console.yellow("⚠")
            ));
        }
        for (e, why) in &planned.failed {
            console.line(&format!(
                " {} new env {e} has no preview server: {why}",
                console.yellow("⚠")
            ));
        }
        if planned.envs.is_empty() {
            return;
        }
        for (e, server) in &planned.envs {
            console.line(&format!(
                " {} new env {}: previewed by {server}",
                console.green("+"),
                console::short_env(e)
            ));
        }
        p.refresh(&snap);
        for (i, name) in &planned.servers {
            console.add_server(
                name,
                p.components_of(*i, &snap),
                console::State::Compiling(std::time::Instant::now()),
            );
            start_preview(&ui, *i);
        }
        for c in snap.comps.iter().filter(|c| {
            c.report
                .env
                .as_ref()
                .is_some_and(|e| planned.envs.iter().any(|(p, _)| p == e))
        }) {
            ui.publish(Event::ComponentChanged(c.key()));
        }
    });
}

/// The page a preview frame shows for a component bitx can't preview (yet)
fn no_preview() -> &'static str {
    crate::cmds!(
        r#"<!doctype html><html><body style="font-family:system-ui,sans-serif;color:#6b7280;display:flex;align-items:center;justify-content:center;height:100vh;margin:0;background:#fafafa"><div style="text-align:center;max-width:420px"><div style="font-size:15px;color:#374151;margin-bottom:6px">No live preview</div><div style="font-size:13px">This component's env runs on Bit's runtime (a core or aspect env), which {BIT} start doesn't run natively yet. <code>{BIT} start --bit-runtime</code> previews it.</div></div></body></html>"#
    )
}

pub struct App(pub Arc<Ui>);

impl server::App for App {
    fn proxy(&self, req: &Request) -> Option<u16> {
        if !req.path.starts_with("/preview/") && !req.path.starts_with("/_hmr/") {
            return None;
        }
        match self.0.previews.get()?.poll(&req.path)? {
            (preview::Poll::Ready(port), _) => Some(port),
            // not listening yet: http() answers with a page that waits for it
            (_, start) => {
                if let Some(i) = start {
                    start_preview(&self.0, i);
                }
                None
            }
        }
    }

    fn ws_proxy(&self, path: &str) -> Option<u16> {
        match self.0.previews.get()?.poll(path)? {
            (preview::Poll::Ready(port), _) => Some(port),
            _ => None,
        }
    }

    fn http(&self, req: &Request) -> Response {
        let ui = &self.0;
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/graphql") => match serde_json::from_slice::<Value>(&req.body) {
                Ok(body) => Response::json(&ui.graphql(&body)),
                Err(e) => Response::new(400, "text/plain", format!("bad GraphQL request: {e}")),
            },
            ("GET", "/graphql") => {
                let body = json!({
                    "query": server::query_param(&req.query, "query").unwrap_or_default(),
                    "operationName": server::query_param(&req.query, "operationName"),
                    "variables": server::query_param(&req.query, "variables").and_then(|v| serde_json::from_str::<Value>(&v).ok()),
                });
                Response::json(&ui.graphql(&body))
            }
            ("GET", "/__bitx/preview-status") => {
                let path = server::query_param(&req.query, "path").unwrap_or_default();
                let state = match ui.previews.get().and_then(|p| p.poll(&path)) {
                    Some((preview::Poll::Ready(_), _)) => "ready".to_string(),
                    Some((preview::Poll::Failed(e), _)) => {
                        format!("failed: {}", e.lines().next().unwrap_or(""))
                    }
                    _ => "starting".to_string(),
                };
                Response::new(200, "text/plain; charset=utf-8", state)
                    .with_header("Cache-Control", "no-store")
            }
            (_, p) if p.starts_with("/preview/") => {
                let failed = match ui.previews.get().and_then(|pv| pv.poll(p)) {
                    Some((preview::Poll::Failed(e), _)) => Some(e),
                    _ => None,
                };
                match failed {
                    Some(e) => Response::new(
                        502,
                        "text/plain; charset=utf-8",
                        format!("this preview server couldn't start: {e}"),
                    ),
                    None if p.rsplit('/').next().unwrap_or("").contains('.')
                        && !p.ends_with(".html") =>
                    {
                        Response::new(
                            503,
                            "text/plain; charset=utf-8",
                            "the preview server is starting",
                        )
                        .with_header("Retry-After", "1")
                    }
                    None => Response::new(
                        200,
                        "text/html; charset=utf-8",
                        STARTING.replace("__PATH__", &p.replace('"', "")),
                    )
                    .with_header("Cache-Control", "no-store"),
                }
            }
            // built previews from the scope (components without a running preview server)
            (_, p) if p.starts_with("/api/") && p.contains("/~aspect/") => {
                if p.ends_with("/preview-assets") {
                    return Response::new(404, "application/json", r#"{"error":"not found"}"#);
                }
                Response::new(200, "text/html; charset=utf-8", no_preview())
            }
            (_, p) if p.starts_with("/api/") => Response::not_found(),
            ("GET" | "HEAD", p) => match ui.file(p) {
                Some(r) => r,
                // a client-side route: the app's page
                None if !p.rsplit('/').next().unwrap_or("").contains('.') => ui
                    .file("workspace.html")
                    .unwrap_or_else(Response::not_found),
                None => Response::not_found(),
            },
            _ => Response::not_found(),
        }
    }

    fn websocket(&self, path: &str, mut socket: tungstenite::WebSocket<TcpStream>) {
        if path != "/subscriptions" && path != "/graphql" {
            let _ = socket.close(None);
            return;
        }
        subscriptions(&self.0, socket);
    }
}

/// Components added to or removed from the workspace: linked, the model reloaded, the previews and the UI told.
fn components_changed(
    watching: &Arc<Ui>,
    added: Vec<crate::models::ComponentId>,
    removed: Vec<crate::models::ComponentId>,
) {
    let console = console::get();
    // added components are linked (their package.json: a CommonJS component isn't read as an ES module of the
    // workspace's package) - only linked, never a full install: an install can take long (or wait on another one),
    // and the UI shows the new components right away
    if !added.is_empty() {
        let only: Vec<String> = added.iter().map(|i| i.to_string()).collect();
        if let Err(e) = crate::install::link(&watching.model.ws, &only, None) {
            console.detail(&format!("linking added components: {e:#}"));
        }
    }
    let before = watching.model.snapshot();
    let Ok(snap) = watching.model.reload() else {
        return;
    };
    for id in &added {
        console.line(&format!(
            " {} {}/{} added",
            console.green("+"),
            id.scope,
            id.name
        ));
    }
    for id in &removed {
        console.line(&format!(
            " {} {}/{} removed",
            console.red("-"),
            id.scope,
            id.name
        ));
    }
    if let Some(p) = watching.previews.get() {
        p.refresh(&snap);
    }
    plan_new_envs(watching, &snap);
    for id in added {
        watching.publish(Event::ComponentAdded(format!("{}/{}", id.scope, id.name)));
    }
    for id in removed {
        let key = format!("{}/{}", id.scope, id.name);
        let version = before
            .find(&key)
            .map(|c| c.version.clone())
            .unwrap_or_default();
        watching.publish(Event::ComponentRemoved(key, version));
    }
}

/// `ids` reloaded into the model (the previews and the UI told): one the model didn't have is added, one whose files
/// changed is changed - every one of them when `compiled` (their output changed), else only those whose files did.
fn refresh_components(ui: &Arc<Ui>, ids: &[crate::models::ComponentId], compiled: bool) {
    let before = ui.model.snapshot();
    let Ok(snap) = ui.model.refresh(ids) else {
        return;
    };
    if let Some(p) = ui.previews.get() {
        p.refresh(&snap);
    }
    plan_new_envs(ui, &snap);
    for id in ids {
        let key = format!("{}/{}", id.scope, id.name);
        let Some(now) = snap.find(&key) else { continue };
        match before.find(&key) {
            None => ui.publish(Event::ComponentAdded(key)),
            Some(was) if compiled || was.hashes != now.hashes => {
                ui.publish(Event::ComponentChanged(key))
            }
            Some(_) => {}
        }
    }
}

/// GraphQL subscriptions over the subscriptions-transport-ws protocol (the UI's Apollo link):
/// connection_init → connection_ack, start/stop by id, data pushed as events happen.
fn subscriptions(ui: &Arc<Ui>, mut socket: tungstenite::WebSocket<TcpStream>) {
    use tungstenite::Message;
    let (tx, rx) = mpsc::channel();
    ui.subscribers.lock().unwrap().push(tx);
    let _ = socket
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(250)));
    let mut active: Vec<(String, Value)> = Vec::new();
    let mut last_ka = std::time::Instant::now();
    loop {
        match socket.read() {
            Ok(Message::Text(t)) => {
                let Ok(msg) = serde_json::from_str::<Value>(t.as_str()) else {
                    continue;
                };
                let id = msg["id"].as_str().unwrap_or_default().to_string();
                let reply = match msg["type"].as_str() {
                    Some("connection_init") => Some(json!({ "type": "connection_ack" })),
                    Some("start") | Some("subscribe") => {
                        active.push((id, msg["payload"].clone()));
                        None
                    }
                    Some("stop") | Some("complete") => {
                        active.retain(|(i, _)| *i != id);
                        Some(json!({ "type": "complete", "id": id }))
                    }
                    Some("connection_terminate") => return,
                    _ => None,
                };
                if let Some(r) = reply {
                    if socket.send(Message::text(r.to_string())).is_err() {
                        return;
                    }
                }
            }
            Ok(Message::Close(_)) => return,
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return,
        }
        while let Ok(event) = rx.try_recv() {
            for (id, payload) in &active {
                if let Some(data) = event_data(ui, &event, payload) {
                    if socket
                        .send(Message::text(
                            json!({ "type": "data", "id": id, "payload": data }).to_string(),
                        ))
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }
        if last_ka.elapsed() > Duration::from_secs(20) {
            last_ka = std::time::Instant::now();
            if socket.send(Message::text(r#"{"type":"ka"}"#)).is_err() {
                return;
            }
        }
    }
}

/// the subscription's selection over an event, when the subscription is for that event
fn event_data(ui: &Arc<Ui>, event: &Event, payload: &Value) -> Option<Value> {
    let query = payload["query"].as_str()?;
    let (field, root) = match event {
        Event::ComponentChanged(id) => (
            "componentChanged",
            schema::SubscriptionRoot {
                ui: ui.clone(),
                component: id.clone(),
                removed: None,
            },
        ),
        Event::ComponentAdded(id) => (
            "componentAdded",
            schema::SubscriptionRoot {
                ui: ui.clone(),
                component: id.clone(),
                removed: None,
            },
        ),
        Event::ComponentRemoved(id, version) => (
            "componentRemoved",
            schema::SubscriptionRoot {
                ui: ui.clone(),
                component: id.clone(),
                removed: Some(version.clone()),
            },
        ),
    };
    if !query.contains(field) {
        return None;
    }
    let doc = gql::parse(query).ok()?;
    let op = gql::operation(&doc, payload["operationName"].as_str()).ok()?;
    let vars = payload["variables"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    Some(gql::execute(&op, &vars, &root).to_json())
}

/// Serve the workspace UI; `on_url` gets the address once it's listening.
/// `ready`: called once, right before the first line is printed (a caller's progress line ends there).
pub fn start(
    ws: Workspace,
    port: Option<u16>,
    ready: impl FnOnce(),
    mut on_url: impl FnMut(&str),
) -> Result<()> {
    let t0 = std::time::Instant::now();
    // what the dev servers print, and details the terminal doesn't need
    let log = ws.root.join("node_modules/.cache/bitx/start.log");
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&log, "");
    // (initialized first: what loading reports goes to the log; it draws nothing before the servers are listed)
    let console = console::init(log);
    crate::progress::phase("loading the workspace".to_string(), 0);
    let ui = Arc::new(Ui::new(ws)?);
    let listener = server::bind(port)?;
    let addr = listener.local_addr()?;
    let snap = ui.model.snapshot();
    let previews = preview::Previews::plan(&ui.model.ws.root, &snap);
    let warm = previews.to_warm(&snap);
    previews.claim_prewarmed(&warm);
    let n = snap.comps.len();
    ready();
    // (started: the server runs for hours, the heartbeat was for its startup)
    crate::progress::log_file(&format!(
        "start: serving {n} components at {addr} after {:.1}s",
        t0.elapsed().as_secs_f64()
    ));
    crate::diag::heartbeat_stop();
    console.line(&format!(
        " {} {} {}",
        console.bold(crate::cmds!("{BIT} start")),
        console.dim("·"),
        console.dim(&format!(
            "{} · {n} component{} · {} preview server{} · {:.1}s",
            snap.name,
            if n == 1 { "" } else { "s" },
            previews.server_count(),
            if previews.server_count() == 1 {
                ""
            } else {
                "s"
            },
            t0.elapsed().as_secs_f64()
        ))
    ));
    let url = format!("http://localhost:{}", addr.port());
    console.line(&format!(" {} {}", console.green("✓"), console.cyan(&url)));
    let warm_set: std::collections::HashSet<usize> = warm.iter().copied().collect();
    console.servers(
        previews
            .listing(&snap)
            .into_iter()
            .map(|(i, name, comps)| {
                (
                    name,
                    comps,
                    if warm_set.contains(&i) {
                        console::State::Compiling(std::time::Instant::now())
                    } else {
                        console::State::Lazy
                    },
                )
            })
            .collect(),
    );
    let _ = ui.previews.set(previews);
    for i in warm {
        start_preview(&ui, i);
    }
    // live: a change recompiles its components, refreshes them in the model and tells the UI
    let watching = ui.clone();
    std::thread::spawn(move || {
        let watched = crate::watch::watch(&watching.model.ws, |e| {
            if let crate::watch::Event::Compiled {
                ids, errors, ms, ..
            } = e
            {
                let console = console::get();
                for (id, err) in &errors {
                    console.line(&format!(
                        " {} {id} failed to compile: {}",
                        console.red("✗"),
                        err.lines().next().unwrap_or(err)
                    ));
                    console.detail(&format!("{id}: {err}"));
                }
                let ok: Vec<String> = ids
                    .iter()
                    .filter(|i| !errors.iter().any(|(e, _)| e == *i))
                    .map(|i| format!("{}/{}", i.scope, i.name))
                    .collect();
                if !ok.is_empty() {
                    console.line(&format!(
                        " {} {} {}",
                        console.cyan("↻"),
                        ok.join(", "),
                        console.dim(&format!("recompiled {ms}ms"))
                    ));
                }
                if let Some(p) = watching.previews.get() {
                    p.compiled(&ids);
                }
                refresh_components(&watching, &ids, true);
            } else if let crate::watch::Event::Touched(ids) = e {
                // nothing compiled, yet the files may be new: a component that couldn't load a moment ago (its
                // package.json there, its main file not yet) joins the UI here
                refresh_components(&watching, &ids, false);
            } else if let crate::watch::Event::Ready(found) = e {
                // what changed between the model's first build and the watch's start (a busy machine starts the
                // watch late) comes as no event: the components the watch found, against the model's
                let snap = watching.model.snapshot();
                let known: std::collections::BTreeSet<&crate::models::ComponentId> = snap
                    .comps
                    .iter()
                    .filter(|c| c.root_dir.as_deref() != Some("."))
                    .map(|c| &c.id)
                    .collect();
                let added: Vec<crate::models::ComponentId> = found
                    .iter()
                    .filter(|id| !known.contains(id))
                    .cloned()
                    .collect();
                let removed: Vec<crate::models::ComponentId> = known
                    .iter()
                    .filter(|id| !found.contains(id))
                    .map(|id| (*id).clone())
                    .collect();
                if !added.is_empty() || !removed.is_empty() {
                    let only: Vec<String> = added.iter().map(|i| i.to_string()).collect();
                    let _ = crate::compile::compile(&watching.model.ws, &only, false);
                    components_changed(&watching, added, removed);
                }
            } else if let crate::watch::Event::Components { added, removed } = e {
                components_changed(&watching, added, removed);
            }
        });
        // never silently: without the watcher the UI stops following changes
        if let Err(e) = watched {
            let console = console::get();
            console.line(&format!(
                " {} stopped watching for changes: {e:#} (restart {BIT} start)",
                console.red("✗")
            ));
        }
    });
    on_url(&url);
    server::serve(listener, Arc::new(App(ui)))
}
