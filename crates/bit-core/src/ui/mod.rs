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
pub mod next;
pub mod preview;
pub mod runtime;
pub mod schema;
pub mod server;

use std::net::TcpStream;
use crate::program::BIT;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use serde_json::{json, Value};

use self::server::{Request, Response};
use crate::workspace::Workspace;

type ApiHandler = Box<dyn Fn(&Request) -> Option<Response> + Send + Sync>;
static API_HANDLER: std::sync::OnceLock<ApiHandler> = std::sync::OnceLock::new();

/// Requests a crate above bit-core answers on this server, before any of its own routes: bitx's Harmony
/// capabilities at `/api/v1/` (docs/harmony-2.md). Set once, before [`start`]; `None` passes the request on.
pub fn set_api_handler(handler: impl Fn(&Request) -> Option<Response> + Send + Sync + 'static) {
    let _ = API_HANDLER.set(Box::new(handler));
}

pub struct Ui {
    pub model: model::Model,
    /// the prebuilt UI: workspace.html, static/…
    pub public: PathBuf,
    /// subscription connections: each gets every event
    pub(crate) subscribers: Mutex<Vec<mpsc::Sender<Event>>>,
    pub cloud: cloud::Cloud,
    logged: Mutex<std::collections::HashSet<String>>,
    /// API schemas bitx extracted (component, version, files → schema)
    pub schemas: Mutex<std::collections::HashMap<String, Value>>,
    /// the envs' preview servers (planned at start - a new env's when a component on it is added - each started
    /// on its first request)
    pub previews: std::sync::OnceLock<preview::Previews>,
    /// bitx's own UI (`--next`, built into the binary) instead of the prebuilt legacy one
    pub next: bool,
}

#[derive(Clone)]
pub enum Event {
    ComponentChanged(String),
    ComponentAdded(String),
    /// scope/name and the version it had
    ComponentRemoved(String, String),
    /// the previews are planned (`--next` plans them after the URL): which unit previews where is known now
    PreviewsPlanned,
}

