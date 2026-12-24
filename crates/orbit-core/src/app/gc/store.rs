//! Retention for the host store: audit rows and unreferenced audit blobs
//! (`orbit gc audit`, which first resolves held audit reservations: it
//! clears one whose row exists and marks one unresolved when its process
//! ended), the pipeline state of old terminal runs with the
//! host's per-minute resource history, admission forecasts and stored
//! backlog forecasts (`orbit gc runs`), and applied task commit journal
//! rows (`orbit gc journal`).
//!
//! Each plans by default and deletes only when asked. Deletes run in batches of
//! [`RETENTION_BATCH_ROWS`], each its own short write transaction, with a
//! pause between them so other writers are not starved while a long history
//! is pruned. Busy batches retry for up to a minute, releasing the connection
//! between attempts. Neither runs `VACUUM`: freed pages stay on the freelist, which
//! each report shows.

use chrono::{DateTime, Utc};
use orbit_common::storage::blob_sweep::{self, AuditBlobRoot, SweepEntry, SweepOutcome};
use orbit_store::contract::{
    AuditRetentionTable, BacklogForecastKeep, JournalRetentionCandidates, ResourceHistoryKeep,
    ResourceMinutesTable, RetentionIdSource, RetentionSelection, RetentionWorkspaceScope,
    StoreSpace,
};
use orbit_store::{Store, visit_blob_reference_text};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime};

use crate::OrbitError;
use crate::runtime::Base;
use crate::runtime::Stored;
use crate::runtime::audit::reservation::AuditReservationPass;
use crate::runtime::host_resource::accuracy::ACCURACY_FORECASTS_KEPT;
use crate::runtime::host_resource::profile::RESOURCE_HISTORY_DELIVERIES_PER_KEY;

/// Rows one retention write transaction deletes or archives at most.
const RETENTION_BATCH_ROWS: usize = 1_000;

/// Pause between batches, so a queued writer gets the lock.
const BATCH_PAUSE: Duration = Duration::from_millis(20);

/// Contention window for one retention write, including SQLite's own busy waits.
const BATCH_BUSY_WINDOW: Duration = Duration::from_secs(60);

/// Per-minute run and host resource history, and the admission forecasts
/// checked against it, are kept at least this long. Older rows stay while
/// they belong to the newest deliveries of their profile key or the newest
/// forecasts ([`ResourceHistoryKeep`]), so a break never empties the history
/// profiles and the accuracy report read.
pub const RESOURCE_MINUTES_RETENTION_DAYS: u32 = 30;

/// Days after a task commit is applied before its journal row may be
/// deleted. Recovery never reads an applied journal row, so the window only
/// keeps recent commit decisions for diagnosis; at about 600 rows of about
/// 80 KB a day, 60 days would let the table pass 2.5 GiB before anything went.
///
/// The former `retention.journal_days` default, fixed when the key was removed [ORB-22808].
pub const JOURNAL_RETENTION_DAYS: u32 = 14;

/// Days a stored backlog forecast is kept. Scoring and the residual
/// correction read the newest stored rows and the 90-day observation window
/// behind them (a forecast scores only tasks done within 90 days of it), so
/// the window never drops below that horizon.
pub const BACKLOG_FORECAST_RETENTION_DAYS: u32 = 90;

/// Newest stored backlog forecasts each workspace always keeps, whatever
/// their age, so a workspace idle past the cutoff never empties what scoring
/// reads. Matches the newest rows the scoring pass loads.
pub const BACKLOG_FORECAST_KEPT_NEWEST: usize = 60;

/// Newest mature stored backlog forecasts (at least
/// [`BACKLOG_FORECAST_RETENTION_DAYS`] old) each workspace keeps per model
/// version, whatever the newest rows hold. Matches the per-version sample
/// live calibration reads, which the newest rows alone never cover once a
/// workspace has stored more than [`BACKLOG_FORECAST_KEPT_NEWEST`] younger
/// ones.
const BACKLOG_FORECAST_KEPT_MATURE_PER_VERSION: usize = 60;

/// A blob written or reused this recently is never swept, whatever the
/// reference scan saw: it covers a write published while the scan ran.
const BLOB_GRACE: Duration = Duration::from_secs(24 * 60 * 60);

