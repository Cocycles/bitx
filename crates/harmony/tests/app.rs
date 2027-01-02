//! The harmony core, exercised with toy Store → Workspace → Lanes capabilities.

use harmony::{
    Api, App, Capability, Code, Contributed, Contributions, Error, ExtPoint, HookHandler, HookPoint, Kind,
    Optional, Progress, Result,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::cell::Cell;
use std::sync::{Arc, Mutex};

// Construction is lazy and runs on the calling thread, so a per-thread count is exact under parallel tests.
thread_local! {
    static STORE_BUILT: Cell<usize> = const { Cell::new(0) };
}

// ---- store: no deps, config with a legacy alias ----

#[derive(Deserialize, Default)]
struct StoreConfig {
    #[serde(default)]
    path: String,
}

struct Store {
    path: String,
}

impl Capability for Store {
    const ID: &'static str = "cocycles.scope/store";
    const ALIASES: &'static [&'static str] = &["teambit.scope/scope"];
    type Deps = ();
    type Config = StoreConfig;
    fn new(_: (), config: StoreConfig) -> Result<Self> {
        STORE_BUILT.with(|n| n.set(n.get() + 1));
        Ok(Store { path: config.path })
    }
}

// ---- workspace: owns a hook point and an extension point ----

struct WorkspaceChanged;
impl ExtPoint for WorkspaceChanged {
    type Item = dyn HookHandler<Vec<String>>;
    const ID: &'static str = "units.workspace-changed";
}
impl HookPoint for WorkspaceChanged {
    type Event = Vec<String>;
}

trait Template: Send + Sync {
    fn name(&self) -> &str;
}
struct Templates;
impl ExtPoint for Templates {
    type Item = dyn Template;
    const ID: &'static str = "units.templates";
}

struct Workspace {
    store: Arc<Store>,
    on_change: Vec<Arc<dyn HookHandler<Vec<String>>>>,
    templates: Vec<Arc<dyn Template>>,
}

impl Workspace {
    fn change(&self, units: Vec<String>, p: &Progress) -> Result<()> {
        WorkspaceChanged::run(&self.on_change, &units, p)
    }
}

impl Capability for Workspace {
    const ID: &'static str = "cocycles.units/workspace";
    type Deps = (Store, Contributed<WorkspaceChanged>, Contributed<Templates>);
    type Config = ();
    fn new((store, on_change, templates): (Arc<Store>, Vec<Arc<dyn HookHandler<Vec<String>>>>, Vec<Arc<dyn Template>>), _: ()) -> Result<Self> {
        Ok(Workspace { store, on_change, templates })
    }
}

// ---- lanes: exposed API ----

#[derive(Deserialize, JsonSchema)]
struct CreateInput {
    name: String,
}
#[derive(Serialize, JsonSchema)]
struct LaneOut {
    name: String,
    store: String,
}

struct Lanes {
    workspace: Arc<Workspace>,
    lanes: Mutex<Vec<String>>,
}

impl Lanes {
    fn create(&self, input: CreateInput, p: &Progress) -> Result<LaneOut> {
        p.step("creating lane")?;
        let mut lanes = self.lanes.lock().unwrap();
        if lanes.contains(&input.name) {
            return Err(Error::conflict(format!("lane `{}` exists", input.name)).hint("pick another name"));
        }
        lanes.push(input.name.clone());
        Ok(LaneOut { name: input.name, store: self.workspace.store.path.clone() })
    }
    fn list(&self, _: (), _: &Progress) -> Result<Vec<String>> {
        Ok(self.lanes.lock().unwrap().clone())
    }
}

impl Capability for Lanes {
    const ID: &'static str = "cocycles.units/lanes";
    const ALIASES: &'static [&'static str] = &["teambit.lanes/lanes"];
    type Deps = (Workspace,);
    type Config = ();
    fn new((workspace,): (Arc<Workspace>,), _: ()) -> Result<Self> {
        Ok(Lanes { workspace, lanes: Mutex::new(Vec::new()) })
    }
    fn api(api: &mut Api<Self>) {
        api.write("lanes.create", Self::create);
        api.read("lanes.list", Self::list);
    }
}

// ---- install: contributes a hook handler that uses its own capability, and a template ----

