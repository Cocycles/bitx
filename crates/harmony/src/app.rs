//! An app: an array of capabilities, validated when built and constructed lazily.

use crate::api::{Api, Handler, MethodInfo};
use crate::capability::{Capability, DepRef, Deps};
use crate::error::{CodeOf, Error, ReasonOf, Result};
use crate::ext::{Contribution, Contributions, ExtPoint};
use crate::progress::Progress;
use once_cell::sync::OnceCell;
use serde_json::{json, Value};
use std::any::{Any, TypeId};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// The write guards [`App::lock_writes`] took; released when dropped.
pub struct WriteLock(#[allow(dead_code)] Vec<Box<dyn Any + Send>>);

/// Where capability config comes from: given a key (a capability ID or alias), its JSON section, if any.
pub type ConfigSource = Arc<dyn Fn(&str) -> Option<Value> + Send + Sync>;

type Ctor = fn(&App) -> Result<Arc<dyn Any + Send + Sync>>;

struct Registration {
    type_id: TypeId,
    id: &'static str,
    aliases: &'static [&'static str],
    deps: Vec<DepRef>,
    ctor: Ctor,
    /// an instance the host built ([`AppBuilder::provide`])
    provided: Option<Arc<dyn Any + Send + Sync>>,
}

pub struct AppBuilder {
    regs: Vec<Registration>,
    methods: Vec<crate::api::Method>,
    contributions: Vec<Contribution>,
    config: ConfigSource,
    code_of: Option<CodeOf>,
    reason_of: Option<ReasonOf>,
}

/// The `harmony.capabilities` built-in method name.
const CAPABILITIES: &str = "harmony.capabilities";

impl AppBuilder {
    /// Add a capability. Order matters only for the order of extension-point contributions.
    pub fn with<T: Capability>(self) -> Self {
        self.register::<T>(<T::Deps as Deps>::refs(), None)
    }

    /// Add a capability the host has already built: what only the host knows (the working directory, the
    /// terminal, credentials passed in). Its `new()` is never called and its dependencies aren't required.
    pub fn provide<T: Capability>(self, instance: T) -> Self {
        self.register::<T>(Vec::new(), Some(Arc::new(instance)))
    }

    fn register<T: Capability>(mut self, deps: Vec<DepRef>, provided: Option<Arc<dyn Any + Send + Sync>>) -> Self {
        let mut api = Api::<T>::new();
        T::api(&mut api);
        self.methods.extend(api.methods);
        let mut c = Contributions::default();
        T::contribute(&mut c);
        self.contributions.extend(c.items);
        self.regs.push(Registration {
            type_id: TypeId::of::<T>(),
            id: T::ID,
            aliases: T::ALIASES,
            deps,
            ctor: construct::<T>,
            provided,
        });
        self
    }

    /// Set where config comes from (default: none, every capability gets its default config).
    pub fn config(mut self, source: impl Fn(&str) -> Option<Value> + Send + Sync + 'static) -> Self {
        self.config = Arc::new(source);
        self
    }

    /// Set how the exposed API finds a code for the capabilities' own error types (default: only a
    /// [`Error`] in an error's chain has one; anything else is `internal`).
    pub fn error_codes(mut self, code_of: CodeOf) -> Self {
        self.code_of = Some(code_of);
        self
    }

    /// Set how the exposed API finds a reason (and its details) for the capabilities' own error types (default: none).
    pub fn error_reasons(mut self, reason_of: ReasonOf) -> Self {
        self.reason_of = Some(reason_of);
        self
    }