/// Rows a cutoff selects in one table, and how many an apply removed.
#[derive(Debug, Clone, Serialize)]
pub struct RetentionTableReport {
    pub table: &'static str,
    /// `host` for the command audit, `workspace` for workspace-keyed tables.
    pub scope: &'static str,
    pub rows: u64,
    pub bytes: u64,
    pub rows_removed: u64,
}

/// One audit blob root: what is stored, what nothing names, and what an apply
/// removed.
#[derive(Debug, Clone, Default, Serialize)]
pub struct BlobSweepReport {
    pub root: String,
    pub blobs: u64,
    pub bytes: u64,
    /// Blobs no remaining row and no pending marker names.
    pub unreferenced: u64,
    pub unreferenced_bytes: u64,
    /// Blobs a pending marker protects: written, not yet named by a row.
    pub pending: u64,
    /// Blobs written or reused inside the grace window.
    pub recent: u64,
    /// Markers older than the audit cutoff, left by writes never published.
    pub stale_markers: u64,
    pub removed: u64,
    pub removed_bytes: u64,
    /// Candidates a writer claimed between the scan and their removal.
    pub retained_at_removal: u64,
    pub markers_removed: u64,
}

/// Page accounting of the store file after the command.
#[derive(Debug, Clone, Serialize)]
pub struct StoreSpaceReport {
    pub file_bytes: u64,
    pub freelist_pages: u64,
    /// Bytes deleted rows freed inside the file. Only `VACUUM` returns them
    /// to the filesystem.
    pub freelist_bytes: u64,
}

impl From<StoreSpace> for StoreSpaceReport {
    fn from(space: StoreSpace) -> Self {
        Self {
            file_bytes: space.page_size.saturating_mul(space.page_count),
            freelist_pages: space.freelist_pages,
            freelist_bytes: space.page_size.saturating_mul(space.freelist_pages),
        }
    }
}

/// Write-batch accounting for an apply.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct BatchReport {
    pub batches: u64,
    /// The longest single write transaction.
    pub max_batch_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditGcReport {
    pub apply: bool,
    pub retention_days: u32,
    pub cutoff: DateTime<Utc>,
    /// What this apply's pass over held audit reservations changed. A
    /// reservation is never deleted by the cutoff and never becomes a row.
    pub reservations: AuditReservationPass,
    pub tables: Vec<RetentionTableReport>,
    pub blobs: BlobSweepReport,
    pub writes: BatchReport,
    pub store: StoreSpaceReport,
}

/// Resource history rows past [`RESOURCE_MINUTES_RETENTION_DAYS`] in one
/// host-wide table, and how many an apply removed.
#[derive(Debug, Clone, Serialize)]
pub struct ResourceMinutesRetentionReport {
    pub table: &'static str,
    pub retention_days: u32,
    /// Older rows stay while they belong to this many newest deliveries of
    /// each profile key (run minutes) or newest forecasts (forecasts and the
    /// host minutes they pair with).
    pub kept_newest: usize,
    pub rows: u64,
    pub rows_removed: u64,
}

