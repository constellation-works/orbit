//! The audit app: `orbit audit`, `orbit log`, and the dashboard's audit
//! listing, summary, incident and denial read models.
//!
//! Tier: composing. Names: run.

mod denial;
mod event;
mod summary;

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::protocol::tool_input::{parse_duration_seconds, parse_since_with};
use orbit_common::security::redaction::redact_all;
use orbit_store::contract::AuditOwnerResolved;
use orbit_store::contract::FailureIncidentQuery;
use orbit_store::migrate::compiled_compatibility;
use orbit_types::telemetry::incident::FailureIncidentReport;
use orbit_types::telemetry::{AuditEvent, AuditStats};
use orbit_types::telemetry::{AuditOwnerFinding, AuditOwnerResolution};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::exec::{self, App, Operation};
use crate::Core;
use crate::runtime::Stored;

pub use denial::{DenialKind, DenialsReport};
pub use event::{
    AuditListingColumns, AuditListingExactIds, AuditListingHttpWindow, AuditListingPage,
    AuditListingPredicates, AuditListingProfile, AuditPolicyDenialStats,
};
pub use summary::{AuditSummary, AuditToolDuration};
// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use orbit_runtime::audit::reservation::{
    AuditReservationState, AuditStepOutcome, HeldAuditCall, HeldAuditReservation,
};
pub use orbit_runtime::context::ActorIdentity;
pub use orbit_store::contract::{AuditStep, CallerReport, PluginLoadRefusal, V2AuditEventFilter};
pub use orbit_store::{
    AuditToolAggregate, AuditToolModelAggregate, InvocationInsertParams, InvocationQuery,
    InvocationRecord,
};

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use super::exec::seed_audit_event as record_audit_event;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use event::{
    audit_denials_by_operation, audit_event_count, audit_event_stats, audit_failure_incidents,
    audit_policy_denial_stats, list_audit_events, list_audit_events_by_ids,
    list_audit_events_filtered, list_audit_events_with_kind,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use summary::after_incident_scan_hook::with_change_after_incident_scan;

/// The longest owner's note an audit row keeps.
const OWNER_NOTE_MAX_BYTES: usize = 2000;

/// One audit or process-log command.
pub enum Command {
    /// List audit events for CLI or HTTP pagination.
    List {
        /// Shared column filters.
        columns: Box<AuditListingColumns>,
        /// Surface-specific pagination and post-filter profile.
        profile: AuditListingProfile,
    },
    /// List the reports a run's caller made of calls that ran in the caller,
    /// newest first. They are kept apart from the audit events.
    ListReports {
        /// Optional lower timestamp cutoff.
        since: Option<DateTime<Utc>>,
        /// Optional canonical tool filter.
        tool: Option<String>,
        /// Maximum reports returned.
        limit: usize,
    },
    /// Show one audit event.
    Show {
        /// Audit row ID.
        id: i64,
    },
    /// Export every matching audit event newest-first.
    Export {
        /// Optional lower timestamp cutoff.
        since: Option<DateTime<Utc>>,
        /// Optional tool filter (operation name or `family:action`).
        tool: Option<String>,
    },
    /// Compute audit event statistics and policy-denial counts.
    Stats {
        /// Optional lower timestamp cutoff.
        since: Option<DateTime<Utc>>,
        /// Optional tool filter (operation name or `family:action`).
        tool: Option<String>,
    },
    /// Prune audit events older than `older_than` (a duration or timestamp
    /// parsed after command authorization so relative cutoffs are evaluated
    /// after any authorization audit row is recorded).
    Prune {
        /// Raw duration or timestamp cutoff (parsed after authorization).
        older_than: String,
        /// Whether `--confirm` was passed (also gates command authorization).
        confirm: bool,
    },
    /// Settle a mutating call with what the owner found it did: an
    /// unresolved call's one final row is written as the owner's finding,
    /// never as an outcome Orbit observed, and a completed call whose effect
    /// has no receipt gets the finding on its row. Operator only.
    Resolve {
        /// The call's audit execution id, as its held reservation shows it.
        execution_id: String,
        /// What the owner found the call did.
        finding: AuditOwnerFinding,
        /// What the owner checked. Required; redacted before it is stored.
        note: String,
    },
    /// Compute the dashboard audit summary read model.
    Summary {
        /// Lower timestamp cutoff for the summary window.
        since: DateTime<Utc>,
        /// Maximum raw failure rows scanned for grouped incidents.
        incident_scan_limit: usize,
    },
    /// Read denial evidence and policy-denial decision counts for the
    /// dashboard denials view.
    Denials {
        /// Optional lower timestamp cutoff.
        since: Option<DateTime<Utc>>,
        /// Optional evidence kind filter.
        kind: Option<DenialKind>,
        /// Optional exact evidence profile filter.
        profile_filter: Option<String>,
        /// Optional agent/role filter.
        agent_filter: Option<String>,
        /// Maximum rows fetched per store query.
        scan_limit: usize,
    },
    /// Group failure incidents and count all audit events in the same window.
    FailureIncidents(FailureIncidentQuery),
    /// Look up an unscoped audit event by its row ID.
    EventById(i64),
    /// Resolve the unified JSONL log feed path for `orbit log`.
    LogTail {
        /// Explicit `--path` override, if supplied.
        path: Option<PathBuf>,
    },
}

/// An admitted `orbit log` stream: carries the resolved log path and
/// keeps the command's invocation audit row open until the stream terminates.
pub struct LogTailSession {
    path: PathBuf,
    audit: exec::StreamAudit,
}

impl LogTailSession {
    /// The resolved JSONL log feed path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Run the tail stream, then settle and persist the command's one
    /// invocation audit row with its final outcome and full elapsed duration.
    pub fn run(
        self,
        stream: impl FnOnce(&Path) -> Result<(), OrbitError>,
    ) -> Result<(), OrbitError> {
        let result = stream(&self.path);
        self.audit.finish(&result);
        result
    }
}

/// What an audit command produced, before the caller renders it.
pub enum Outcome {
    /// One page of audit events.
    Listed(AuditListingPage),
    /// Caller reports, newest first.
    ReportsListed(Vec<CallerReport>),
    /// One audit event.
    Shown(Box<AuditEvent>),
    /// Exported audit events.
    Exported(Vec<AuditEvent>),
    /// Aggregate audit statistics and policy-denial counts.
    Stats {
        /// Event statistics, a refused tool call counted once.
        stats: AuditStats,
        /// Canonical capability/policy denial counts.
        policy_denials: AuditPolicyDenialStats,
        /// Mutating calls whose audit reservation is still held, oldest
        /// first: still running, or unresolved. Not narrowed by the window.
        reservations: Vec<HeldAuditReservation>,
        /// Calls that completed while a step of theirs has no receipt,
        /// oldest first. Not narrowed by the window.
        held_calls: Vec<HeldAuditCall>,
        /// Plugins refused at load that a load pass met in the window,
        /// oldest first. Empty when a tool filter is set.
        plugin_refusals: Vec<PluginLoadRefusal>,
    },
    /// Count of pruned audit rows.
    Pruned(usize),
    /// A call settled with the owner's finding.
    Resolved {
        /// The call's audit execution id.
        execution_id: String,
        /// The finding its final row carries.
        finding: AuditOwnerFinding,
        /// Whether this command wrote that row, or found the call already
        /// settled with the same finding and changed nothing.
        written: bool,
    },
    /// Dashboard audit summary read model.
    Summary(Box<AuditSummary>),
    /// Dashboard denials read model.
    Denials(Box<DenialsReport>),
    /// Grouped failure incidents and the count of all audit events in the window.
    FailureIncidents {
        report: FailureIncidentReport,
        total_events: i64,
    },
    /// The rows matching the requested audit event ID.
    Events(Vec<AuditEvent>),
    /// Admitted log-tail session whose audit row completes when the stream ends.
    LogTail(Box<LogTailSession>),
}

struct AuditApp;

impl App for AuditApp {
    type Command = Command;

    type Outcome = Outcome;

    type Error = crate::Error;

    fn operation(command: &Self::Command) -> Operation {
        match command {
            // `orbit audit` emits no command-level invocation row (it would
            // audit reads of the audit log); authorization refusals still
            // write their own decision row.
            Command::List { .. } | Command::ListReports { .. } => {
                Operation::command("audit", "list").without_invocation_audit()
            }
            Command::Show { .. } => Operation::command("audit", "show").without_invocation_audit(),
            Command::Export { .. } => {
                Operation::command("audit", "export").without_invocation_audit()
            }
            Command::Stats { .. } => {
                Operation::command("audit", "stats").without_invocation_audit()
            }
            Command::Prune { confirm: true, .. } => {
                Operation::command("audit", "prune").without_invocation_audit()
            }
            Command::Prune { confirm: false, .. } => Operation::command("audit", "prune")
                .without_command_row()
                .without_invocation_audit(),
            // Settling a call is an operator's act on the record, so it keeps
            // its own invocation row naming who settled it.
            Command::Resolve { execution_id, .. } => Operation::command("audit", "resolve")
                .target(Some("audit_execution"), Some(execution_id.clone())),
            Command::Summary { .. } => {
                Operation::command("audit", "summary").without_invocation_audit()
            }
            Command::Denials { .. } => {
                Operation::command("audit", "denials").without_invocation_audit()
            }
            Command::FailureIncidents(_) => Operation::dashboard_read("audit", "failure-incidents"),
            Command::EventById(_) => Operation::dashboard_read("audit", "event-by-id"),
            Command::LogTail { .. } => {
                unreachable!("log tail uses stream admission")
            }
        }
    }

    fn run(core: &Core, command: Self::Command) -> Result<Outcome, crate::Error> {
        Ok(match command {
            Command::List {
                mut columns,
                profile,
            } => {
                columns.tool_name = normalize_tool_filter(columns.tool_name);
                Outcome::Listed(report_read(core.stored()?, |rt| {
                    event::audit_listing_page(rt, *columns, profile)
                })?)
            }
            Command::ListReports { since, tool, limit } => {
                Outcome::ReportsListed(report_read(core.stored()?, |rt| {
                    event::list_caller_reports(rt, since, normalize_tool_filter(tool), limit)
                })?)
            }
            Command::Show { id } => Outcome::Shown(Box::new(report_read(core.stored()?, |rt| {
                event::show_audit_event(rt, id)
            })?)),
            Command::Export { since, tool } => {
                Outcome::Exported(report_read(core.stored()?, |rt| {
                    event::export_audit_events(rt, since, normalize_tool_filter(tool))
                })?)
            }
            Command::Stats { since, tool } => report_read(core.stored()?, |rt| {
                let tool = normalize_tool_filter(tool);
                let stats = event::audit_event_stats(rt, since, tool.clone())?;
                let policy_denials =
                    event::audit_policy_denial_stats_for_tool(rt, since.as_ref(), tool.as_deref())?;
                Ok(Outcome::Stats {
                    stats,
                    policy_denials,
                    reservations: rt.held_audit_reservations()?,
                    held_calls: rt.calls_held_by_unknown_steps()?,
                    plugin_refusals: match tool {
                        Some(_) => Vec::new(),
                        None => rt
                            .stores()
                            .host_store()
                            .read()?
                            .plugin_load_refusal()
                            .seen_since(since.as_ref())?,
                    },
                })
            })?,
            Command::Prune {
                older_than,
                confirm,
            } => {
                // Parse the cutoff after `exec::run` authorizes the command so
                // relative durations like `0s` compute `Utc::now()` after any
                // authorization override audit row is written, while still
                // reporting duration typos before asking for `--confirm`.
                let cutoff = parse_since_with(&older_than, parse_duration_seconds)?;
                if !confirm {
                    return Err(OrbitError::InvalidInput(
                        "audit pruning is irreversible; pass --confirm to proceed".to_string(),
                    ));
                }
                Outcome::Pruned(event::prune_audit_events(core.stored()?, &cutoff)?)
            }
            Command::Resolve {
                execution_id,
                finding,
                note,
            } => {
                let note = owner_note(&note)?;
                let resolved = core.stored()?.resolve_audit_reservation_by_owner(
                    &execution_id,
                    &AuditOwnerResolution { finding, note },
                )?;
                Outcome::Resolved {
                    execution_id,
                    finding,
                    written: resolved == AuditOwnerResolved::Resolved,
                }
            }
            Command::Summary {
                since,
                incident_scan_limit,
            } => Outcome::Summary(Box::new(summary::read(core, since, incident_scan_limit)?)),
            Command::Denials {
                since,
                kind,
                profile_filter,
                agent_filter,
                scan_limit,
            } => Outcome::Denials(Box::new(denial::read(
                core,
                since,
                kind,
                profile_filter.as_deref(),
                agent_filter,
                scan_limit,
            )?)),
            Command::FailureIncidents(query) => Outcome::FailureIncidents {
                report: event::audit_failure_incidents(core.stored()?, &query)?,
                total_events: event::audit_event_count(core.stored()?, query.since)?,
            },
            Command::EventById(id) => Outcome::Events(event::list_audit_events_by_ids(
                core.stored()?,
                &[id],
                None,
            )?),
            Command::LogTail { .. } => unreachable!("log tail uses stream admission"),
        })
    }
}

/// Run the store read of an `orbit audit` report. A report leaves a pending
/// host-store migration unapplied, so its query can name a table or column the
/// store does not have yet: that failure is answered with the command that
/// applies the migration, in place of the database's own error.
fn report_read<T>(
    rt: &Stored,
    read: impl FnOnce(&Stored) -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    read(rt).map_err(|error| {
        let older_schema = matches!(error, OrbitError::Store(_))
            && rt
                .sqlite_store()
                .and_then(|store| store.schema_version())
                .is_ok_and(|version| version < compiled_compatibility().store_schema.version);
        if older_schema {
            OrbitError::StoreWritableOpenOwed(
                "this report cannot read the host store until it is migrated; \
                 run `orbit migrate --confirm`, then retry"
                    .to_string(),
            )
        } else {
            error
        }
    })
}

/// The owner's note as its row stores it: trimmed, redacted, required and
/// bounded.
fn owner_note(note: &str) -> Result<String, OrbitError> {
    let note = crate::redact_sensitive_env_text(&redact_all(note.trim()));
    if note.is_empty() {
        return Err(OrbitError::InvalidInput(
            "say what you checked: --note is required to resolve a call".to_string(),
        ));
    }
    if note.len() > OWNER_NOTE_MAX_BYTES {
        return Err(OrbitError::InvalidInput(format!(
            "the note is {} bytes; keep it to {OWNER_NOTE_MAX_BYTES}",
            note.len()
        )));
    }
    Ok(note)
}

/// Authorize, audit and run one audit command.
pub fn exec(core: &Core, command: Command) -> Result<Outcome, crate::Error> {
    match command {
        Command::LogTail { path } => {
            let operation = Operation::command("log", "")
                .without_recorded_subcommand()
                .target(Some("log_feed"), None);
            let (resolved, audit) =
                exec::start_stream(core, operation, || resolve_log_path(core, path.as_deref()))?;
            Ok(Outcome::LogTail(Box::new(LogTailSession {
                path: resolved,
                audit,
            })))
        }
        command => exec::run::<AuditApp>(core, command),
    }
}

/// The stored tool name a tool filter selects. Audit rows record the
/// operation a family action runs, so `family:action` selects that operation.
fn normalize_tool_filter(tool: Option<String>) -> Option<String> {
    tool.map(|tool| match orbit_types::tool::tool_family_action(&tool) {
        Some((_, action)) => action.operation.to_string(),
        None => tool,
    })
}

fn resolve_log_path(core: &Core, override_path: Option<&Path>) -> Result<PathBuf, OrbitError> {
    if let Some(path) = override_path {
        return Ok(path.to_path_buf());
    }
    let env = core.base().env();
    if let Some(path) = env.orbit_log_path().and_then(OsStr::to_str)
        && !path.is_empty()
    {
        return Ok(PathBuf::from(path));
    }
    orbit_common::observability::logging::global_jsonl_log_path(env).map_err(|err| {
        OrbitError::InvalidInput(format!("cannot resolve global JSONL log path: {err}"))
    })
}
