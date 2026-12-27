//! Store facade: consistent read snapshots (`Store::read`) and IMMEDIATE write
//! transactions (`Store::write`) over the host SQLite driver.

/// Run one change just before a downstream write opens its transaction.
/// The hook is available only to tests that enable `test-support`.
#[cfg(feature = "test-support")]
pub(crate) mod before_write_hook {
    use std::cell::Cell;

    type Hook = Box<dyn FnOnce()>;

    thread_local! {
        static BEFORE_NEXT_WRITE: Cell<Option<Hook>> = const { Cell::new(None) };
    }

    /// Run `operation` with `hook` called once, on this thread, before its
    /// first [`crate::Store::write`] takes the write lock. Whatever `operation`
    /// read earlier is then out of date in a known way, with no second thread.
    /// A hook that never ran is dropped when `operation` ends.
    pub fn with_change_before_next_write<T>(
        hook: impl FnOnce() + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Restore(Option<Hook>);
        impl Drop for Restore {
            fn drop(&mut self) {
                BEFORE_NEXT_WRITE.set(self.0.take());
            }
        }

        let _restore = Restore(BEFORE_NEXT_WRITE.replace(Some(Box::new(hook))));
        operation()
    }

    /// Take the hook before running it, so its own writes do not run it again.
    pub(super) fn run() {
        if let Some(hook) = BEFORE_NEXT_WRITE.take() {
            hook();
        }
    }
}

use orbit_common::OrbitError;
use orbit_common::fs::lock_mode::FootprintLockModes;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::{Connection, TransactionBehavior};
use std::path::Path;

use crate::Store;
use crate::contract::{
    AuditCallKey, AuditEventInsertParams, AuditInvocationFields, AuditReservationParams,
};
use crate::driver::sqlite::host::read_pool::ReadGuard;
use crate::repository::admission_load::AdmissionLoadRepository;
use crate::repository::audit::event::{complete_reserved_at_path, reserve_at_path};
use crate::repository::audit::{
    AuditCallKeyRepository, AuditEventRepository, AuditReservationRepository, AuditStepRepository,
    CallerReportRepository, V2AuditRepository,
};
use crate::repository::automation::AutomationRepository;
use crate::repository::backlog_forecast::BacklogForecastRepository;
use crate::repository::codebase_fact::{AgentFactRepository, CodebaseFactRepository};
use crate::repository::condition::ConditionRepository;
use crate::repository::drain_intent::DrainIntentRepository;
use crate::repository::experiment::{ExperimentAssignmentRepository, ExperimentRepository};
use crate::repository::friction::FrictionRepository;
use crate::repository::incident::IncidentRepository;
use crate::repository::invocation::InvocationRepository;
use crate::repository::job_run::JobRunRepository;
use crate::repository::landed_diff::LandedDiffRepository;
use crate::repository::local_pull::LocalPullRepository;
use crate::repository::notice::NoticeRepository;
use crate::repository::plugin::PluginRepository;
use crate::repository::plugin_load_refusal::PluginLoadRefusalRepository;
use crate::repository::provider_limit::ProviderLimitRepository;
use crate::repository::reliability::ReliabilityRepository;
use crate::repository::resource_usage::{
    ResourceUsageRepository, RunMemoryPressureRepository, WorkerResourceLimitRepository,
};
use crate::repository::retention::RetentionRepository;
use crate::repository::review::ReviewRepository;
use crate::repository::routine::RoutineRepository;
use crate::repository::script_grant::ScriptGrantRepository;
use crate::repository::tool::ToolRepository;

/// One consistent read view of the host store.
///
/// Opens a `BEGIN DEFERRED` transaction on a pooled reader connection (or the
/// in-memory writer connection) so multiple repository queries observe the same
/// snapshot, and rolls it back on drop before returning the connection to the
/// pool.
pub struct Snapshot<'a> {
    conn: ReadGuard<'a>,
}