/// Stored backlog forecasts older than [`BACKLOG_FORECAST_RETENTION_DAYS`]
/// in one workspace, and how many an apply removed. Each workspace always
/// keeps its newest [`BACKLOG_FORECAST_KEPT_NEWEST`] rows and its newest
/// 60 mature rows per model version.
#[derive(Debug, Clone, Serialize)]
pub struct BacklogForecastRetentionReport {
    pub table: &'static str,
    pub retention_days: u32,
    /// Newest rows per workspace that are kept whatever their age.
    pub kept_newest: usize,
    pub rows: u64,
    pub bytes: u64,
    pub rows_removed: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunGcReport {
    pub apply: bool,
    pub retention_days: u32,
    pub cutoff: DateTime<Utc>,
    /// Terminal runs past the cutoff that still keep pipeline state.
    pub runs: u64,
    pub state_bytes: u64,
    pub runs_archived: u64,
    /// The host's per-minute resource history and admission forecasts, pruned
    /// on their own fixed window.
    pub resource_minutes: Vec<ResourceMinutesRetentionReport>,
    /// Stored backlog forecasts past their own fixed window.
    pub backlog_forecasts: BacklogForecastRetentionReport,
    pub writes: BatchReport,
    pub store: StoreSpaceReport,
}

#[derive(Debug, Clone, Serialize)]
pub struct JournalGcReport {
    pub apply: bool,
    pub retention_days: u32,
    pub cutoff: DateTime<Utc>,
    /// Applied journal rows settled before the cutoff, less each task's
    /// newest applied row.
    pub rows: u64,
    pub bytes: u64,
    pub rows_removed: u64,
    /// The read that selected the rows. It holds no write lock; each delete
    /// batch names its rows by primary key.
    pub selection_ms: u64,
    pub writes: BatchReport,
    pub store: StoreSpaceReport,
}

/// What retention could reclaim now, measured without the blob reference scan
/// so `orbit doctor` stays cheap.
#[derive(Debug, Clone, Serialize)]
pub struct StoreRetentionOverview {
    pub audit_days: u32,
    pub runs_days: u32,
    pub audit_rows: u64,
    pub audit_bytes: u64,
    pub run_states: u64,
    pub run_state_bytes: u64,
    pub journal_rows: u64,
    pub journal_bytes: u64,
    pub journal_days: u32,
    pub workspace_payload_bytes: u64,
    /// Host-wide payload estimate using this workspace's retention windows.
    pub host_candidate_bytes: u64,
    pub host_recent_payload_bytes: u64,
    pub largest_objects: Vec<(String, u64)>,
    pub blob_bytes: u64,
    /// Blobs older than the audit cutoff that no pending marker protects: an
    /// upper bound on what the sweep removes, since a newer row may still
    /// name one.
    pub blob_bytes_past_cutoff: u64,
    pub store: StoreSpaceReport,
}

/// The configured retention windows.
struct RetentionDays {
    audit: u32,
    runs: u32,
    journal: u32,
}

/// One workspace plus the unregistered partitions this pass may also touch.
/// `legacy_ids` is `None` when those partitions could not be confirmed, which
/// keeps the pass on this workspace alone.
struct RetentionPass {
    workspace_id: String,
    legacy_ids: Option<Vec<String>>,
}

fn retention_days(rt: &Base) -> Result<RetentionDays, OrbitError> {
    let config = orbit_config::ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &orbit_config::ConfigRoots::new(rt.global_root(), rt.shared_root()),
    )?;
    Ok(RetentionDays {
        audit: config.snapshot.retention_audit_days,
        runs: config.snapshot.retention_runs_days,
        journal: JOURNAL_RETENTION_DAYS,
    })
}

/// Partitions this pass may touch. Legacy ids are the stored ids absent
/// from the registered set; resolving them once keeps each batch on the
/// `(workspace_id, time)` index. When the registry is missing or a
/// checkout's partition id cannot be confirmed, legacy ids stay `None`
/// and only this workspace is selected.
fn retention_pass(rt: &Stored, source: RetentionIdSource) -> Result<RetentionPass, OrbitError> {
    let workspace_id = rt.base().workspace_id()?;
    let Some(registered) = registered_workspace_ids(rt.base())? else {
        return Ok(RetentionPass {
            workspace_id,
            legacy_ids: None,
        });
    };
    let stored = rt
        .sqlite_store()?
        .read()?
        .retention()
        .workspace_ids(source)?;
    let legacy_ids = stored
        .into_iter()
        .filter(|id| id != &workspace_id && !registered.contains(id))
        .collect();
    Ok(RetentionPass {
        workspace_id,
        legacy_ids: Some(legacy_ids),
    })
}

