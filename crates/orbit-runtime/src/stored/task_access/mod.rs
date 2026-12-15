//! The task access [`Stored`] is built with: this checkout's own store, or
//! the owner route for a claimed worker. Replica checkouts hide coordination
//! listings. Both workers and replicas refuse local coordination writes.
//!
//! The route is chosen once from the process's [`Role`]. A task read calls
//! [`Stored::task`] and does not ask which kind of process it runs in. Each
//! read names both of its paths: the local store call, and the owner
//! projection a worker's read is answered from.

mod metadata;
mod observe;
mod owner;
mod read;
mod route;

use chrono::{DateTime, Utc};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_store::contract::{
    ObservedTaskHistories, TaskCandidates, TaskLifecycleStamp, TaskListFilter, TaskListHydration,
    TaskRow,
};
use orbit_store::{
    RegisteredTaskResolution, TaskCompletionByComplexity, TaskDefectFiling, TaskTerminalTransition,
};
use orbit_tools::OwnerCoordinator;
use orbit_types::task::{
    ArtifactManifestFileV2, ExecutionLocation, ExternalRef, Task, TaskArtifact, TaskComment,
    TaskHistoryEntry, TaskPriority, TaskStatus,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use super::Stored;
use super::stores::OrbitStores;
use crate::base::role::{CoordinationAccess, Role};
use route::{Chosen, OwnerRead, task_not_found};

pub use self::metadata::{list_task_metadata_in, list_task_metadata_matching, metadata_task};
pub(crate) use self::owner::OwnerRoute;
pub(crate) use self::owner::worker_binding_missing;

#[cfg(feature = "test-support")]
pub use self::owner::with_owner_read_retry_wait;

/// The coordination access bound to the worker's actual owner route, if any.
pub(crate) type TaskRoute = CoordinationAccess<OwnerRoute>;

/// The lightweight listed row of a task whose bundle could not be read.
pub enum ListedRow {
    /// The row.
    Row(Box<TaskRow>),
    /// No listed row describes the task.
    Absent,
    /// The owner did not serve the projection, with its error.
    Unserved(OrbitError),
}

/// Which machine's bindings a run's task list keeps; see
/// [`TaskAccess::run_task_scope`].
pub enum RunTaskScope {
    /// The owner already scoped the read to the worker's trusted execution
    /// machine.
    ScopedByOwner,
    /// The machine the run's own record names, when it names one.
    ExecutedOn(Option<ExecutionLocation>),
}

/// This process's task reads and coordination writes: [`Stored::task`].
#[derive(Clone, Copy)]
pub struct TaskAccess<'a> {
    stored: &'a Stored,
}
