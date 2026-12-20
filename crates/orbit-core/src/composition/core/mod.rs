//! The opaque workspace handle shared by a service and its requests.

use once_cell::sync::OnceCell;
use orbit_common::OrbitError;
use std::sync::Arc;

use super::Opening;
use crate::app::exec::{Caller, Session};
use crate::app::run::reconcile_stale_job_runs_on_open;
use crate::migrate::tool_name::migrate_pre_family_tool_names_on_open;
use crate::runtime::{Base, Host, Run, Stored};

/// Nested tool calls already own a run. Reuse it, including all of its
/// injected capabilities, without repeating opening or maintenance.
enum Layers {
    Ready(Run),
    Lazy(Box<Workspace>),
}

struct Workspace {
    run: OnceCell<Run>,
    host: OnceCell<Host>,
    stored: OnceCell<Stored>,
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
}

/// One workspace and the caller the command boundary admits and audits.
#[derive(Clone)]
pub struct Core {
    layers: Arc<Layers>,
    caller: Caller,
}

impl Core {
    pub(super) fn open(opening: Opening, caller: Caller) -> Self {
        Self {
            layers: Arc::new(Layers::Lazy(Box::new(Workspace {
                run: OnceCell::new(),
                host: OnceCell::new(),
                stored: OnceCell::new(),
                opening,
            }))),
            caller,
        }
    }

    pub(crate) fn within_tool_entry(runtime: Run) -> Self {
        Self {
            layers: Arc::new(Layers::Ready(runtime)),
            caller: Caller::Tool,
        }
    }

    pub(crate) fn base(&self) -> &Base {
        match self.layers.as_ref() {
            Layers::Ready(run) => run.base(),
            Layers::Lazy(workspace) => &workspace.opening.base,
        }
    }

    pub(crate) fn stored(&self) -> Result<&Stored, OrbitError> {
        match self.layers.as_ref() {
            Layers::Ready(run) => Ok(run.stored()),
            Layers::Lazy(workspace) => workspace.stored(),
        }
    }

    pub(crate) fn host(&self) -> Result<&Host, OrbitError> {
        match self.layers.as_ref() {
            Layers::Ready(run) => Ok(run.host()),
            Layers::Lazy(workspace) => workspace.host_over(workspace.stored()?),
        }
    }

    pub(crate) fn run(&self) -> Result<&Run, OrbitError> {
        match self.layers.as_ref() {
            Layers::Ready(run) => Ok(run),
            Layers::Lazy(workspace) => workspace.run_over(workspace.stored()?),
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
    }
}

pub fn core_for_service(runtime: Run) -> Core {
    core_for_session(
        runtime.map_stored(Stored::with_friction_task_cache),
        Session::new(false),
    )
}

pub fn core_for_session(runtime: Run, session: Session) -> Core {
    Core {
        layers: Arc::new(Layers::Ready(runtime)),
        caller: Caller::Session(session),
    }
}

pub fn core_for_request(workspace: &Core, session: Session) -> Core {
    Core {
        layers: workspace.layers.clone(),
        caller: Caller::Session(session),
    }
}

#[cfg(test)]
mod tests;