/// Plan, or with `apply` perform, audit retention: rows of the command
/// audit and of this workspace's run audit, plus run-audit rows of
/// workspace ids that are no longer registered, older than the cutoff,
/// then the blobs under this workspace's audit root that nothing names.
/// Another registered workspace keeps its own window. `retention_days`
/// overrides `retention.audit_days`.
pub fn gc_audit(
    rt: &Stored,
    apply: bool,
    retention_days: Option<u32>,
) -> Result<AuditGcReport, OrbitError> {
    let days = resolve_override(retention_days, self::retention_days(rt.base())?.audit)?;
    let cutoff = cutoff_for(days)?;
    let store = rt.sqlite_store()?;
    let pass = retention_pass(rt, RetentionIdSource::RunAudit)?;
    let workspace_scope = RetentionWorkspaceScope {
        workspace_id: &pass.workspace_id,
        legacy_ids: pass.legacy_ids.as_deref(),
    };
    // Held audit reservations are resolved, not retained: the cutoff below
    // applies to rows only.
    let reservations = if apply {
        rt.resolve_audit_reservations()?
    } else {
        AuditReservationPass::default()
    };
    let mut writes = BatchReport::default();
    let mut tables = Vec::new();
    for (table, scope_name) in [
        (AuditRetentionTable::Command, "host"),
        (AuditRetentionTable::Run, "workspace"),
        (AuditRetentionTable::CallerReport, "host"),
    ] {
        let RetentionSelection { rows, bytes } =
            store
                .read()?
                .retention()
                .audit_selection(table, workspace_scope, cutoff)?;
        let rows_removed = if apply && rows > 0 {
            run_batches(&mut writes, || {
                store.write(|tx| {
                    tx.retention().delete_audit_batch(
                        table,
                        workspace_scope,
                        cutoff,
                        RETENTION_BATCH_ROWS,
                    )
                })
            })?
        } else {
            0
        };
        tables.push(RetentionTableReport {
            table: table.table_name(),
            scope: scope_name,
            rows,
            bytes,
            rows_removed,
        });
    }
    if apply {
        // Ended plugin load refusals go once per pass, not with the audit
        // batches above, so a pass whose audit rows all sit inside the
        // cutoff still prunes them. The write retries lock contention as the
        // batches do, but it is not an audit batch, so `writes` leaves it out.
        retry_lock_busy(|| store.write(|tx| tx.retention().delete_ended_refusals_before(cutoff)))?;
        // The steps the task registry and the recovery authority keep go
        // with their calls' final rows, pruned above.
        rt.prune_store_audit_steps(&cutoff)?;
    }
    let blobs = sweep_audit_blobs(rt.base(), &store, apply, workspace_scope, cutoff)?;
    Ok(AuditGcReport {
        apply,
        retention_days: days,
        cutoff,
        reservations,
        tables,
        blobs,
        writes,
        store: store.read()?.retention().space()?.into(),
    })
}