impl Snapshot<'_> {
    pub(crate) fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Read-only access to command audit-event records in this snapshot.
    pub fn audit_event(&self) -> AuditEventRepository<'_, Self> {
        AuditEventRepository::for_snapshot(self)
    }

    /// Read-only access to audit reservations in this snapshot.
    pub fn audit_reservation(&self) -> AuditReservationRepository<'_, Self> {
        AuditReservationRepository::for_snapshot(self)
    }

    /// Read-only access to the keys callers claimed for their calls, in this
    /// snapshot.
    pub fn audit_call_key(&self) -> AuditCallKeyRepository<'_, Self> {
        AuditCallKeyRepository::for_snapshot(self)
    }

    /// Read-only access to the reports a run's caller made, in this snapshot.
    pub fn caller_report(&self) -> CallerReportRepository<'_, Self> {
        CallerReportRepository::for_snapshot(self)
    }

    /// Read-only access to the commit steps reserved tool calls recorded, in
    /// this snapshot.
    pub fn audit_step(&self) -> AuditStepRepository<'_, Self> {
        AuditStepRepository::for_snapshot(self)
    }

    /// Read-only access to refused plugin loads in this snapshot.
    pub fn plugin_load_refusal(&self) -> PluginLoadRefusalRepository<'_, Self> {
        PluginLoadRefusalRepository::for_snapshot(self)
    }

    /// Read-only access to v2 workflow audit-envelope records in this snapshot.
    pub fn v2_audit(&self) -> V2AuditRepository<'_, Self> {
        V2AuditRepository::for_snapshot(self)
    }

    /// Read-only access to invocation trace and agent-execution records in this snapshot.
    pub fn invocation(&self) -> InvocationRepository<'_, Self> {
        InvocationRepository::for_snapshot(self)
    }

    /// Read-only access to host automation records.
    pub fn automation(&self) -> AutomationRepository<'_, Self> {
        AutomationRepository::for_snapshot(self)
    }

    /// Read-only access to host condition records.
    pub fn condition(&self) -> ConditionRepository<'_, Self> {
        ConditionRepository::for_snapshot(self)
    }

    /// Read-only access to the audit evidence used in incident reports.
    pub fn incident(&self) -> IncidentRepository<'_> {
        IncidentRepository::for_snapshot(self)
    }

    /// Read-only access to host review records.
    pub fn review(&self) -> ReviewRepository<'_, Self> {
        ReviewRepository::for_snapshot(self)
    }

    /// Read-only access to host admission-load records in this snapshot.
    pub fn admission_load(&self) -> AdmissionLoadRepository<'_, Self> {
        AdmissionLoadRepository::for_snapshot(self)
    }

    /// Read-only access to stored agent task-fact cache rows in this snapshot.
    pub fn agent_fact(&self) -> AgentFactRepository<'_, Self> {
        AgentFactRepository::for_snapshot(self)
    }

    /// Read-only access to stored backlog forecast records in this snapshot.
    pub fn backlog_forecast(&self) -> BacklogForecastRepository<'_, Self> {
        BacklogForecastRepository::for_snapshot(self)
    }

    /// Read-only access to stored codebase task-fact cache rows in this snapshot.
    pub fn codebase_fact(&self) -> CodebaseFactRepository<'_, Self> {
        CodebaseFactRepository::for_snapshot(self)
    }

    /// Read-only access to landed-delivery diff stat records in this snapshot.
    pub fn landed_diff(&self) -> LandedDiffRepository<'_, Self> {
        LandedDiffRepository::for_snapshot(self)
    }

    /// Read-only access to workspace-partitioned friction records.
    pub fn friction(&self) -> FrictionRepository<'_, Self> {
        FrictionRepository::for_snapshot(self)
    }

    /// Read-only access to host-local routine records.
    pub fn routine(&self) -> RoutineRepository<'_, Self> {
        RoutineRepository::for_snapshot(self)
    }

    /// Read-only access to fleet notice records in this snapshot.
    pub fn notice(&self) -> NoticeRepository<'_, Self> {
        NoticeRepository::for_snapshot(self)
    }

    /// Read-only access to job runs, their steps, pipeline states, task bindings
    /// and automation action keys in this snapshot.
    pub fn job_run(&self) -> JobRunRepository<'_, Self> {
        JobRunRepository::for_snapshot(self)
    }

    /// Read-only access to local pull admissions in this snapshot.
    pub fn local_pull(&self) -> LocalPullRepository<'_, Self> {
        LocalPullRepository::for_snapshot(self)
    }

    /// Read-only access to workspace drain intents in this snapshot.
    pub fn drain_intent(&self) -> DrainIntentRepository<'_, Self> {
        DrainIntentRepository::for_snapshot(self)
    }

    /// Read-only access to experiment records in this snapshot.
    pub fn experiment(&self) -> ExperimentRepository<'_, Self> {
        ExperimentRepository::for_snapshot(self)
    }

    /// Read-only access to experiment assignments and admissions in this snapshot.
    pub fn experiment_assignment(&self) -> ExperimentAssignmentRepository<'_, Self> {
        ExperimentAssignmentRepository::for_snapshot(self)
    }

    /// Read-only access to this host's provider limits and crew outages in this snapshot.
    pub fn provider_limit(&self) -> ProviderLimitRepository<'_, Self> {
        ProviderLimitRepository::for_snapshot(self)
    }

    /// Read-only access to count-only reliability facts in this snapshot.
    pub fn reliability(&self) -> ReliabilityRepository<'_, Self> {
        ReliabilityRepository::for_snapshot(self)
    }

    /// Read-only access to run and host resource history and admission forecasts in this snapshot.
    pub fn resource_usage(&self) -> ResourceUsageRepository<'_, Self> {
        ResourceUsageRepository::for_snapshot(self)
    }

    /// Read-only access to bounded retention reads and batches in this snapshot.
    pub fn retention(&self) -> RetentionRepository<'_, Self> {
        RetentionRepository::for_snapshot(self)
    }

    /// Read-only access to worker resource-limit breach evidence in this snapshot.
    pub fn worker_resource_limit(&self) -> WorkerResourceLimitRepository<'_, Self> {
        WorkerResourceLimitRepository::for_snapshot(self)
    }

    /// Read-only access to runs stalled on their memory limit in this snapshot.
    pub fn run_memory_pressure(&self) -> RunMemoryPressureRepository<'_, Self> {
        RunMemoryPressureRepository::for_snapshot(self)
    }

    /// Read-only access to host-local installed-plugin records in this snapshot.
    pub fn plugin(&self) -> PluginRepository<'_, Self> {
        PluginRepository::for_snapshot(self)
    }

    /// Read-only access to host-local script grant records in this snapshot.
    pub fn script_grant(&self) -> ScriptGrantRepository<'_, Self> {
        ScriptGrantRepository::for_snapshot(self)
    }

    /// Read-only access to registered tool records in this snapshot.
    pub fn tool(&self) -> ToolRepository<'_, Self> {
        ToolRepository::for_snapshot(self)
    }
}

