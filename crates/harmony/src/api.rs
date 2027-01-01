//! A capability's exposed API: typed methods, each read, write or sensitive write, with JSON Schemas generated
//! from their input and output types. Surfaces (HTTP, MCP, the one-tool dispatcher) call them by name through
//! [`crate::App::call`].

use crate::app::App;
use crate::capability::Capability;
use crate::error::Result;
use crate::progress::Progress;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::marker::PhantomData;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Read,
    Write,
    /// Destructive or publishing: hosts should confirm with the user.
    SensitiveWrite,
}

pub(crate) type Handler = Arc<dyn Fn(&App, Value, &Progress) -> Result<Value> + Send + Sync>;

/// Description of an exposed method, as returned by `harmony.capabilities`.
#[derive(Clone, Serialize)]
pub struct MethodInfo {
    /// Canonical dotted name, e.g. `lanes.create`.
    pub name: String,
    pub kind: Kind,
    pub capability: &'static str,
    pub input: Value,
    pub output: Value,
}

pub(crate) struct Method {
    /// `input` and `output` are null here: generated on demand by [`Method::described`], so building an app (every
    /// command does) costs no schema generation
    pub info: MethodInfo,
    pub handler: Handler,
    schemas: fn() -> (Value, Value),
}

impl Method {
    /// The method's description with its input and output schemas.
    pub fn described(&self) -> MethodInfo {
        let (input, output) = (self.schemas)();
        MethodInfo { input, output, ..self.info.clone() }
    }
}

/// Builder passed to [`Capability::api`].
pub struct Api<T> {
    pub(crate) methods: Vec<Method>,
    _t: PhantomData<T>,
}

impl<T: Capability> Api<T> {
    pub(crate) fn new() -> Self {
        Api { methods: Vec::new(), _t: PhantomData }
    }

    // Methods may return `harmony::Result` or `anyhow::Result` (anything `Into<anyhow::Error>`): capability methods
    // the CLI also calls return anyhow's, so the CLI sees bit-core's errors unchanged. Here they become a typed
    // `Error` (`App::error`): a `harmony::Error` in the chain keeps its code, the app's own coded errors get theirs.

    pub fn read<I, O, E>(&mut self, name: &str, f: fn(&T, I, &Progress) -> std::result::Result<O, E>)
    where
        I: DeserializeOwned + JsonSchema + 'static,
        O: Serialize + JsonSchema + 'static,
        E: Into<anyhow::Error> + 'static,
    {
        self.add(name, Kind::Read, f)
    }

    pub fn write<I, O, E>(&mut self, name: &str, f: fn(&T, I, &Progress) -> std::result::Result<O, E>)
    where
        I: DeserializeOwned + JsonSchema + 'static,
        O: Serialize + JsonSchema + 'static,
        E: Into<anyhow::Error> + 'static,
    {
        self.add(name, Kind::Write, f)
    }

    pub fn sensitive_write<I, O, E>(&mut self, name: &str, f: fn(&T, I, &Progress) -> std::result::Result<O, E>)
    where
        I: DeserializeOwned + JsonSchema + 'static,
        O: Serialize + JsonSchema + 'static,
        E: Into<anyhow::Error> + 'static,
    {
        self.add(name, Kind::SensitiveWrite, f)
    }

    fn add<I, O, E>(&mut self, name: &str, kind: Kind, f: fn(&T, I, &Progress) -> std::result::Result<O, E>)
    where
        I: DeserializeOwned + JsonSchema + 'static,
        O: Serialize + JsonSchema + 'static,
        E: Into<anyhow::Error> + 'static,
    {
        let handler: Handler = Arc::new(move |app: &App, input: Value, progress: &Progress| {
            let input: I = serde_json::from_value(input)?;
            let cap = app.get::<T>()?;
            let out = f(&cap, input, progress).map_err(|e| app.error(e.into()))?;
            Ok(serde_json::to_value(out)?)
        });
        self.methods.push(Method {
            info: MethodInfo {
                name: name.to_string(),
                kind,
                capability: T::ID,
                input: Value::Null,
                output: Value::Null,
            },
            handler,
            schemas: || (schema_of::<I>(), schema_of::<O>()),
        });
    }
}

fn schema_of<T: JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or(Value::Null)
}