    /// Validate and build. Fails on: a missing required dependency, a dependency cycle, a duplicate capability,
    /// a duplicate ID or alias, a duplicate exposed method name. Constructs nothing.
    pub fn build(self) -> Result<App> {
        let mut problems = Vec::new();
        let present: HashMap<TypeId, &'static str> = self.regs.iter().map(|r| (r.type_id, r.id)).collect();
        if present.len() != self.regs.len() {
            problems.push("a capability was added twice".to_string());
        }

        let mut names = HashSet::new();
        for r in &self.regs {
            for name in std::iter::once(&r.id).chain(r.aliases.iter()) {
                if !names.insert(*name) {
                    problems.push(format!("ID or alias `{name}` is used twice"));
                }
            }
            for d in &r.deps {
                if d.required && !present.contains_key(&d.type_id) {
                    problems.push(format!("`{}` needs `{}`, which this app doesn't include", r.id, d.name));
                }
            }
        }

        let mut method_names = HashSet::from([CAPABILITIES.to_string()]);
        for m in &self.methods {
            if !method_names.insert(m.info.name.clone()) {
                problems.push(format!("exposed method `{}` is defined twice", m.info.name));
            }
        }

        if let Some(cycle) = find_cycle(&self.regs) {
            problems.push(format!("dependency cycle: {}", cycle.join(" → ")));
        }

        if !problems.is_empty() {
            return Err(Error::internal(format!("invalid app: {}", problems.join("; "))));
        }

        let index = self.regs.iter().enumerate().map(|(i, r)| (r.type_id, i)).collect();
        let cells = self.regs.iter().map(|r| r.provided.clone().map(OnceCell::with_value).unwrap_or_default()).collect();
        let methods = self.methods.into_iter().map(|m| (m.info.name.clone(), m)).collect();
        Ok(App {
            regs: self.regs,
            index,
            cells,
            methods,
            contributions: self.contributions,
            config: self.config,
            code_of: self.code_of,
            reason_of: self.reason_of,
        })
    }
}

pub struct App {
    regs: Vec<Registration>,
    index: HashMap<TypeId, usize>,
    cells: Vec<OnceCell<Arc<dyn Any + Send + Sync>>>,
    methods: HashMap<String, crate::api::Method>,
    contributions: Vec<Contribution>,
    config: ConfigSource,
    code_of: Option<CodeOf>,
    reason_of: Option<ReasonOf>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App").field("capabilities", &self.regs.iter().map(|r| r.id).collect::<Vec<_>>()).finish()
    }
}

impl App {
    pub fn builder() -> AppBuilder {
        AppBuilder { regs: Vec::new(), methods: Vec::new(), contributions: Vec::new(), config: Arc::new(|_| None), code_of: None, reason_of: None }
    }

    /// An error from a capability method as the exposed API reports it ([`Error::from_anyhow`] with the app's
    /// [`AppBuilder::error_codes`] and [`AppBuilder::error_reasons`]).
    pub fn error(&self, e: anyhow::Error) -> Error {
        Error::from_anyhow_with(e, self.code_of, self.reason_of)
    }

    pub fn contains<T: Capability>(&self) -> bool {
        self.index.contains_key(&TypeId::of::<T>())
    }

    /// The capability's instance, constructed (with its dependencies) on first use and shared afterwards.
    pub fn get<T: Capability>(&self) -> Result<Arc<T>> {
        let i = *self
            .index
            .get(&TypeId::of::<T>())
            .ok_or_else(|| Error::internal(format!("this app doesn't include `{}`", T::ID)))?;
        let any = self.cells[i].get_or_try_init(|| (self.regs[i].ctor)(self))?.clone();
        any.downcast::<T>().map_err(|_| Error::internal(format!("`{}` has the wrong type", T::ID)))
    }

    /// Everything contributed to extension point `P`, in app order. Built on each call; owners keep the result.
    pub fn contributions<P: ExtPoint>(&self) -> Result<Vec<Arc<P::Item>>> {
        let point = TypeId::of::<P>();
        let mut out = Vec::new();
        for c in self.contributions.iter().filter(|c| c.point == point) {
            let item = (c.factory)(self)?;
            let item = item
                .downcast::<Arc<P::Item>>()
                .map_err(|_| Error::internal(format!("a contribution to `{}` has the wrong type", c.point_id)))?;
            out.push(*item);
        }
        Ok(out)
    }

    /// The config section for a capability: under its ID, else under the first alias that has one.
    pub(crate) fn config_for(&self, id: &str, aliases: &[&str]) -> Option<Value> {
        std::iter::once(&id).chain(aliases.iter()).find_map(|key| (self.config)(key))
    }