impl Drop for Snapshot<'_> {
    fn drop(&mut self) {
        let _ = self.conn.execute_batch("ROLLBACK");
    }
}

/// One `IMMEDIATE` write transaction against the host store.
///
/// Created exclusively by [`Store::write`], which commits when the callback
/// returns `Ok` and rolls back on error or unwind. Writing repository methods
/// are available only on repositories obtained from `&Tx`.
pub struct Tx<'a> {
    transaction: &'a crate::StoreTx<'a>,
}

impl Tx<'_> {
    pub(crate) fn connection(&self) -> &Connection {
        self.transaction.connection()
    }

    /// The opening handle's footprint lock modes, which every overlap check
    /// inside this transaction applies.
    pub(crate) fn lock_modes(&self) -> &FootprintLockModes {
        &self.transaction.lock_modes
    }

    /// Read-write access to command audit-event records inside this transaction.
    pub fn audit_event(&self) -> AuditEventRepository<'_, Self> {
        AuditEventRepository::for_tx(self)
    }

    /// Read-write access to audit reservations inside this transaction.
    pub fn audit_reservation(&self) -> AuditReservationRepository<'_, Self> {
        AuditReservationRepository::for_tx(self)
    }

    /// Read-write access to the keys callers claim for their calls, inside
    /// this transaction.
    pub fn audit_call_key(&self) -> AuditCallKeyRepository<'_, Self> {
        AuditCallKeyRepository::for_tx(self)
    }

    /// Read-write access to the reports a run's caller made, inside this
    /// transaction.
    pub fn caller_report(&self) -> CallerReportRepository<'_, Self> {
        CallerReportRepository::for_tx(self)
    }

    /// Read-write access to reserved tool calls' commit steps and the owner's
    /// resolution of an unresolved call, inside this transaction.
    pub fn audit_step(&self) -> AuditStepRepository<'_, Self> {
        AuditStepRepository::for_tx(self)
    }

    /// Read-write access to refused plugin loads inside this transaction.
    pub fn plugin_load_refusal(&self) -> PluginLoadRefusalRepository<'_, Self> {
        PluginLoadRefusalRepository::for_tx(self)
    }

    /// Read-write access to v2 workflow audit-envelope records inside this transaction.
    pub fn v2_audit(&self) -> V2AuditRepository<'_, Self> {
        V2AuditRepository::for_tx(self)
    }

    /// Read-write access to invocation trace and agent-execution records inside this transaction.
    pub fn invocation(&self) -> InvocationRepository<'_, Self> {
        InvocationRepository::for_tx(self)
    }

    /// Read-write access to host admission-load records inside this transaction.
    pub fn admission_load(&self) -> AdmissionLoadRepository<'_, Self> {
        AdmissionLoadRepository::for_tx(self)
    }

    /// Access host automation records in this write transaction.
    pub fn automation(&self) -> AutomationRepository<'_, Self> {
        AutomationRepository::for_tx(self)
    }

    /// Access host condition records in this write transaction.
    pub fn condition(&self) -> ConditionRepository<'_, Self> {
        ConditionRepository::for_tx(self)
    }

    /// Access host review records in this write transaction.
    pub fn review(&self) -> ReviewRepository<'_, Self> {
        ReviewRepository::for_tx(self)
    }

    /// Read-write access to stored agent task-fact cache rows inside this
    /// transaction.
    pub fn agent_fact(&self) -> AgentFactRepository<'_, Self> {
        AgentFactRepository::for_tx(self)
    }

    /// Read-write access to stored backlog forecast records inside this
    /// transaction.
    pub fn backlog_forecast(&self) -> BacklogForecastRepository<'_, Self> {
        BacklogForecastRepository::for_tx(self)
    }

    /// Read-write access to stored codebase task-fact cache rows inside this
    /// transaction.
    pub fn codebase_fact(&self) -> CodebaseFactRepository<'_, Self> {
        CodebaseFactRepository::for_tx(self)
    }

    /// Read-write access to landed-delivery diff stat records inside this
    /// transaction.
    pub fn landed_diff(&self) -> LandedDiffRepository<'_, Self> {
        LandedDiffRepository::for_tx(self)
    }

    /// Access to workspace-partitioned friction records inside this transaction.
    pub fn friction(&self) -> FrictionRepository<'_, Self> {
        FrictionRepository::for_tx(self)
    }

    /// Access to host-local routine records inside this transaction.
    pub fn routine(&self) -> RoutineRepository<'_, Self> {
        RoutineRepository::for_tx(self)
    }

    /// Read-write access to fleet notice records inside this transaction.
    pub fn notice(&self) -> NoticeRepository<'_, Self> {
        NoticeRepository::for_tx(self)
    }

    /// Read-write access to job runs, their steps, pipeline states, task bindings
    /// and automation action keys inside this transaction.
    pub fn job_run(&self) -> JobRunRepository<'_, Self> {
        JobRunRepository::for_tx(self)
    }

    /// Read-write access to local pull admissions inside this transaction.
    pub fn local_pull(&self) -> LocalPullRepository<'_, Self> {
        LocalPullRepository::for_tx(self)
    }

    /// Read-write access to workspace drain intents inside this transaction.
    pub fn drain_intent(&self) -> DrainIntentRepository<'_, Self> {
        DrainIntentRepository::for_tx(self)
    }

    /// Read-write access to experiment records inside this transaction.
    pub fn experiment(&self) -> ExperimentRepository<'_, Self> {
        ExperimentRepository::for_tx(self)
    }

    /// Read-write access to experiment assignments and admissions inside this transaction.
    pub fn experiment_assignment(&self) -> ExperimentAssignmentRepository<'_, Self> {
        ExperimentAssignmentRepository::for_tx(self)
    }

    /// Read-write access to this host's provider limits and crew outages inside this transaction.
    pub fn provider_limit(&self) -> ProviderLimitRepository<'_, Self> {
        ProviderLimitRepository::for_tx(self)
    }

    /// Access to count-only reliability facts inside this transaction.
    pub fn reliability(&self) -> ReliabilityRepository<'_, Self> {
        ReliabilityRepository::for_tx(self)
    }

    /// Read-write access to run and host resource history and admission forecasts inside this transaction.
    pub fn resource_usage(&self) -> ResourceUsageRepository<'_, Self> {
        ResourceUsageRepository::for_tx(self)
    }

    /// Read-write access to bounded retention reads and batches inside this transaction.
    pub fn retention(&self) -> RetentionRepository<'_, Self> {
        RetentionRepository::for_tx(self)
    }

    /// Read-write access to worker resource-limit breach evidence inside this transaction.
    pub fn worker_resource_limit(&self) -> WorkerResourceLimitRepository<'_, Self> {
        WorkerResourceLimitRepository::for_tx(self)
    }

    /// Read-write access to runs stalled on their memory limit inside this transaction.
    pub fn run_memory_pressure(&self) -> RunMemoryPressureRepository<'_, Self> {
        RunMemoryPressureRepository::for_tx(self)
    }

    /// Read-write access to host-local installed-plugin records inside this transaction.
    pub fn plugin(&self) -> PluginRepository<'_, Self> {
        PluginRepository::for_tx(self)
    }

    /// Read-write access to host-local script grant records inside this transaction.
    pub fn script_grant(&self) -> ScriptGrantRepository<'_, Self> {
        ScriptGrantRepository::for_tx(self)
    }

    /// Read-write access to registered tool records inside this transaction.
    pub fn tool(&self) -> ToolRepository<'_, Self> {
        ToolRepository::for_tx(self)
    }
}

