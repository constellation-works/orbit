//! Runtime-owned access to the workspace-partitioned friction repository.

mod metrics;
mod mutations;
mod reference;
mod workspace;

use chrono::Utc;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_store::RegisteredTaskResolution;
use orbit_store::contract::TaskChangeStamp;
use orbit_store::contract::{FrictionRehomeOutcome, FrictionRehomeParams, FrictionUpdateParams};
use orbit_store::migrate::friction::prepare_workspace_frictions;
use orbit_types::record::FrictionStatus;
use orbit_types::task::Task;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::RuntimeKernel;
use crate::base::Base;
use crate::stored::Stored;
use crate::workspace::catalog::WorkspaceScope;
use workspace::validate_workspace_id;

pub use metrics::{completed_tasks_by_family, current_month, render_stats};
pub use reference::{
    FrictionPartition, FrictionReach, ResolvedFriction, parse_canonical_friction_id,
};
pub use workspace::WorkspaceFrictions;

/// The completed tasks the friction rates were last computed from, with the
/// change stamps that say whether they still hold.
pub struct TaskSnapshot {
    /// Every task's change stamp as the index last returned them.
    pub raw_stamps: Arc<Vec<TaskChangeStamp>>,
    /// The stamps of the completed tasks, ordered by id.
    pub stamps: Vec<TaskChangeStamp>,
    /// The completed tasks' metadata.
    pub tasks: Arc<Vec<Task>>,
    /// Completed tasks counted by family.
    pub tasks_done_by_family: Arc<BTreeMap<String, u64>>,
}

/// Where a long-lived server keeps its [`TaskSnapshot`] between reads. Clones
/// of one runtime share it.
pub type TaskSnapshotCache = Arc<Mutex<Option<TaskSnapshot>>>;

impl RuntimeKernel {
    /// Keep the friction rates' completed-task snapshot between reads, as a
    /// long-lived server does.
    pub fn with_friction_task_cache(mut self) -> Self {
        self.stored_mut().keep_friction_task_cache();
        self
    }

    pub fn ensure_local_friction_resolution_permitted(&self, id: &str) -> Result<(), OrbitError> {
        self.stored().ensure_local_friction_resolution_permitted(id)
    }

    pub fn friction_tag_taxonomy(&self) -> Result<Vec<(String, String)>, OrbitError> {
        self.stored().friction_tag_taxonomy()
    }

    pub fn ensure_friction_task_exists(&self, task_id: &str) -> Result<(), OrbitError> {
        self.stored().ensure_friction_task_exists(task_id)
    }

    pub fn rehome_friction(
        &self,
        id: &str,
        to_workspace: &str,
        edits: Option<FrictionUpdateParams>,
        applicability: Option<Vec<String>>,
    ) -> Result<FrictionRehomeOutcome, OrbitError> {
        self.stored()
            .rehome_friction(id, to_workspace, edits, applicability)
    }
}

impl Stored {
    /// Permit resolution of a replica's existing host-local friction corpus.
    ///
    /// Friction reads use this host's workspace partition, which can retain
    /// records authored before the checkout became a replica. Closing those
    /// records changes no owner state. The caller must only resolve an
    /// existing record, never add, reopen, or move one through this exception.
    /// Claimed workers still have to use their owner route.
    pub fn ensure_local_friction_resolution_permitted(&self, id: &str) -> Result<(), OrbitError> {
        if !self.base().role().is_replica() {
            return self.ensure_coordination_task_write_permitted();
        }
        store_for(self)?
            .show(id)?
            .ok_or_else(|| OrbitError::not_found(NotFoundKind::Friction, id))?;
        Ok(())
    }

    /// Refuse a `during_task` that names no task, so a typo cannot record
    /// friction against a task that does not exist and skew the per-task
    /// friction rates.
    ///
    /// Task ids are machine-global, so the lookup follows the registry to
    /// whichever local workspace owns the id, the way a dependency read does.
    /// An id whose prefix this registry has never issued belongs to another
    /// host's authority: this machine cannot show it is unknown, so it is
    /// accepted as written.
    pub fn ensure_friction_task_exists(&self, task_id: &str) -> Result<(), OrbitError> {
        match self.stores().tasks().registered_task(task_id)? {
            RegisteredTaskResolution::Resolved(_) | RegisteredTaskResolution::ForeignAuthority => {
                Ok(())
            }
            RegisteredTaskResolution::Missing => Err(OrbitError::not_found(
                NotFoundKind::Task,
                task_id.to_string(),
            )),
        }
    }