/// Plan, or with `apply` perform, run retention: drop the pipeline state
/// of this workspace's terminal runs, and of unregistered workspace ids,
/// that finished before the cutoff, and stamp their `archived_at`.
/// Another registered workspace keeps its own window. Run rows and steps
/// stay with the durable commit outcome, so run history and succeeded
/// candidate durations keep working. `retention_days` overrides
/// `retention.runs_days`; both require at least 30 days for reliability
/// dedupe and forecast-accuracy limiter shares. The host's per-minute resource
/// history and admission forecasts older than
/// [`RESOURCE_MINUTES_RETENTION_DAYS`] go in the same pass, except the
/// newest deliveries of each profile key and the newest forecasts, as do
/// stored backlog forecasts older than [`BACKLOG_FORECAST_RETENTION_DAYS`],
/// except each workspace's newest [`BACKLOG_FORECAST_KEPT_NEWEST`] rows and
/// its newest 60 mature rows per model version.
pub fn gc_runs(
    rt: &Stored,
    apply: bool,
    retention_days: Option<u32>,
) -> Result<RunGcReport, OrbitError> {
    let days = match retention_days {
        Some(days) => days,
        None => self::retention_days(rt.base())?.runs,
    };
    if days < 30 {
        return Err(OrbitError::InvalidInput(
            "run retention must be at least 30 days: Reliability Pipeline echo dedupe and \
             forecast-accuracy per-drain limiter shares require 30 days of run state"
                .to_string(),
        ));
    }
    let cutoff = cutoff_for(days)?;
    let store = rt.sqlite_store()?;
    let pass = retention_pass(rt, RetentionIdSource::JobRuns)?;
    let workspace_scope = RetentionWorkspaceScope {
        workspace_id: &pass.workspace_id,
        legacy_ids: pass.legacy_ids.as_deref(),
    };
    let RetentionSelection { rows, bytes } = store
        .read()?
        .retention()
        .run_state_selection(workspace_scope, cutoff)?;
    let mut writes = BatchReport::default();
    let runs_archived = if apply && rows > 0 {
        let archived_at = Utc::now();
        run_batches(&mut writes, || {
            store.write(|tx| {
                tx.retention().archive_run_states(
                    workspace_scope,
                    cutoff,
                    archived_at,
                    RETENTION_BATCH_ROWS,
                )
            })
        })?
    } else {
        0
    };
    let resource_cutoff = cutoff_for(RESOURCE_MINUTES_RETENTION_DAYS)?;
    let keep = ResourceHistoryKeep {
        deliveries_per_key: usize::try_from(orbit_config::AUTO_CONCURRENCY_PROFILE_WINDOW)
            .unwrap_or(usize::MAX)
            .max(RESOURCE_HISTORY_DELIVERIES_PER_KEY),
        forecasts: ACCURACY_FORECASTS_KEPT,
    };
    let mut resource_minutes = Vec::new();
    for table in [
        ResourceMinutesTable::Run,
        ResourceMinutesTable::Host,
        ResourceMinutesTable::AdmissionForecast,
    ] {
        // Rank once, without the writer lock. Repeating the ranking in
        // every DELETE made a large history monopolize the host store.
        let candidates = store.read()?.resource_usage().retention_candidates(
            table,
            resource_cutoff,
            keep,
            usize::MAX,
        )?;
        let rows = candidates.len() as u64;
        let mut rows_removed = 0;
        if apply {
            for (index, batch) in candidates.chunks(RETENTION_BATCH_ROWS).enumerate() {
                if index > 0 {
                    std::thread::sleep(BATCH_PAUSE);
                }
                rows_removed += timed_batch(&mut writes, || {
                    store.write(|tx| tx.resource_usage().delete_retention_rows(table, batch))
                })? as u64;
            }
        }
        resource_minutes.push(ResourceMinutesRetentionReport {
            table: table.table_name(),
            retention_days: RESOURCE_MINUTES_RETENTION_DAYS,
            kept_newest: match table {
                ResourceMinutesTable::Run => keep.deliveries_per_key,
                ResourceMinutesTable::Host | ResourceMinutesTable::AdmissionForecast => {
                    keep.forecasts
                }
            },
            rows,
            rows_removed,
        });
    }
    let forecast_cutoff = cutoff_for(BACKLOG_FORECAST_RETENTION_DAYS)?;
    let forecast_keep = BacklogForecastKeep {
        newest: BACKLOG_FORECAST_KEPT_NEWEST,
        mature_per_version: BACKLOG_FORECAST_KEPT_MATURE_PER_VERSION,
    };
    let forecast_pass = retention_pass(rt, RetentionIdSource::BacklogForecast)?;
    let forecast_scope = RetentionWorkspaceScope {
        workspace_id: &forecast_pass.workspace_id,
        legacy_ids: forecast_pass.legacy_ids.as_deref(),
    };
    // Rank once, by a read, so no write transaction ranks or sorts the
    // partition; each batch below deletes by primary key.
    let forecast_candidates = store.read()?.retention().backlog_forecast_candidates(
        forecast_scope,
        forecast_cutoff,
        forecast_keep,
    )?;
    let forecast_rows = forecast_candidates.keys.len() as u64;
    let forecast_bytes = forecast_candidates.bytes;
    let mut forecast_removed = 0;
    if apply {
        for (index, batch) in forecast_candidates
            .keys
            .chunks(RETENTION_BATCH_ROWS)
            .enumerate()
        {
            if index > 0 {
                std::thread::sleep(BATCH_PAUSE);
            }
            forecast_removed += timed_batch(&mut writes, || {
                store.write(|tx| tx.retention().delete_backlog_forecast_rows(batch))
            })? as u64;
        }
    }
    Ok(RunGcReport {
        apply,
        retention_days: days,
        cutoff,
        runs: rows,
        state_bytes: bytes,
        runs_archived,
        resource_minutes,
        backlog_forecasts: BacklogForecastRetentionReport {
            table: "backlog_forecasts",
            retention_days: BACKLOG_FORECAST_RETENTION_DAYS,
            kept_newest: BACKLOG_FORECAST_KEPT_NEWEST,
            rows: forecast_rows,
            bytes: forecast_bytes,
            rows_removed: forecast_removed,
        },
        writes,
        store: store.read()?.retention().space()?.into(),
    })
}