impl Store {
    /// Append one audit row at `path` outside [`Store::write`].
    ///
    /// Named second write path for audit lines that cannot share an ordinary
    /// writable [`Store`] handle or must survive independently of an outer
    /// command: foreign-generation read-only readers (`is_write_free`) hold a
    /// read-only handle and must record CLI/tool telemetry without widening
    /// state access or running migrations, and checkout-rebind recovery appends
    /// its audit line directly without opening the full store. Opens a narrow
    /// `NOFOLLOW` connection, checks `current_schema_version == SUPPORTED_SCHEMA_VERSION`,
    /// and commits in its own `IMMEDIATE` transaction.
    pub fn append_audit_event_at_path(
        path: &Path,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        crate::repository::audit::event::append_at_path(path, params, invocation)
    }

    /// Record a mutating tool call's audit reservation at `path` through the
    /// narrow connection of [`Store::append_audit_event_at_path`], for the
    /// same callers, claiming `call_key` for it in the same transaction.
    pub fn reserve_audit_at_path(
        path: &Path,
        reservation: &AuditReservationParams,
        call_key: Option<&AuditCallKey>,
    ) -> Result<(), OrbitError> {
        reserve_at_path(path, reservation, call_key)
    }

    /// Append a reserved call's audit row and delete its reservation at
    /// `path` in one transaction, through the narrow connection of
    /// [`Store::append_audit_event_at_path`].
    pub fn complete_reserved_audit_at_path(
        path: &Path,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        complete_reserved_at_path(path, params, invocation)
    }