    /// Move friction `id` into the registered workspace `to_workspace` names,
    /// first applying `edits` so the copy carries them.
    ///
    /// The target resolves through the same catalog `--workspace` selectors
    /// use, and both sides must accept coordination writes here: a replica
    /// checkout of the owning workspace cannot receive the record any more
    /// than it could receive a task. Every refusal the store can decide
    /// without its write lock (same-workspace target, malformed id,
    /// unreadable target taxonomy, tags the target rejects) is checked before
    /// the edits land, so those refusals leave the record as it was. The
    /// edits and the move are still two commits: a failure only visible under
    /// the write lock, such as a concurrent resolve, can land between them.
    pub fn rehome_friction(
        &self,
        id: &str,
        to_workspace: &str,
        edits: Option<FrictionUpdateParams>,
        applicability: Option<Vec<String>>,
    ) -> Result<FrictionRehomeOutcome, OrbitError> {
        let params = self.friction_rehome_target(to_workspace)?;
        let store = store_for(self)?;
        if let Some(edits) = edits {
            if edits.status == Some(FrictionStatus::Resolved) {
                return Err(OrbitError::InvalidInput(
                    "moving a friction resolves it with a pointer to the copy; drop `status: resolved`"
                        .to_string(),
                ));
            }
            let current = store
                .show(id)?
                .ok_or_else(|| OrbitError::not_found(NotFoundKind::Friction, id.to_string()))?;
            if current.record.status == FrictionStatus::Resolved {
                return Err(OrbitError::InvalidInput(format!(
                    "friction {id} is already resolved; there is nothing to re-home"
                )));
            }
            store.preflight_rehome(id, &params, &edits)?;
            store.update_with_applicability(id, edits, applicability)?;
        }
        store.rehome(id, params)
    }

    /// Workspace tag names and descriptions used to advertise friction inputs.
    pub fn friction_tag_taxonomy(&self) -> Result<Vec<(String, String)>, OrbitError> {
        store_for(self)?.tag_taxonomy()
    }

    /// Resolve the workspace a friction moves into, refusing a target this
    /// runtime cannot write to.
    fn friction_rehome_target(
        &self,
        to_workspace: &str,
    ) -> Result<FrictionRehomeParams, OrbitError> {
        let catalog = self.workspace_catalog().ok_or_else(|| {
            OrbitError::WorkspaceError(
                "friction re-homing needs the workspace registry; run it from a registered workspace"
                    .to_string(),
            )
        })?;
        let target = catalog
            .resolve_scope(&WorkspaceScope::Selectors(vec![to_workspace.to_string()]))?
            .into_iter()
            .next()
            .ok_or_else(|| {
                OrbitError::InvalidInput(format!(
                    "workspace '{to_workspace}' is not registered here"
                ))
            })?;
        let owner = catalog.open(&target)?;
        owner.ensure_coordination_task_write_permitted()?;
        let source_label = match self.base().workspace_runtime_binding() {
            Some(binding) => binding.logical_workspace_id.clone(),
            None => self.base().workspace_id()?,
        };
        Ok(FrictionRehomeParams {
            target_workspace_id: owner.workspace_id()?,
            target_files_root: files_root(owner.base()),
            target_label: target.workspace_id,
            source_label,
            rehomed_at: Utc::now(),
        })
    }
}

/// Friction operations scoped to this runtime's workspace identity.
pub fn store_for(runtime: &Stored) -> Result<WorkspaceFrictions, OrbitError> {
    let _span = tracing::trace_span!(
        target: "orbit.core.friction_store_open",
        "friction_store_open"
    )
    .entered();
    let store = runtime.sqlite_store()?;
    let workspace_id = runtime.base().workspace_id()?;
    let files_root = files_root(runtime.base());
    prepare_workspace_frictions(&store, &workspace_id, &files_root)?;
    WorkspaceFrictions::open(store, workspace_id, files_root)
}

/// Bring one admitted partition's legacy corpus into `runtime`'s store before
/// a read spans it. `files_root` is that partition's own [`files_root`], so
/// the import matches the one its workspace's own reads would run. Returns
/// `false` when legacy reports remain unimported, such as on a read-only
/// store.
pub fn prepare_partition(
    runtime: &Stored,
    workspace_id: &str,
    files_root: &Path,
) -> Result<bool, OrbitError> {
    prepare_workspace_frictions(&runtime.sqlite_store()?, workspace_id, files_root)
}

/// Where this runtime's workspace keeps its legacy reports and tag taxonomy.
pub fn files_root(runtime: &Base) -> PathBuf {
    runtime.data_root().join("frictions")
}