struct Install {
    seen: Mutex<Vec<String>>,
    veto: bool,
}
struct InstallOnChange(Arc<Install>);
impl HookHandler<Vec<String>> for InstallOnChange {
    fn handle(&self, units: &Vec<String>, _: &Progress) -> Result<()> {
        if self.0.veto {
            return Err(Error::precondition_failed("install refused"));
        }
        self.0.seen.lock().unwrap().extend(units.iter().cloned());
        Ok(())
    }
}
struct ReactTemplate;
impl Template for ReactTemplate {
    fn name(&self) -> &str {
        "react"
    }
}

#[derive(Deserialize, Default)]
struct InstallConfig {
    #[serde(default)]
    veto: bool,
}

impl Capability for Install {
    const ID: &'static str = "cocycles.deps/install";
    type Deps = (Optional<Store>,);
    type Config = InstallConfig;
    fn new(_: (Option<Arc<Store>>,), config: InstallConfig) -> Result<Self> {
        Ok(Install { seen: Mutex::new(Vec::new()), veto: config.veto })
    }
    fn contribute(c: &mut Contributions) {
        c.add::<WorkspaceChanged>(|app| Ok(Arc::new(InstallOnChange(app.get::<Install>()?))));
        c.add::<Templates>(|_| Ok(Arc::new(ReactTemplate)));
    }
}

fn app() -> App {
    App::builder()
        .with::<Store>()
        .with::<Workspace>()
        .with::<Lanes>()
        .with::<Install>()
        .config(|key| (key == "teambit.scope/scope").then(|| json!({ "path": "/legacy" })))
        .build()
        .unwrap()
}

#[test]
fn constructs_lazily_and_once_with_legacy_config() {
    let built = || STORE_BUILT.with(Cell::get);
    let before = built();
    let app = app();
    assert_eq!(built(), before, "build() constructs nothing");
    let a = app.get::<Lanes>().unwrap();
    let b = app.get::<Lanes>().unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    let _ = app.get::<Store>().unwrap();
    assert_eq!(built(), before + 1);
    assert_eq!(a.workspace.store.path, "/legacy", "config found under the alias");
}

#[test]
fn calls_methods_by_name_with_json() {
    let app = app();
    let p = Progress::silent();
    let out = app.call("lanes.create", json!({ "name": "feat" }), &p).unwrap();
    assert_eq!(out, json!({ "name": "feat", "store": "/legacy" }));
    assert_eq!(app.call("lanes.list", json!(null), &p).unwrap(), json!(["feat"]));

    let err = app.call("lanes.create", json!({ "name": "feat" }), &p).unwrap_err();
    assert_eq!(err.code, Code::Conflict);
    assert_eq!(err.code.http_status(), 409);
    assert_eq!(err.hint.as_deref(), Some("pick another name"));

    let err = app.call("lanes.create", json!({ "nme": "x" }), &p).unwrap_err();
    assert_eq!(err.code, Code::InvalidInput);
    assert_eq!(err.code.exit_code(), 2);

    assert_eq!(app.call("lanes.nope", json!({}), &p).unwrap_err().code, Code::NotFound);
}

#[test]
fn lists_methods_with_kinds_and_schemas() {
    let app = app();
    let methods = app.methods();
    let names: Vec<_> = methods.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["lanes.create", "lanes.list"]);
    assert_eq!(methods[0].kind, Kind::Write);
    assert_eq!(methods[1].kind, Kind::Read);
    assert_eq!(methods[0].input["properties"]["name"]["type"], "string");

    let described = app.call("harmony.capabilities", json!({}), &Progress::silent()).unwrap();
    let caps = described["capabilities"].as_array().unwrap();
    assert_eq!(caps.len(), 4);
    assert_eq!(caps[2]["id"], "cocycles.units/lanes");
    assert_eq!(caps[2]["methods"].as_array().unwrap().len(), 2);
}

#[test]
fn cancellation_stops_at_safe_points() {
    let app = app();
    let p = Progress::silent();
    p.cancel();
    let err = app.call("lanes.create", json!({ "name": "x" }), &p).unwrap_err();
    assert_eq!(err.code, Code::Cancelled);
    assert_eq!(err.code.exit_code(), 130);
}