    /// Open one consistent read view (`BEGIN DEFERRED`) over the host store.
    ///
    /// File-backed stores use the read-only connection pool (`query_only=ON`),
    /// and one thread may hold several snapshots.
    ///
    /// In-memory stores have one connection, which a [`Snapshot`] holds until
    /// it is dropped. There a thread must not open a second snapshot, or open
    /// one inside [`Store::write`]: the call returns an error. A temporary
    /// lives to the end of its expression, so two `store.read()?` in one tuple
    /// or call are nested; read into a `let` first, or share one snapshot.
    /// Another thread's read waits its turn. A read-only open that keeps to
    /// one connection follows the same rule.
    pub fn read(&self) -> Result<Snapshot<'_>, OrbitError> {
        let conn = self.read_connection()?;
        conn.execute_batch("BEGIN DEFERRED")
            .map_err(sqlite_store_error)?;
        Ok(Snapshot { conn })
    }

    /// [`Self::read`] whose view is fixed before this returns.
    ///
    /// A deferred transaction takes its view at its first read, so a snapshot
    /// opened under a lock and first read after it would see commits made in
    /// between. This one reads once, so the caller may release the lock.
    pub(crate) fn read_pinned(&self) -> Result<Snapshot<'_>, OrbitError> {
        let snapshot = self.read()?;
        snapshot
            .connection()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_schema)",
                [],
                |_| Ok(()),
            )
            .map_err(sqlite_store_error)?;
        Ok(snapshot)
    }

    /// Execute `op` inside one `IMMEDIATE` write transaction.
    ///
    /// Commits when `op` returns `Ok`, rolls back on `Err` or unwind, and
    /// refuses writes on forward-compatible read-only handles. This is the
    /// only place a [`Tx`] is created. A reserved tool call's step names
    /// the code that called this.
    #[track_caller]
    pub fn write<T, F>(&self, op: F) -> Result<T, OrbitError>
    where
        F: FnOnce(&Tx<'_>) -> Result<T, OrbitError>,
    {
        #[cfg(feature = "test-support")]
        before_write_hook::run();
        self.with_transaction_behavior(TransactionBehavior::Immediate, |store_tx| {
            let tx = Tx {
                transaction: store_tx,
            };
            op(&tx)
        })
    }

    /// The file this store opened, for a diagnostic that names it; `None`
    /// for an in-memory store or when SQLite cannot say.
    pub fn database_path(&self) -> Option<std::path::PathBuf> {
        self.task_commit_database_path().ok()
    }
}