    /// Every exposed method, sorted by name, plus the built-in `harmony.capabilities`.
    pub fn methods(&self) -> Vec<MethodInfo> {
        let mut out: Vec<MethodInfo> = self.methods.values().map(|m| m.described()).collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Call an exposed method by its canonical name, with JSON input. This is what the HTTP, MCP and one-tool
    /// surfaces use.
    pub fn call(&self, name: &str, input: Value, progress: &Progress) -> Result<Value> {
        if name == CAPABILITIES {
            return Ok(self.describe());
        }
        let method = self.methods.get(name).ok_or_else(|| {
            Error::not_found(format!("no method `{name}`")).hint("call harmony.capabilities to list the methods")
        })?;
        let handler: &Handler = &method.handler;
        progress.check()?;
        // writes run under every write guard (held until the handler returns), reads under none
        let _held = if method.info.kind != crate::api::Kind::Read { Some(self.lock_writes(name, progress)?) } else { None };
        handler(self, input, progress)
    }

    /// Take every write guard (the workspace's one-writer lock), held until the returned value drops. For callers of
    /// capabilities' typed methods (the CLI): take it once, at the top of a writing command. Never while holding it
    /// already, and never from inside a capability method: the guards aren't reentrant.
    pub fn lock_writes(&self, what: &str, progress: &Progress) -> Result<WriteLock> {
        let mut held = Vec::new();
        for guard in self.contributions::<crate::ext::WriteGuards>()? {
            held.push(guard.acquire(what, progress)?);
        }
        Ok(WriteLock(held))
    }

    /// The app as the protocol describes it: capabilities, their dependencies and their exposed methods.
    pub fn describe(&self) -> Value {
        let methods = self.methods();
        let capabilities: Vec<Value> = self
            .regs
            .iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "aliases": r.aliases,
                    "deps": r.deps.iter().map(|d| json!({ "id": d.name, "required": d.required })).collect::<Vec<_>>(),
                    "methods": methods.iter().filter(|m| m.capability == r.id).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({ "capabilities": capabilities })
    }
}

fn construct<T: Capability>(app: &App) -> Result<Arc<dyn Any + Send + Sync>> {
    let deps = <T::Deps as Deps>::resolve(app)?;
    let config = match app.config_for(T::ID, T::ALIASES) {
        Some(v) => serde_json::from_value(v)
            .map_err(|e| Error::invalid_input(format!("config for `{}`: {e}", T::ID)))?,
        None => T::Config::default(),
    };
    Ok(Arc::new(T::new(deps, config)?))
}

/// A cycle among the registered capabilities' dependencies (required or optional), as IDs, if any.
fn find_cycle(regs: &[Registration]) -> Option<Vec<&'static str>> {
    let index: HashMap<TypeId, usize> = regs.iter().enumerate().map(|(i, r)| (r.type_id, i)).collect();
    // 0 = unvisited, 1 = on the current path, 2 = done
    let mut state = vec![0u8; regs.len()];
    let mut path = Vec::new();

    fn visit(
        i: usize,
        regs: &[Registration],
        index: &HashMap<TypeId, usize>,
        state: &mut [u8],
        path: &mut Vec<usize>,
    ) -> Option<Vec<&'static str>> {
        state[i] = 1;
        path.push(i);
        for d in &regs[i].deps {
            let Some(&j) = index.get(&d.type_id) else { continue };
            if state[j] == 1 {
                let start = path.iter().position(|&k| k == j).unwrap_or(0);
                let mut cycle: Vec<&'static str> = path[start..].iter().map(|&k| regs[k].id).collect();
                cycle.push(regs[j].id);
                return Some(cycle);
            }
            if state[j] == 0 {
                if let Some(c) = visit(j, regs, index, state, path) {
                    return Some(c);
                }
            }
        }
        path.pop();
        state[i] = 2;
        None
    }

    (0..regs.len()).find_map(|i| if state[i] == 0 { visit(i, regs, &index, &mut state, &mut path) } else { None })
}
