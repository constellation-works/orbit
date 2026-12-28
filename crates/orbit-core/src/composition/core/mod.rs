//! The opaque workspace handle shared by a service and its requests.

use once_cell::sync::OnceCell;
use orbit_common::OrbitError;
use std::sync::Arc;

use super::Opening;
use crate::app::exec::{Caller, Session};
use crate::app::run::reconcile_stale_job_runs_on_open;
use crate::migrate::tool_name::migrate_pre_family_tool_names_on_open;
use crate::runtime::context::ActorIdentity;
use crate::runtime::{Base, Host, Run, Stored, with_actor};

/// Nested tool calls already own a run. Reuse it, including all of its
/// injected capabilities, without repeating opening or maintenance.
enum Layers {
    Ready(Run),
    Lazy(Box<Workspace>),
}

/// The same workspace layers with the actor replaced by `human:<user>`,
/// populated lazily when an operator session on an `unidentified` server uses
/// a layer.
struct Named {
    actor: ActorIdentity,
    base: Base,
    stored: OnceCell<Stored>,
    host: OnceCell<Host>,
    run: OnceCell<Run>,
}

struct Workspace {
    run: OnceCell<Run>,
    host: OnceCell<Host>,
    stored: OnceCell<Stored>,
    named: OnceCell<Named>,
    opening: Opening,
}

impl Workspace {
    fn stored(&self) -> Result<&Stored, OrbitError> {
        self.stored.get_or_try_init(|| {
            let stored = self.opening.open_stored()?;
            if self.opening.maintenance() {
                // Only an orphan requiring finalization needs a run. Use this
                // local handle, never reenter the cell being initialized.
                reconcile_stale_job_runs_on_open(&stored, || self.run_over(&stored));
                migrate_pre_family_tool_names_on_open(&stored);
            }
            Ok(stored)
        })
    }

    fn host_over(&self, stored: &Stored) -> Result<&Host, OrbitError> {
        self.host.get_or_try_init(|| Host::open(stored.clone()))
    }

    fn run_over(&self, stored: &Stored) -> Result<&Run, OrbitError> {
        self.run
            .get_or_try_init(|| Ok(Run::new(self.host_over(stored)?.clone())))
    }

    fn named(&self) -> Option<&Named> {
        if let Some(named) = self.named.get() {
            return Some(named);
        }
        let actor = operator_actor(&self.opening.base)?;
        Some(self.named.get_or_init(|| {
            let base = self.opening.base.clone().with_actor(actor.clone());
            Named {
                actor,
                base,
                stored: OnceCell::new(),
                host: OnceCell::new(),
                run: OnceCell::new(),
            }
        }))
    }

    fn named_stored<'a>(&self, named: &'a Named) -> Result<&'a Stored, OrbitError> {
        named.stored.get_or_try_init(|| {
            Ok(self
                .stored()?
                .clone()
                .map_base(|base| base.with_actor(named.actor.clone())))
        })
    }

    fn named_host<'a>(&self, named: &'a Named) -> Result<&'a Host, OrbitError> {
        named.host.get_or_try_init(|| {
            Ok(self
                .host_over(self.stored()?)?
                .clone()
                .map_stored(|stored| stored.map_base(|base| base.with_actor(named.actor.clone()))))
        })
    }

    fn named_run<'a>(&self, named: &'a Named) -> Result<&'a Run, OrbitError> {
        named.run.get_or_try_init(|| {
            Ok(with_actor(
                self.run_over(self.stored()?)?.clone(),
                named.actor.clone(),
            ))
        })
    }
}

/// One workspace and the caller the command boundary admits and audits.
#[derive(Clone)]
pub struct Core {
    layers: Arc<Layers>,
    caller: Caller,
    /// When `true` on a lazy workspace whose actor is `unidentified`, each
    /// layer accessor substitutes `human:<user>` lazily so deriving a
    /// request handle opens nothing.
    name_operator: bool,
}

impl Core {
    pub(super) fn open(opening: Opening, caller: Caller) -> Self {
        Self {
            layers: Arc::new(Layers::Lazy(Box::new(Workspace {
                run: OnceCell::new(),
                host: OnceCell::new(),
                stored: OnceCell::new(),
                named: OnceCell::new(),
                opening,
            }))),
            caller,
            name_operator: false,
        }
    }