#[test]
fn progress_reaches_the_sink() {
    let app = app();
    let steps = Arc::new(Mutex::new(Vec::new()));
    let s = steps.clone();
    let p = Progress::with_sink(move |step, _| s.lock().unwrap().push(step.to_string()));
    app.call("lanes.create", json!({ "name": "y" }), &p).unwrap();
    assert_eq!(*steps.lock().unwrap(), ["creating lane"]);
}

#[test]
fn contributions_and_hooks() {
    let app = app();
    let ws = app.get::<Workspace>().unwrap();
    assert_eq!(ws.templates.iter().map(|t| t.name()).collect::<Vec<_>>(), ["react"]);
    ws.change(vec!["ui/button".into()], &Progress::silent()).unwrap();
    assert_eq!(*app.get::<Install>().unwrap().seen.lock().unwrap(), ["ui/button"]);
}

#[test]
fn hook_can_stop_the_action() {
    let app = App::builder()
        .with::<Store>()
        .with::<Workspace>()
        .with::<Install>()
        .config(|key| (key == Install::ID).then(|| json!({ "veto": true })))
        .build()
        .unwrap();
    let err = app.get::<Workspace>().unwrap().change(vec![], &Progress::silent()).unwrap_err();
    assert_eq!(err.code, Code::PreconditionFailed);
}

#[test]
fn optional_dep_absent_is_none() {
    let app = App::builder().with::<Install>().build().unwrap();
    assert!(app.get::<Install>().is_ok());
}

#[test]
fn rejects_missing_dependency() {
    let err = App::builder().with::<Lanes>().with::<Store>().build().unwrap_err();
    assert!(err.message.contains("`cocycles.units/lanes` needs `cocycles.units/workspace`"), "{}", err.message);
}

#[test]
fn rejects_duplicates() {
    let err = App::builder().with::<Store>().with::<Store>().build().unwrap_err();
    assert!(err.message.contains("added twice"), "{}", err.message);
}

// ---- a cycle: Ping ⇄ Pong ----

struct Ping;
struct Pong;
impl Capability for Ping {
    const ID: &'static str = "test/ping";
    type Deps = (Pong,);
    type Config = ();
    fn new(_: (Arc<Pong>,), _: ()) -> Result<Self> {
        Ok(Ping)
    }
}
impl Capability for Pong {
    const ID: &'static str = "test/pong";
    type Deps = (Ping,);
    type Config = ();
    fn new(_: (Arc<Ping>,), _: ()) -> Result<Self> {
        Ok(Pong)
    }
}

#[test]
fn rejects_cycles() {
    let err = App::builder().with::<Ping>().with::<Pong>().build().unwrap_err();
    assert!(err.message.contains("dependency cycle: test/ping → test/pong → test/ping"), "{}", err.message);
}

// ---- duplicate method names and aliases ----

struct OtherLanes;
impl Capability for OtherLanes {
    const ID: &'static str = "test/other-lanes";
    const ALIASES: &'static [&'static str] = &["teambit.lanes/lanes"];
    type Deps = ();
    type Config = ();
    fn new(_: (), _: ()) -> Result<Self> {
        Ok(OtherLanes)
    }
    fn api(api: &mut Api<Self>) {
        api.read("lanes.list", |_, _: (), _| Ok::<_, Error>(Vec::<String>::new()));
    }
}

#[test]
fn rejects_duplicate_methods_and_aliases() {
    let err = App::builder()
        .with::<Store>()
        .with::<Workspace>()
        .with::<Lanes>()
        .with::<OtherLanes>()
        .build()
        .unwrap_err();
    assert!(err.message.contains("`lanes.list` is defined twice"), "{}", err.message);
    assert!(err.message.contains("`teambit.lanes/lanes` is used twice"), "{}", err.message);
}

#[test]
fn provided_instances_are_used_as_is() {
    let built = || STORE_BUILT.with(Cell::get);
    let before = built();
    let app = App::builder()
        .provide(Store { path: "/host".into() })
        .with::<Workspace>()
        .with::<Lanes>()
        .build()
        .unwrap();
    let out = app.call("lanes.create", json!({ "name": "a" }), &Progress::silent()).unwrap();
    assert_eq!(out["store"], "/host");
    assert_eq!(built(), before, "a provided capability's new() isn't called");
}

// ---- write guards: taken around writes, not reads ----