impl Ui {
    pub fn new(ws: Workspace, next: bool) -> Result<Ui> {
        // (bitx's own UI is in the binary: nothing to fetch)
        let public = if next { PathBuf::new() } else { runtime::ui_bundle(&ws.root)? };
        let model = model::Model::load(ws)?;
        Ok(Ui { model, public, subscribers: Mutex::new(Vec::new()), cloud: cloud::Cloud::default(), logged: Mutex::new(Default::default()), schemas: Mutex::new(Default::default()), previews: std::sync::OnceLock::new(), next })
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
        self.subscribers.lock().unwrap().retain(|s| s.send(e.clone()).is_ok());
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

/// A preview frame while its server starts: a skeleton of the page to come, the env and the time so far; then
/// it loads the preview (the hash - the component - is kept). `data-bitx-starting` tells a host it isn't the
/// preview yet; the theme is the workspace UI's (same origin), else the system's.
const STARTING: &str = r#"<!doctype html><html data-bitx-starting><head><meta charset="utf-8"><style>
:root{--bg:#fff;--fg:#16132c;--fg2:#6c6788;--sk:#efedf7;--sk2:#e4e1f2;--ac:#6c5ce7;--red:#dc2626}
:root.dark{--bg:#060414;--fg:#f2f0ff;--fg2:#8e89b5;--sk:#171439;--sk2:#221e4c;--ac:#8b7bff;--red:#ff6b7a}
*{box-sizing:border-box}html,body{margin:0;height:100%;background:var(--bg);font:13px/1.5 system-ui,-apple-system,sans-serif;color:var(--fg2)}
.bar{position:fixed;top:0;left:0;right:0;height:2px;overflow:hidden}.bar i{position:absolute;inset:0;width:40%;background:linear-gradient(90deg,transparent,var(--ac),transparent);animation:slide 1.3s ease-in-out infinite}
@keyframes slide{from{transform:translateX(-100%)}to{transform:translateX(250%)}}
.sk{padding:28px;display:grid;gap:14px;max-width:880px}.sk div{border-radius:8px;background:linear-gradient(90deg,var(--sk),var(--sk2),var(--sk));background-size:200% 100%;animation:sh 1.6s linear infinite}
@keyframes sh{from{background-position:200% 0}to{background-position:-200% 0}}
.card{position:fixed;left:50%;top:50%;transform:translate(-50%,-50%);text-align:center;padding:18px 22px;border-radius:12px;background:var(--bg);box-shadow:0 0 0 1px var(--sk2),0 12px 40px -16px rgba(0,0,0,.35);min-width:240px}
.card b{display:block;color:var(--fg);font-weight:600;font-size:13.5px;margin-bottom:2px}.card code{font:11.5px ui-monospace,Menlo,monospace}
.card .t{font:11px ui-monospace,Menlo,monospace;opacity:.8;margin-top:6px}.failed .card b{color:var(--red)}.failed .bar,.failed .sk{display:none}
@media (max-width:420px),(max-height:260px){.card{display:none}}
</style><script>try{var t=localStorage.getItem("bitx.theme")||(matchMedia("(prefers-color-scheme: dark)").matches?"dark":"light");if(t==="dark")document.documentElement.className="dark"}catch(e){}</script></head>
<body><div class="bar"><i></i></div><div class="sk"><div style="height:30px;width:45%"></div><div style="height:12px;width:80%"></div><div style="height:12px;width:65%"></div><div style="height:180px;margin-top:10px"></div><div style="height:12px;width:70%"></div><div style="height:12px;width:50%"></div></div>
<div class="card"><b id="h">Starting the preview server</b><code id="env"></code><div class="t" id="t">compiling the env's bundle</div></div>
<script>
(function(){var path="__PATH__",env=path.replace(/^\/preview\//,"").replace(/\/$/,"").split("@")[0].split("/").pop(),t0=Date.now();document.getElementById("env").textContent=env;
var tick=setInterval(function(){var s=Math.round((Date.now()-t0)/1000);document.getElementById("t").textContent="compiling the env's bundle · "+s+"s"},1000);
(function poll(){fetch("/__bitx/preview-status?path="+encodeURIComponent(path),{cache:"no-store"}).then(function(r){return r.text()}).then(function(t){if(t==="ready")location.reload();else if(t.indexOf("failed")===0){clearInterval(tick);document.body.className="failed";document.getElementById("h").textContent="This preview server couldn't start";document.getElementById("t").textContent=t.slice(8)+" · details in the terminal";document.documentElement.removeAttribute("data-bitx-starting");document.documentElement.setAttribute("data-bitx-failed","")}else setTimeout(poll,400)}).catch(function(){setTimeout(poll,1000)})})();})();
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
    let Some(envs) = ui.previews.get().map(|p| p.unplanned(snap)).filter(|e| !e.is_empty()) else { return };
    let ui = ui.clone();
    std::thread::spawn(move || {
        let Some(p) = ui.previews.get() else { return };
        let snap = ui.model.snapshot();
        let planned = p.plan_new(&snap, &envs);
        let console = console::get();
        for e in &planned.missing {
            console.line(&format!(" {} new env {e} isn't installed: run {BIT} install to preview its components", console.yellow("⚠")));
        }
        for (e, why) in &planned.failed {
            console.line(&format!(" {} new env {e} has no preview server: {why}", console.yellow("⚠")));
        }
        if planned.envs.is_empty() {
            return;
        }
        for (e, server) in &planned.envs {
            console.line(&format!(" {} new env {}: previewed by {server}", console.green("+"), console::short_env(e)));
        }
        p.refresh(&snap);
        for (i, name) in &planned.servers {
            console.add_server(name, p.components_of(*i, &snap), console::State::Compiling(std::time::Instant::now()));
            start_preview(&ui, *i);
        }
        for c in snap.comps.iter().filter(|c| c.report.env.as_ref().is_some_and(|e| planned.envs.iter().any(|(p, _)| p == e))) {
            ui.publish(Event::ComponentChanged(c.key()));
        }
    });
}

/// The page a preview frame shows for a component bitx can't preview (yet)
fn no_preview() -> &'static str {
    crate::cmds!(r#"<!doctype html><html><body style="font-family:system-ui,sans-serif;color:#6b7280;display:flex;align-items:center;justify-content:center;height:100vh;margin:0;background:#fafafa"><div style="text-align:center;max-width:420px"><div style="font-size:15px;color:#374151;margin-bottom:6px">No live preview</div><div style="font-size:13px">This component's env runs on Bit's runtime (a core or aspect env), which {BIT} start doesn't run natively yet. <code>{BIT} start --bit-runtime</code> previews it.</div></div></body></html>"#)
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
        if let Some(res) = API_HANDLER.get().and_then(|h| h(req)) {
            return res;
        }
        if ui.next {
            if let Some(res) = next::http(ui, req) {
                return res;
            }
        }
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
                    Some((preview::Poll::Failed(e), _)) => format!("failed: {}", e.lines().next().unwrap_or("")),
                    _ => "starting".to_string(),
                };
                Response::new(200, "text/plain; charset=utf-8", state).with_header("Cache-Control", "no-store")
            }
            (_, p) if p.starts_with("/preview/") => {
                let failed = match ui.previews.get().and_then(|pv| pv.poll(p)) {
                    Some((preview::Poll::Failed(e), _)) => Some(e),
                    _ => None,
                };
                match failed {
                    Some(e) => Response::new(502, "text/plain; charset=utf-8", format!("this preview server couldn't start: {e}")),
                    None if p.rsplit('/').next().unwrap_or("").contains('.') && !p.ends_with(".html") => {
                        Response::new(503, "text/plain; charset=utf-8", "the preview server is starting").with_header("Retry-After", "1")
                    }
                    None => Response::new(200, "text/html; charset=utf-8", STARTING.replace("__PATH__", &p.replace(['"', '<', '\\'], ""))).with_header("Cache-Control", "no-store"),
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
                None if !p.rsplit('/').next().unwrap_or("").contains('.') => ui.file("workspace.html").unwrap_or_else(Response::not_found),
                None => Response::not_found(),
            },
            _ => Response::not_found(),
        }
    }

    fn websocket(&self, path: &str, mut socket: tungstenite::WebSocket<TcpStream>) {
        if self.0.next && path == "/api/next/events" {
            return next::events(&self.0, socket);
        }
        if path != "/subscriptions" && path != "/graphql" {
            let _ = socket.close(None);
            return;
        }
        subscriptions(&self.0, socket);
    }
}

/// Components added to or removed from the workspace: linked, the model reloaded, the previews and the UI told.
fn components_changed(watching: &Arc<Ui>, added: Vec<crate::models::ComponentId>, removed: Vec<crate::models::ComponentId>) {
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
    let Ok(snap) = watching.model.reload() else { return };
    for id in &added {
        console.line(&format!(" {} {}/{} added", console.green("+"), id.scope, id.name));
    }
    for id in &removed {
        console.line(&format!(" {} {}/{} removed", console.red("-"), id.scope, id.name));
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
        let version = before.find(&key).map(|c| c.version.clone()).unwrap_or_default();
        watching.publish(Event::ComponentRemoved(key, version));
    }
}

/// The workspace's state changed with no component added, removed or edited (a snap, an export, a lane switch): the
/// model reloaded and every component reported changed - its version, status or what's staged may differ.
fn workspace_changed(ui: &Arc<Ui>) {
    let Ok(snap) = ui.model.reload() else { return };
    if let Some(p) = ui.previews.get() {
        p.refresh(&snap);
    }
    for c in &snap.comps {
        ui.publish(Event::ComponentChanged(c.key()));
    }
}

/// `ids` reloaded into the model (the previews and the UI told): one the model didn't have is added, one whose files
/// changed is changed - every one of them when `compiled` (their output changed), else only those whose files did.
fn refresh_components(ui: &Arc<Ui>, ids: &[crate::models::ComponentId], compiled: bool) {
    let before = ui.model.snapshot();
    let Ok(snap) = ui.model.refresh(ids) else { return };
    if let Some(p) = ui.previews.get() {
        p.refresh(&snap);
    }
    plan_new_envs(ui, &snap);
    for id in ids {
        let key = format!("{}/{}", id.scope, id.name);
        let Some(now) = snap.find(&key) else { continue };
        match before.find(&key) {
            None => ui.publish(Event::ComponentAdded(key)),
            Some(was) if compiled || was.hashes != now.hashes => ui.publish(Event::ComponentChanged(key)),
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
    let _ = socket.get_ref().set_read_timeout(Some(Duration::from_millis(250)));
    let mut active: Vec<(String, Value)> = Vec::new();
    let mut last_ka = std::time::Instant::now();
    loop {
        match socket.read() {
            Ok(Message::Text(t)) => {
                let Ok(msg) = serde_json::from_str::<Value>(t.as_str()) else { continue };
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
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
        while let Ok(event) = rx.try_recv() {
            for (id, payload) in &active {
                if let Some(data) = event_data(ui, &event, payload) {
                    if socket.send(Message::text(json!({ "type": "data", "id": id, "payload": data }).to_string())).is_err() {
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
        Event::ComponentChanged(id) => ("componentChanged", schema::SubscriptionRoot { ui: ui.clone(), component: id.clone(), removed: None }),
        Event::ComponentAdded(id) => ("componentAdded", schema::SubscriptionRoot { ui: ui.clone(), component: id.clone(), removed: None }),
        Event::ComponentRemoved(id, version) => ("componentRemoved", schema::SubscriptionRoot { ui: ui.clone(), component: id.clone(), removed: Some(version.clone()) }),
        Event::PreviewsPlanned => return None,
    };
    if !query.contains(field) {
        return None;
    }
    let doc = gql::parse(query).ok()?;
    let op = gql::operation(&doc, payload["operationName"].as_str()).ok()?;
    let vars = payload["variables"].as_object().cloned().unwrap_or_default();
    Some(gql::execute(&op, &vars, &root).to_json())
}

/// Serve the workspace UI; `on_url` gets the address once it's listening.
/// `ready`: called once, right before the first line is printed (a caller's progress line ends there).
/// `host`: the address to listen on (`server::DEFAULT_HOST`: this machine only).
pub fn start(ws: Workspace, host: std::net::IpAddr, port: Option<u16>, next: bool, ready: impl FnOnce(), on_url: impl FnMut(&str)) -> Result<()> {
    if next && !next::available() {
        anyhow::bail!("this bitx was built without its workspace UI (ui/workspace-ui): build the app (npm run build there), then bitx");
    }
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
    // (each step's time in bitx.log: what a slow start spent its wait on)
    let mut step = std::time::Instant::now();
    let mut took = |what: &str| {
        crate::progress::log_file(&format!("start: {what} in {} ms", step.elapsed().as_millis()));
        step = std::time::Instant::now();
    };
    let ui = Arc::new(Ui::new(ws, next)?);
    took("loaded the model");
    let listener = server::bind(host, port)?;
    let addr = listener.local_addr()?;
    let url = url_of(addr);
    let open_note = open_note(addr);
    let snap = ui.model.snapshot();
    // bitx's own UI shows the workspace without a preview: the URL now, the previews planned behind it (asking each
    // env how it previews is most of a start's wait - a minute on a workspace of many envs). Until then a preview
    // shows its starting page; the app refetches when they're planned.
    if next {
        let n = snap.comps.len();
        ready();
        crate::progress::log_file(&format!("start: serving {n} components at {addr} after {:.1}s, the previews planned next", t0.elapsed().as_secs_f64()));
        crate::diag::heartbeat_stop();
        console.line(&format!(" {} {} {}", console.bold(crate::cmds!("{BIT} start")), console.dim("·"), console.dim(&format!("{} · {n} component{} · {:.1}s", snap.name, if n == 1 { "" } else { "s" }, t0.elapsed().as_secs_f64()))));
        console.line(&format!(" {} {}", console.green("✓"), console.cyan(&url)));
        if let Some(note) = &open_note {
            console.line(&format!(" {} {note}", console.yellow("!")));
        }
        let planner = ui.clone();
        std::thread::spawn(move || {
            let t = std::time::Instant::now();
            let snap = planner.model.snapshot();
            let previews = preview::Previews::plan(&planner.model.ws.root, &snap);
            let warm = previews.to_warm(&snap);
            previews.claim_prewarmed(&warm);
            crate::progress::log_file(&format!("start: planned the previews in {} ms (after the URL)", t.elapsed().as_millis()));
            let warm_set: std::collections::HashSet<usize> = warm.iter().copied().collect();
            console::get().servers(previews.listing(&snap).into_iter().map(|(i, name, comps)| (name, comps, if warm_set.contains(&i) { console::State::Compiling(std::time::Instant::now()) } else { console::State::Lazy })).collect());
            let _ = planner.previews.set(previews);
            for i in warm {
                start_preview(&planner, i);
            }
            planner.publish(Event::PreviewsPlanned);
        });
        return watch_and_serve(ui, listener, on_url, url);
    }
    let previews = preview::Previews::plan(&ui.model.ws.root, &snap);
    took("planned the previews");
    let warm = previews.to_warm(&snap);
    previews.claim_prewarmed(&warm);
    took("claimed the prewarmed servers");
    let n = snap.comps.len();
    ready();
    // (started: the server runs for hours, the heartbeat was for its startup)
    crate::progress::log_file(&format!("start: serving {n} components at {addr} after {:.1}s", t0.elapsed().as_secs_f64()));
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
            if previews.server_count() == 1 { "" } else { "s" },
            t0.elapsed().as_secs_f64()
        ))
    ));
    console.line(&format!(" {} {}", console.green("✓"), console.cyan(&url)));
    if let Some(note) = &open_note {
        console.line(&format!(" {} {note}", console.yellow("!")));
    }
    let warm_set: std::collections::HashSet<usize> = warm.iter().copied().collect();
    console.servers(previews.listing(&snap).into_iter().map(|(i, name, comps)| (name, comps, if warm_set.contains(&i) { console::State::Compiling(std::time::Instant::now()) } else { console::State::Lazy })).collect());
    let _ = ui.previews.set(previews);
    for i in warm {
        start_preview(&ui, i);
    }
    watch_and_serve(ui, listener, on_url, url)
}

/// The URL the UI is opened at: `localhost` when that reaches it (127.0.0.1, or every interface), else the address it
/// listens on (`--host 127.0.0.2`, `::1`, a network address).
fn url_of(addr: std::net::SocketAddr) -> String {
    if addr.ip() == server::DEFAULT_HOST || addr.ip().is_unspecified() {
        format!("http://localhost:{}", addr.port())
    } else {
        format!("http://{addr}")
    }
}

/// What `start --host` (or BITX_START_HOST) with an address other machines reach means, said once it listens (None:
/// this machine only)
fn open_note(addr: std::net::SocketAddr) -> Option<String> {
    open_note_with(addr, server::behind_proxy())
}

fn open_note_with(addr: std::net::SocketAddr, behind_proxy: bool) -> Option<String> {
    (!server::is_loopback(addr.ip())).then(|| {
        let changes = if behind_proxy {
            format!("from the UI's own page under any name it's reached by ({}=1)", server::BEHIND_PROXY_ENV)
        } else if addr.ip().is_unspecified() {
            format!("only from http://localhost:{} on this machine", addr.port())
        } else {
            "only from localhost on this machine, which this address isn't (--host 0.0.0.0 listens on both)".to_string()
        };
        format!("listening on {addr} (--host or {}): other machines that reach this address can browse the workspace's components and their files. Changes (running checks, adding a README) are accepted {changes}", server::HOST_ENV)
    })
}

/// Follows the workspace (a change recompiles its components, refreshes them in the model and tells the UI), then
/// serves until stopped.
fn watch_and_serve(ui: Arc<Ui>, listener: std::net::TcpListener, mut on_url: impl FnMut(&str), url: String) -> Result<()> {
    // live: a change recompiles its components, refreshes them in the model and tells the UI
    let watching = ui.clone();
    std::thread::spawn(move || {
        let watched = crate::watch::watch(&watching.model.ws, |e| {
            if let crate::watch::Event::Compiled { ids, errors, ms, .. } = e {
                let console = console::get();
                for (id, err) in &errors {
                    console.line(&format!(" {} {id} failed to compile: {}", console.red("✗"), err.lines().next().unwrap_or(err)));
                    console.detail(&format!("{id}: {err}"));
                }
                let ok: Vec<String> = ids.iter().filter(|i| !errors.iter().any(|(e, _)| e == *i)).map(|i| format!("{}/{}", i.scope, i.name)).collect();
                if !ok.is_empty() {
                    console.line(&format!(" {} {} {}", console.cyan("↻"), ok.join(", "), console.dim(&format!("recompiled {ms}ms"))));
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
                let known: std::collections::BTreeSet<&crate::models::ComponentId> = snap.comps.iter().filter(|c| c.root_dir.as_deref() != Some(".")).map(|c| &c.id).collect();
                let added: Vec<crate::models::ComponentId> = found.iter().filter(|id| !known.contains(id)).cloned().collect();
                let removed: Vec<crate::models::ComponentId> = known.iter().filter(|id| !found.contains(id)).map(|id| (*id).clone()).collect();
                if !added.is_empty() || !removed.is_empty() {
                    let only: Vec<String> = added.iter().map(|i| i.to_string()).collect();
                    let _ = crate::compile::compile(&watching.model.ws, &only, false);
                    components_changed(&watching, added, removed);
                }
            } else if let crate::watch::Event::Components { added, removed } = e {
                components_changed(&watching, added, removed);
            } else if watching.next && matches!(e, crate::watch::Event::Bitmap) {
                // a snap, tag, lane switch or merge: versions and statuses changed, no file did (`--next`: the
                // legacy UI keeps what it followed before)
                workspace_changed(&watching);
            } else if let (true, crate::watch::Event::Ipc { name, .. }) = (watching.next, e) {
                // an export (or an install) elsewhere: what's staged, exported or installed changed
                if name == "onPostExport" || name == "onPostInstall" {
                    workspace_changed(&watching);
                }
            }
        });
        // never silently: without the watcher the UI stops following changes
        if let Err(e) = watched {
            let console = console::get();
            console.line(&format!(" {} stopped watching for changes: {e:#} (restart {BIT} start)", console.red("✗")));
        }
    });
    on_url(&url);
    server::serve(listener, Arc::new(App(ui)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_url_printed() {
        let url = |a: &str| super::url_of(a.parse().unwrap());
        assert_eq!(url("127.0.0.1:3000"), "http://localhost:3000");
        assert_eq!(url("0.0.0.0:3000"), "http://localhost:3000");
        assert_eq!(url("127.0.0.2:3000"), "http://127.0.0.2:3000");
        assert_eq!(url("[::1]:3000"), "http://[::1]:3000");
        assert_eq!(url("192.168.1.20:3000"), "http://192.168.1.20:3000");
    }

    #[test]
    fn the_note_on_another_address() {
        let note = |a: &str, trust| super::open_note_with(a.parse().unwrap(), trust);
        assert_eq!(note("127.0.0.1:3000", false), None);
        assert_eq!(note("127.0.0.2:3000", false), None);
        assert!(note("0.0.0.0:3000", false).is_some_and(|n| n.contains("only from http://localhost:3000")));
        assert!(note("0.0.0.0:3000", true).is_some_and(|n| n.contains("BITX_START_BEHIND_PROXY=1")));
    }
}
