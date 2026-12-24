//! Routines [ORB-10021]: Orbit as the constellation's single scheduler.
//!
//! A routine is a durable YAML definition of recurring work — a cron trigger,
//! a catalog target, and a retry/overlap policy — living under
//! `.orbit/routines/` in a registered owner checkout. That directory is
//! per-user state, not a repository artifact. The stateless
//! [`run_sweep`](super::run_sweep) pass, invoked every minute by the OS clock
//! (see [`orbit_clock`]), fires whatever is due on this host through the existing
//! v2 run machinery. Every owner checkout is an independent schedule; a
//! replica checkout schedules only host-local worktree GC [ORB-14173] and
//! store GC [ORB-16354] (design in `docs/design/routines/`).

use orbit_common::OrbitError;
use orbit_store::Store;
use std::path::Path;

use crate::unit::store_opener::StoreOpener;

/// Who this machine is, as reported by routine status and sweep output.
/// Routine eligibility no longer consults it: it identifies the machine whose
/// store and clock a pass acted on, for display and audit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineMachineIdentity {
    /// Stable machine identity (`machine.id`).
    pub machine_id: String,
    /// Operator-facing machine name (`machine.name`).
    pub machine_name: String,
}

/// Inputs for opening the host scheduler store after admission.
#[derive(Clone, Copy)]
pub struct RoutineStore<'a> {
    /// The snapshot the caller used for registry selection.
    pub env: &'a orbit_common::EnvSnapshot,
    /// The database opener supplied by composition.
    pub opener: StoreOpener,
    /// The root holding the host configuration.
    pub global_root: &'a Path,
}

impl RoutineStore<'_> {
    /// Create and migrate the host scheduler store during `orbit init`.
    pub fn ensure(self) -> Result<(), OrbitError> {
        self.open().map(|_| ())
    }

    pub(super) fn open(self) -> Result<Store, OrbitError> {
        self.opener.open(&self.database()?)
    }

    /// Read-only projections must never create or migrate the scheduler store.
    pub(super) fn open_existing(self) -> Result<Store, OrbitError> {
        let database = self.database()?;
        if !database.exists() {
            return Err(OrbitError::InvalidInput(format!(
                "routine scheduler store {} does not exist; run `orbit init` on this machine to create it",
                database.display()
            )));
        }
        self.opener.open_read_only(&database)
    }

    fn database(self) -> Result<std::path::PathBuf, OrbitError> {
        orbit_config::resolved_audit_db_path(
            self.env,
            &orbit_config::ConfigRoots::global_only(self.global_root),
        )
    }
}

/// This host's routine circuit breakers in its scheduler store, keyed by
/// routine name.
pub(crate) fn host_routine_breakers(
    store: &Store,
) -> Result<
    std::collections::BTreeMap<String, orbit_store::contract::RoutineBreakerRecord>,
    OrbitError,
> {
    store.read()?.routine().breakers()
}

/// Move this host's routine breaker and fire rows from workspace `old_name` to
/// `new_name`, so tripped breakers keep reporting under the renamed workspace.
/// A host with no scheduler store has no rows and nothing to move.
pub(crate) fn rename_host_routine_source(
    opener: StoreOpener,
    env: &orbit_common::EnvSnapshot,
    global_root: &Path,
    old_name: &str,
    new_name: &str,
) -> Result<(), OrbitError> {
    let database = orbit_config::resolved_audit_db_path(
        env,
        &orbit_config::ConfigRoots::global_only(global_root),
    )?;
    if !database.exists() {
        return Ok(());
    }
    let store = opener.open(&database)?;
    store.write(|tx| tx.routine().rename_source_workspace(old_name, new_name))?;
    Ok(())
}