/// Plan, or with `apply` perform, journal retention: delete this
/// workspace's applied task commit journal rows, and those of
/// unregistered workspace ids, settled before the cutoff, keeping each
/// task's newest applied row. Recovery replays only prepared and
/// committed rows, which are never selected; aborted rows stay too.
/// Another registered workspace keeps its own window. The rows are
/// selected once, by a read, then deleted by primary key in batches of
/// `RETENTION_BATCH_ROWS`, so no write transaction scans the table.
/// `retention_days` overrides `JOURNAL_RETENTION_DAYS`.
pub fn gc_journal(
    rt: &Stored,
    apply: bool,
    retention_days: Option<u32>,
) -> Result<JournalGcReport, OrbitError> {
    let days = resolve_override(retention_days, self::retention_days(rt.base())?.journal)?;
    let cutoff = cutoff_for(days)?;
    let store = rt.sqlite_store()?;
    let pass = retention_pass(rt, RetentionIdSource::CommitJournal)?;
    let workspace_scope = RetentionWorkspaceScope {
        workspace_id: &pass.workspace_id,
        legacy_ids: pass.legacy_ids.as_deref(),
    };
    let started = Instant::now();
    let JournalRetentionCandidates { journal_ids, bytes } = store
        .read()?
        .retention()
        .journal_candidates(workspace_scope, cutoff)?;
    let selection_ms = elapsed_ms(started);
    let mut writes = BatchReport::default();
    let mut rows_removed = 0;
    if apply {
        for (index, batch) in journal_ids.chunks(RETENTION_BATCH_ROWS).enumerate() {
            if index > 0 {
                std::thread::sleep(BATCH_PAUSE);
            }
            rows_removed += timed_batch(&mut writes, || {
                store.write(|tx| tx.retention().delete_applied_journal_rows(batch))
            })? as u64;
        }
    }
    Ok(JournalGcReport {
        apply,
        retention_days: days,
        cutoff,
        rows: journal_ids.len() as u64,
        bytes,
        rows_removed,
        selection_ms,
        writes,
        store: store.read()?.retention().space()?.into(),
    })
}

/// Reclaimable audit, run-state and blob bytes under the configured
/// windows, without scanning blob references.
pub fn store_retention_overview(rt: &Stored) -> Result<StoreRetentionOverview, OrbitError> {
    let days = retention_days(rt.base())?;
    let audit_cutoff = cutoff_for(days.audit)?;
    let store = rt.sqlite_store()?;
    let audit_pass = retention_pass(rt, RetentionIdSource::RunAudit)?;
    let audit_scope = RetentionWorkspaceScope {
        workspace_id: &audit_pass.workspace_id,
        legacy_ids: audit_pass.legacy_ids.as_deref(),
    };
    let mut audit_rows = 0;
    let mut audit_bytes = 0;
    for table in [
        AuditRetentionTable::Command,
        AuditRetentionTable::Run,
        AuditRetentionTable::CallerReport,
    ] {
        let selection =
            store
                .read()?
                .retention()
                .audit_selection(table, audit_scope, audit_cutoff)?;
        audit_rows += selection.rows;
        audit_bytes += selection.bytes;
    }
    let run_pass = retention_pass(rt, RetentionIdSource::JobRuns)?;
    let runs = store.read()?.retention().run_state_selection(
        RetentionWorkspaceScope {
            workspace_id: &run_pass.workspace_id,
            legacy_ids: run_pass.legacy_ids.as_deref(),
        },
        cutoff_for(days.runs)?,
    )?;
    let journal_pass = retention_pass(rt, RetentionIdSource::CommitJournal)?;
    let journal = store.read()?.retention().journal_candidates(
        RetentionWorkspaceScope {
            workspace_id: &journal_pass.workspace_id,
            legacy_ids: journal_pass.legacy_ids.as_deref(),
        },
        cutoff_for(days.journal)?,
    )?;
    let snapshot = store.read()?;
    let retention = snapshot.retention();
    let workspace_payload_bytes = retention.workspace_payload_bytes(&audit_pass.workspace_id)?;
    let host_recent_payload_bytes = retention.recent_payload_bytes(
        audit_cutoff,
        cutoff_for(days.runs)?,
        cutoff_for(days.journal)?,
    )?;
    let mut host_candidate_bytes = retention
        .audit_selection(AuditRetentionTable::Command, audit_scope, audit_cutoff)?
        .bytes
        + retention
            .audit_selection(AuditRetentionTable::CallerReport, audit_scope, audit_cutoff)?
            .bytes;
    for source in [
        RetentionIdSource::RunAudit,
        RetentionIdSource::JobRuns,
        RetentionIdSource::CommitJournal,
    ] {
        for id in retention.workspace_ids(source)? {
            let scope = RetentionWorkspaceScope {
                workspace_id: &id,
                legacy_ids: None,
            };
            host_candidate_bytes += match source {
                RetentionIdSource::RunAudit => {
                    retention
                        .audit_selection(AuditRetentionTable::Run, scope, audit_cutoff)?
                        .bytes
                }
                RetentionIdSource::JobRuns => {
                    retention
                        .run_state_selection(scope, cutoff_for(days.runs)?)?
                        .bytes
                }
                RetentionIdSource::CommitJournal => {
                    retention
                        .journal_candidates(scope, cutoff_for(days.journal)?)?
                        .bytes
                }
                RetentionIdSource::BacklogForecast => 0,
            };
        }
    }
    let largest_objects = retention.largest_objects()?;
    drop(snapshot);
    let root = AuditBlobRoot::new(&rt.base().paths().audit_dir);
    let past_cutoff = SystemTime::from(audit_cutoff);
    let marked: HashSet<String> = root
        .pending()?
        .into_iter()
        .filter(|marker| marker.modified >= past_cutoff)
        .map(|marker| marker.hash)
        .collect();
    let mut blob_bytes = 0;
    let mut blob_bytes_past_cutoff = 0;
    for blob in root.blobs()? {
        blob_bytes += blob.bytes;
        if blob.modified < past_cutoff && !marked.contains(&blob.hash) {
            blob_bytes_past_cutoff += blob.bytes;
        }
    }
    Ok(StoreRetentionOverview {
        audit_days: days.audit,
        runs_days: days.runs,
        audit_rows,
        audit_bytes,
        run_states: runs.rows,
        run_state_bytes: runs.bytes,
        journal_rows: journal.journal_ids.len() as u64,
        journal_bytes: journal.bytes,
        journal_days: days.journal,
        workspace_payload_bytes,
        host_candidate_bytes,
        host_recent_payload_bytes,
        largest_objects,
        blob_bytes,
        blob_bytes_past_cutoff,
        store: store.read()?.retention().space()?.into(),
    })
}