    pub(crate) fn within_tool_entry(runtime: Run) -> Self {
        Self {
            layers: Arc::new(Layers::Ready(runtime)),
            caller: Caller::Tool,
            name_operator: false,
        }
    }

    pub(crate) fn base(&self) -> &Base {
        match self.layers.as_ref() {
            Layers::Ready(run) => run.base(),
            Layers::Lazy(workspace) => self
                .name_operator
                .then(|| workspace.named())
                .flatten()
                .map_or(&workspace.opening.base, |named| &named.base),
        }
    }

    pub(crate) fn stored(&self) -> Result<&Stored, OrbitError> {
        match self.layers.as_ref() {
            Layers::Ready(run) => Ok(run.stored()),
            Layers::Lazy(workspace) => {
                match self.name_operator.then(|| workspace.named()).flatten() {
                    Some(named) => workspace.named_stored(named),
                    None => workspace.stored(),
                }
            }
        }
    }

    pub(crate) fn host(&self) -> Result<&Host, OrbitError> {
        match self.layers.as_ref() {
            Layers::Ready(run) => Ok(run.host()),
            Layers::Lazy(workspace) => {
                match self.name_operator.then(|| workspace.named()).flatten() {
                    Some(named) => workspace.named_host(named),
                    None => workspace.host_over(workspace.stored()?),
                }
            }
        }
    }

    pub(crate) fn run(&self) -> Result<&Run, OrbitError> {
        match self.layers.as_ref() {
            Layers::Ready(run) => Ok(run),
            Layers::Lazy(workspace) => {
                match self.name_operator.then(|| workspace.named()).flatten() {
                    Some(named) => workspace.named_run(named),
                    None => workspace.run_over(workspace.stored()?),
                }
            }
        }
    }

    pub(crate) fn caller(&self) -> Caller {
        self.caller
    }
}

pub fn core_for_command(runtime: Run) -> Core {
    Core {
        layers: Arc::new(Layers::Ready(runtime)),
        caller: Caller::CommandLine,
        name_operator: false,
    }
}

pub fn core_for_service(runtime: Run) -> Core {
    core_for_session(
        runtime.map_stored(Stored::with_friction_task_cache),
        Session::new(false),
    )
}

pub fn core_for_session(runtime: Run, session: Session) -> Core {
    for_session(Arc::new(Layers::Ready(runtime)), session)
}

pub fn core_for_request(workspace: &Core, session: Session) -> Core {
    for_session(workspace.layers.clone(), session)
}

fn operator_actor(base: &Base) -> Option<ActorIdentity> {
    if !base.actor().is_unidentified() {
        return None;
    }
    // `unidentified` always carries an OS user: a process without one resolves
    // to `unknown` and names nobody here either.
    let user = base.actor().os_user()?;
    Some(ActorIdentity::human(format!("human:{user}")))
}

/// A dashboard server started without a terminal names nobody, yet a press on
/// it over an operator session is the operator's own. Name it here, so every
/// write the request makes records the same person. A lazily opened workspace
/// records that choice without opening any layer; each layer substitutes the
/// name on first use. The session alone grants authority; the name adds none.
fn for_session(layers: Arc<Layers>, session: Session) -> Core {
    let caller = Caller::Session(session);
    if !caller.is_dashboard_operator() {
        return Core {
            layers,
            caller,
            name_operator: false,
        };
    }
    match layers.as_ref() {
        Layers::Ready(run) => {
            let Some(person) = operator_actor(run.base()) else {
                return Core {
                    layers,
                    caller,
                    name_operator: false,
                };
            };
            Core {
                layers: Arc::new(Layers::Ready(with_actor(run.clone(), person))),
                caller,
                name_operator: false,
            }
        }
        Layers::Lazy(workspace) => {
            let name_operator = workspace.opening.base.actor().is_unidentified()
                && workspace.opening.base.actor().os_user().is_some();
            Core {
                layers,
                caller,
                name_operator,
            }
        }
    }
}

#[cfg(test)]
mod tests;