struct Guarded {
    taken: Mutex<Vec<String>>,
}
struct CountingGuard(Arc<Guarded>);
impl harmony::WriteGuard for CountingGuard {
    fn acquire(&self, method: &str, _: &Progress) -> Result<Box<dyn std::any::Any + Send>> {
        self.0.taken.lock().unwrap().push(method.to_string());
        Ok(Box::new(()))
    }
}
impl Capability for Guarded {
    const ID: &'static str = "test/guarded";
    type Deps = ();
    type Config = ();
    fn new(_: (), _: ()) -> Result<Self> {
        Ok(Guarded { taken: Mutex::new(Vec::new()) })
    }
    fn contribute(c: &mut Contributions) {
        c.add::<harmony::WriteGuards>(|app| Ok(Arc::new(CountingGuard(app.get::<Guarded>()?))));
    }
}

#[test]
fn writes_take_write_guards_reads_dont() {
    let app = App::builder().with::<Store>().with::<Workspace>().with::<Lanes>().with::<Guarded>().build().unwrap();
    let p = Progress::silent();
    app.call("lanes.list", json!(null), &p).unwrap();
    app.call("lanes.create", json!({ "name": "g" }), &p).unwrap();
    assert_eq!(*app.get::<Guarded>().unwrap().taken.lock().unwrap(), ["lanes.create"]);
}

// ---- the capabilities' own coded errors ----

/// A library's "not found", a type harmony doesn't know.
#[derive(Debug)]
struct Missing(String);
impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Missing {}

struct Lib;
impl Capability for Lib {
    const ID: &'static str = "test/lib";
    type Deps = ();
    type Config = ();
    fn new(_: (), _: ()) -> Result<Self> {
        Ok(Lib)
    }
    fn api(api: &mut Api<Self>) {
        api.read("lib.missing", |_, _: (), _| -> anyhow::Result<()> { Err(anyhow::Error::new(Missing("unit x isn't here".into())).context("showing x")) });
        api.read("lib.plain", |_, _: (), _| -> anyhow::Result<()> { Err(anyhow::anyhow!("boom")) });
        api.read("lib.typed", |_, _: (), _| -> anyhow::Result<()> { Err(Error::conflict("taken").hint("pick another").into()) });
    }
}

fn missing_code(e: &(dyn std::error::Error + 'static)) -> Option<Code> {
    e.downcast_ref::<Missing>().map(|_| Code::NotFound)
}

#[test]
fn error_codes_find_the_apps_own_coded_errors() {
    let p = Progress::silent();
    let app = App::builder().with::<Lib>().error_codes(missing_code).build().unwrap();
    let e = app.call("lib.missing", json!(null), &p).unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (Code::NotFound, "showing x: unit x isn't here"));
    let e = app.call("lib.plain", json!(null), &p).unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (Code::Internal, "boom"));
    // a harmony::Error in the chain keeps its code and hint
    let e = app.call("lib.typed", json!(null), &p).unwrap_err();
    assert_eq!((e.code, e.hint.as_deref()), (Code::Conflict, Some("pick another")));

    // without error_codes: internal, same message
    let app = App::builder().with::<Lib>().build().unwrap();
    let e = app.call("lib.missing", json!(null), &p).unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (Code::Internal, "showing x: unit x isn't here"));
}

fn missing_reason(e: &(dyn std::error::Error + 'static)) -> Option<(String, Option<serde_json::Value>)> {
    e.downcast_ref::<Missing>().map(|m| ("unit-missing".to_string(), Some(json!({ "what": m.0 }))))
}

#[test]
fn error_reasons_add_the_apps_reason_and_details() {
    let p = Progress::silent();
    let app = App::builder().with::<Lib>().error_codes(missing_code).error_reasons(missing_reason).build().unwrap();
    let e = app.call("lib.missing", json!(null), &p).unwrap_err();
    assert_eq!((e.code, e.reason.as_deref()), (Code::NotFound, Some("unit-missing")));
    let v = serde_json::to_value(&e).unwrap();
    assert_eq!(v["reason"], "unit-missing");
    assert_eq!(v["details"]["what"], "unit x isn't here");
    // none found: no reason, and none serialized
    let e = app.call("lib.plain", json!(null), &p).unwrap_err();
    assert!(e.reason.is_none() && serde_json::to_value(&e).unwrap().get("reason").is_none());
}