/// Find, and with `apply` remove, the blobs under this workspace's audit
/// root that no remaining row names. A plan skips the rows the prune
/// would delete, so both modes count the same blobs.
fn sweep_audit_blobs(
    rt: &Base,
    store: &Store,
    apply: bool,
    scope: RetentionWorkspaceScope<'_>,
    cutoff: DateTime<Utc>,
) -> Result<BlobSweepReport, OrbitError> {
    let root = AuditBlobRoot::new(&rt.paths().audit_dir);
    let _lock = if apply {
        let lock = root.try_lock()?.ok_or_else(|| {
            OrbitError::Execution(format!(
                "another audit blob sweep is running under {}",
                rt.paths().audit_dir.display()
            ))
        })?;
        root.recover_quarantine()?;
        Some(lock)
    } else {
        None
    };
    let fresh_after = SystemTime::now()
        .checked_sub(BLOB_GRACE)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let marker_stale_before = SystemTime::from(cutoff);
    let mut report = BlobSweepReport {
        root: root.blobs_dir().display().to_string(),
        ..BlobSweepReport::default()
    };
    // Markers are read before references: a write that publishes after
    // this read refreshed its blob's mtime, which keeps it out of
    // `candidates` or is seen by the recheck at removal.
    let (fresh_markers, stale_markers): (Vec<_>, Vec<_>) = root
        .pending()?
        .into_iter()
        .partition(|marker| marker.modified >= marker_stale_before);
    let marked: HashSet<&str> = fresh_markers.iter().map(|m| m.hash.as_str()).collect();
    let mut candidates: HashMap<String, SweepEntry> = HashMap::new();
    for blob in root.blobs()? {
        report.blobs += 1;
        report.bytes += blob.bytes;
        if marked.contains(blob.hash.as_str()) {
            report.pending += 1;
        } else if blob.modified >= fresh_after {
            report.recent += 1;
        } else {
            candidates.insert(blob.hash.clone(), blob);
        }
    }
    report.stale_markers = stale_markers.len() as u64;
    if !candidates.is_empty() {
        visit_blob_reference_text(store, Some((scope, cutoff)), &mut |text| {
            blob_sweep::for_each_blob_hash(text, |hash| {
                candidates.remove(hash);
            });
        })?;
    }
    report.unreferenced = candidates.len() as u64;
    report.unreferenced_bytes = candidates.values().map(|blob| blob.bytes).sum();
    if !apply {
        return Ok(report);
    }
    for blob in candidates.values() {
        match root.remove_unless_protected(blob, fresh_after, marker_stale_before)? {
            SweepOutcome::Removed => {
                report.removed += 1;
                report.removed_bytes += blob.bytes;
            }
            SweepOutcome::Retained => report.retained_at_removal += 1,
            SweepOutcome::Missing => {}
        }
    }
    for marker in &stale_markers {
        if root.remove_stale_marker(marker, marker_stale_before)? {
            report.markers_removed += 1;
        }
    }
    Ok(report)
}

