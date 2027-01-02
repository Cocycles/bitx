//! Extension points (typed, append-only, ordered: they replace Harmony's slots) and hook points (extension
//! points whose handlers run in order before an action and can stop it).
//!
//! A contribution is a factory, built lazily the first time the point's owner asks for its contributions, so a
//! contribution can use its contributing capability (e.g. the install capability handling a units hook).

use crate::app::App;
use crate::error::Result;
use crate::progress::Progress;
use std::any::{Any, TypeId};
use std::marker::PhantomData;
use std::sync::Arc;

/// Declares an extension point. The owner defines a marker type implementing this.
///
/// ```ignore
/// pub struct Templates;
/// impl ExtPoint for Templates { type Item = dyn TemplateProvider; const ID: &'static str = "units.templates"; }
/// ```
pub trait ExtPoint: 'static {
    type Item: ?Sized + Send + Sync + 'static;
    const ID: &'static str;
}

/// A dependency on everything contributed to `P`, in app order. Use in `type Deps = (…, Contributed<P>)`.
pub struct Contributed<P>(PhantomData<P>);

pub(crate) type Factory = Arc<dyn Fn(&App) -> Result<Box<dyn Any + Send + Sync>> + Send + Sync>;

pub(crate) struct Contribution {
    pub point: TypeId,
    pub point_id: &'static str,
    pub factory: Factory,
}

/// Collects a capability's contributions.
#[derive(Default)]
pub struct Contributions {
    pub(crate) items: Vec<Contribution>,
}

impl Contributions {
    /// Contribute to extension point `P`. The factory runs lazily, with access to the app.
    pub fn add<P: ExtPoint>(&mut self, factory: impl Fn(&App) -> Result<Arc<P::Item>> + Send + Sync + 'static) {
        self.items.push(Contribution {
            point: TypeId::of::<P>(),
            point_id: P::ID,
            factory: Arc::new(move |app| Ok(Box::new(factory(app)?) as Box<dyn Any + Send + Sync>)),
        });
    }
}

/// Taken, in app order, around every write method [`crate::App::call`] runs, and held until it returns: how a
/// capability makes writes exclusive (the workspace's one-writer lock) without harmony knowing what it protects.
pub struct WriteGuards;
impl ExtPoint for WriteGuards {
    type Item = dyn WriteGuard;
    const ID: &'static str = "harmony.write-guards";
}

pub trait WriteGuard: Send + Sync {
    /// Wait for exclusivity and return what holds it (dropped when the call ends). `method` is for messages.
    fn acquire(&self, method: &str, progress: &Progress) -> Result<Box<dyn Any + Send>>;
}

/// A handler for a hook point carrying event `E`.
pub trait HookHandler<E>: Send + Sync {
    fn handle(&self, event: &E, progress: &Progress) -> Result<()>;
}

/// A hook point: an extension point of handlers for event `Self::Event`, run in order; the first error stops
/// the action.
pub trait HookPoint: ExtPoint<Item = dyn HookHandler<<Self as HookPoint>::Event>> {
    type Event: 'static;

    fn run(handlers: &[Arc<dyn HookHandler<Self::Event>>], event: &Self::Event, progress: &Progress) -> Result<()> {
        for handler in handlers {
            progress.check()?;
            handler.handle(event, progress)?;
        }
        Ok(())
    }
}