/// Catalog ids, checkout ids, and each readable checkout's partition id.
/// `Ok(None)` means the set could not be confirmed, so the caller must not
/// treat any other id as unregistered.
fn registered_workspace_ids(runtime: &Base) -> Result<Option<HashSet<String>>, OrbitError> {
    let path = orbit_registry::workspace_registry::registry_path_for(&runtime.global_root());
    if !path.is_file() {
        tracing::warn!(
            path = %path.display(),
            "store retention kept this workspace only; the workspace registry is missing"
        );
        return Ok(None);
    }
    let registry = match orbit_registry::workspace_registry::load_registry_from_read_only(&path) {
        Ok(load) => load.registry,
        Err(error) => {
            tracing::warn!(
                %error,
                "store retention kept this workspace only; the workspace registry could not be read"
            );
            return Ok(None);
        }
    };
    let mut ids = HashSet::new();
    for workspace in &registry.workspaces {
        insert_workspace_id(&mut ids, &workspace.id);
    }
    for checkout in &registry.checkouts {
        insert_workspace_id(&mut ids, &checkout.workspace_id);
        match orbit_store::workspace_id_for_orbit_dir(&checkout.orbit_dir) {
            Ok(id) => insert_workspace_id(&mut ids, &id),
            Err(OrbitError::InvalidInput(_)) => {}
            Err(error) => {
                tracing::warn!(
                    %error,
                    orbit_dir = %checkout.orbit_dir.display(),
                    "store retention kept this workspace only; a checkout partition id could not be confirmed"
                );
                return Ok(None);
            }
        }
    }
    Ok(Some(ids))
}

fn insert_workspace_id(ids: &mut HashSet<String>, id: &str) {
    let id = id.trim();
    if !id.is_empty() {
        ids.insert(id.to_string());
    }
}

fn resolve_override(requested: Option<u32>, configured: u32) -> Result<u32, OrbitError> {
    match requested {
        Some(0) => Err(OrbitError::InvalidInput(
            "--older-than-days must be at least 1".to_string(),
        )),
        Some(days) => Ok(days),
        None => Ok(configured),
    }
}

fn cutoff_for(days: u32) -> Result<DateTime<Utc>, OrbitError> {
    chrono::Duration::try_days(i64::from(days))
        .and_then(|window| Utc::now().checked_sub_signed(window))
        .ok_or_else(|| OrbitError::InvalidInput(format!("a {days}-day window is too large")))
}

/// Run `batch` until it removes fewer than a full batch, recording each write
/// transaction's duration. Returns the total removed.
fn run_batches(
    writes: &mut BatchReport,
    mut batch: impl FnMut() -> Result<usize, OrbitError>,
) -> Result<u64, OrbitError> {
    let mut total = 0u64;
    loop {
        let removed = timed_batch(writes, &mut batch)?;
        total += removed as u64;
        if removed < RETENTION_BATCH_ROWS {
            return Ok(total);
        }
        std::thread::sleep(BATCH_PAUSE);
    }
}

/// Run one delete batch with [`retry_lock_busy`] and record it in `writes`.
fn timed_batch(
    writes: &mut BatchReport,
    batch: impl FnMut() -> Result<usize, OrbitError>,
) -> Result<usize, OrbitError> {
    let (removed, elapsed) = retry_lock_busy(batch)?;
    writes.batches += 1;
    writes.max_batch_ms = writes.max_batch_ms.max(elapsed);
    Ok(removed)
}

/// Retry only lock contention, with no transaction or writer mutex held during
/// the pause. A failed store write rolls back before returning, so retrying it
/// cannot double-count committed rows. Returns the result with the successful
/// attempt's elapsed time, separate from retry backoff.
fn retry_lock_busy<T>(
    mut write: impl FnMut() -> Result<T, OrbitError>,
) -> Result<(T, u64), OrbitError> {
    let deadline = Instant::now() + BATCH_BUSY_WINDOW;
    loop {
        let started = Instant::now();
        match write() {
            Ok(value) => return Ok((value, elapsed_ms(started))),
            Err(error) if error.is_lock_busy() && Instant::now() < deadline => {
                tracing::debug!(%error, "store retention write busy; retrying");
                std::thread::sleep(
                    BATCH_PAUSE.min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            Err(error) => return Err(error),
        }
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}
