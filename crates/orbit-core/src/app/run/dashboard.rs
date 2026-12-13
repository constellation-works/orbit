//! The read models the dashboard takes of runs, their invocations and their
//! audit trail, and the one invocation write it sends. Each calls the runtime
//! method the dashboard's handler called before.

use chrono::{DateTime, Utc};
use orbit_config::AutoConcurrencySettings;
use orbit_store::TaskDefectFiling;
use orbit_store::contract::{TaskCandidates, TaskChangeStamp, TaskListFilter};
use orbit_store::{
    ActivityInvocationMetrics, InvocationInsertParams, InvocationQuery, InvocationRecord,
    TaskInvocationMetrics, ToolInvocationMetrics, V2AuditEventFilter, V2AuditEventRow,
};
use orbit_types::task::{DecisionRequest, Task, TaskArtifact, TaskHistoryEntry};
use orbit_types::workflow::{JobRun, JobRunTrigger};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use super::{Command, Operation, TaskAutoFixError};
use crate::PipelineInvokeResult;
use crate::app::run::ScriptGrantOverview;
use crate::app::run::{EscalationTriageSubmitError, TaskPilotSubmission, TaskPilotSubmitError};
use crate::app::task::TerminalTaskDates;
use crate::app::task::{self, DecisionListProfile, DecisionListQuery};
use crate::runtime::audit::run::RunAuditStep;
use crate::runtime::engine::ConfiguredCrewRegistryProjection;
use crate::runtime::engine::{FirstImplementEdits, OrchestratorInvocationMetrics};
use crate::runtime::host_resource::HostResourceMonitor;
use crate::runtime::host_resource::forecast::HostCapacity;
use crate::runtime::host_resource::profile::ProfileSet;
use crate::runtime::run::cost::InvocationSpend;
use crate::unit::change_watch::RunStateStamp;

/// Define dashboard read commands: each is a constructor on the `Command`
/// whose result it names, running `$body` over the bound runtime.
macro_rules! dashboard_reads {
    ($(
        $(#[$doc:meta])*
        $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $out:ty = $subcommand:literal,
        |$rt:ident| $body:expr;
    )*) => {$(
        impl<'a> Command<'a, $out> {
            $(#[$doc])*
            pub fn $name($($arg: $ty),*) -> Self {
                Self::new(Operation::dashboard_read("run", $subcommand), move |core| {
                    let $rt = core.runtime();
                    $body
                })
            }
        }
    )*};
}

dashboard_reads! {
    /// Invocation counts and durations per activity.
    activity_metrics() -> Vec<ActivityInvocationMetrics> = "activity-metrics",
        |rt| rt.stored().activity_invocation_metrics();
    /// Invocation counts and durations per tool.
    tool_metrics() -> Vec<ToolInvocationMetrics> = "tool-metrics",
        |rt| rt.stored().tool_invocation_metrics();
    /// One task's invocation counts and durations.
    task_metrics(task_id: &'a str) -> TaskInvocationMetrics = "task-metrics",
        |rt| rt.stored().task_invocation_metrics(task_id);
    /// Managed-execution accounting grouped by orchestrator ownership.
    orchestrator_metrics(since: Option<DateTime<Utc>>, until: Option<DateTime<Utc>>)
        -> OrchestratorInvocationMetrics = "orchestrator-metrics",
        |rt| rt.stored().orchestrator_invocation_metrics(since, until);
    /// The bound workspace's invocation records matching `query`.
    invocations(query: InvocationQuery) -> Vec<InvocationRecord> = "invocations",
        |rt| rt.stored().workspace_invocation_records(query);
    /// Invocation spend per task since `since`.
    invocation_spend(since: Option<DateTime<Utc>>) -> Vec<InvocationSpend> = "invocation-spend",
        |rt| rt.stored().invocation_spend(since);
    /// Token totals per task since `since`.
    task_token_totals(since: Option<DateTime<Utc>>)
        -> BTreeMap<String, super::TaskTokenTotals> = "task-token-totals",
        |rt| rt.stored().task_token_totals(since);
    /// The first edit of each implementation invocation since `since`.
    first_implement_edits(since: Option<DateTime<Utc>>) -> FirstImplementEdits
        = "first-implement-edits",
        |rt| rt.stored().first_implement_edits(since);
    /// One page of version-2 audit events.
    audit_events(filter: V2AuditEventFilter) -> Vec<V2AuditEventRow> = "audit-events",
        |rt| crate::runtime::list_v2_audit_events(rt.stored(), filter);
    /// A run's audit steps, one per attempt.
    audit_step_attempts(run_id: &'a str) -> Vec<RunAuditStep> = "audit-step-attempts",
        |rt| rt.stored().collect_run_audit_step_attempts(run_id);
    /// The change stamp of every run updated since `since`.
    state_stamps(since: DateTime<Utc>) -> Vec<RunStateStamp> = "state-stamps",
        |rt| crate::unit::change_watch::run_state_stamps(rt.stored(), since);
    /// One run's change stamp.
    state_stamp(run_id: &'a str) -> Option<RunStateStamp> = "state-stamp",
        |rt| crate::unit::change_watch::run_state_stamp(rt.stored(), run_id);
}

dashboard_reads! {
    /// The host resource monitor the workspace samples.
    host_resource_monitor() -> Arc<HostResourceMonitor> = "host-resource-monitor",
        |rt| Ok(rt.host().host_resource_monitor());
    /// The global Orbit root the workspace was opened under.
    global_root() -> PathBuf = "global-root",
        |rt| Ok(rt.base().global_root());
    /// The paths whose volumes hold the workspace: its repository and its
    /// worktrees.
    host_disk_paths() -> [PathBuf; 2] = "host-disk-paths",
        |rt| Ok([
            rt.base().paths().repo_root.clone(),
            rt.base().shared_root().join("state/worktrees"),
        ]);
    /// The host's provider usage readings and weekly account and crew
    /// pressures as of `now`, or why they cannot be read.
    provider_limits(now: DateTime<Utc>) -> Result<Value, String> = "provider-limits",
        |rt| {
            let view = task::provider_limits_view(rt.host(), now);
            Ok(match view.error {
                Some(error) => Err(error),
                None => Ok(serde_json::json!({
                    "provider_limits": view.readings,
                    // The bar list, not readiness's `providers`: it adds the
                    // default-login pressure the merged per-model row shows.
                    "provider_pressures": view.bar_pressures,
                    "crew_pressures": view.crew_pressures,
                })),
            })
        };
    /// The workspace's id.
    workspace_id() -> String = "workspace-id",
        |rt| rt.base().workspace_id();
}

impl<'a> Command<'a, ()> {
    /// Record one invocation under the serving workspace, whatever workspace
    /// the payload claims. An ordinary write: it requires no operator and
    /// writes no audit row.
    pub fn ingest_invocation(params: &'a InvocationInsertParams) -> Self {
        Self::new(
            Operation::dashboard_read("run", "ingest-invocation"),
            move |core| {
                core.runtime()
                    .stored()
                    .insert_invocation_trace_record(params)
            },
        )
    }
}

dashboard_reads! {
    /// The crews this host configures.
    crew_registry() -> ConfiguredCrewRegistryProjection = "crew-registry",
        |rt| Ok(rt.base().configured_crew_registry_projection());
    /// Decision requests across the workspace, in the dashboard's profile.
    decision_requests(query: DecisionListQuery) -> Value = "decision-requests",
        |rt| task::list_decision_requests_projected(rt, &query, DecisionListProfile::Dashboard);
    /// One decision request.
    decision_request(id: &'a str) -> Option<DecisionRequest> = "decision-request",
        |rt| task::get_decision_request(rt, id);
    /// One decision request as `orbit.decision` action `show` serves it,
    /// refused as not found when no task carries it. `task_hint` names the
    /// task the caller believes owns it; it is verified, never trusted.
    decision_request_shown(id: &'a str, task_hint: Option<&'a str>) -> Value
        = "decision-request-shown",
        |rt| task::decision_request_shown(rt, id, task_hint);
    /// The directory holding the audit trail's blobs.
    audit_blob_root() -> PathBuf = "audit-blob-root",
        |rt| Ok(crate::runtime::data_root(rt.base()).join("state").join("audit").join("blobs"));
    /// When each terminal task reached its terminal status.
    task_terminal_dates(since: Option<DateTime<Utc>>) -> TerminalTaskDates = "task-terminal-dates",
        |rt| task::task_terminal_dates(rt.stored(), since);
    /// Defect task filings since `since`.
    task_defect_filings(since: Option<DateTime<Utc>>) -> Vec<TaskDefectFiling>
        = "task-defect-filings",
        |rt| task::task_defect_filings(rt.stored(), since);
    /// Every task's metadata.
    task_metadata() -> Vec<Task> = "task-metadata",
        |rt| task::list_task_metadata(rt.stored());
    /// The metadata of the tasks in `ids`, from the settled snapshot.
    task_metadata_for_ids(ids: &'a BTreeSet<String>) -> Vec<Task> = "task-metadata-for-ids",
        |rt| task::observe_task_metadata_for_ids(rt.stored(), ids);
    /// One task's history.
    task_history(id: &'a str) -> Vec<TaskHistoryEntry> = "task-history",
        |rt| task::get_task_history(rt.stored(), id);
    /// Each task's complexity.
    task_complexity_by_id() -> BTreeMap<String, String> = "task-complexity",
        |rt| task::task_complexity_by_id(rt.stored());
    /// The stored record of one of this workspace's runs.
    stored_run(run_id: &'a str) -> Option<JobRun> = "stored-run",
        |rt| {
            let workspace_id = rt.base().workspace_id()?;
            rt.stored().sqlite_store()?
                .read()
                .and_then(|snapshot| snapshot.job_run().get(&workspace_id, run_id))
        };
    /// One task artifact.
    task_artifact(id: &'a str, path: &'a str) -> Option<TaskArtifact> = "task-artifact",
        |rt| task::get_task_artifact(rt.stored(), id, path);
    /// The task candidates a filter observes.
    task_candidates(filter: &'a TaskListFilter, limit: usize) -> TaskCandidates
        = "task-candidates",
        |rt| task::observe_task_candidates(rt.stored(), filter, limit);
    /// Each workspace script's grant state.
    script_grant_overview() -> Vec<ScriptGrantOverview> = "script-grant-overview",
        |rt| super::script_grant_overview(rt);
    /// Whether a task's pull request can be auto-fixed now.
    task_pr_auto_fix_readiness(task_id: &'a str, completion_done: bool) -> Value
        = "task-pr-auto-fix-readiness",
        |rt| crate::app::run::task_pr_auto_fix_readiness(rt, task_id, completion_done);
    /// Start the auto-fix of a task's pull request.
    start_task_pr_auto_fix(task_id: &'a str, completion_done: bool, actor: Option<&'a str>)
        -> Result<Value, TaskAutoFixError> = "task-pr-auto-fix",
        |rt| Ok(crate::app::run::start_task_pr_auto_fix(rt, task_id, completion_done, actor));
    /// Submit one task to the pilot.
    submit_task_pilot(task_id: &'a str, actor: Option<&'a str>, trigger: JobRunTrigger)
        -> Result<TaskPilotSubmission, TaskPilotSubmitError> = "task-pilot",
        |rt| Ok(super::submit_explicit_task_pilot(rt, task_id, actor, trigger));
    /// Submit one task to escalation triage.
    submit_escalation_triage(task_id: &'a str, actor: Option<&'a str>, trigger: JobRunTrigger)
        -> Result<PipelineInvokeResult, EscalationTriageSubmitError> = "escalation-triage",
        |rt| Ok(super::submit_explicit_escalation_triage(rt, task_id, actor, trigger));
    /// Whether this checkout may write coordination tasks, and the machine
    /// identity its automation writes under.
    task_write_identity() -> Option<String> = "task-write-identity",
        |rt| {
            rt.stored().ensure_coordination_task_write_permitted()?;
            Ok(rt.stored().automation_machine_identity().map(str::to_string))
        };
}

dashboard_reads! {
    /// The active triage or recovery binding of each task that has one.
    active_task_triage() -> BTreeMap<String, Value> = "active-task-triage",
        |rt| crate::app::task::active_task_triage_map(rt);
    /// The auto-concurrency settings.
    auto_concurrency_settings() -> AutoConcurrencySettings = "auto-concurrency-settings",
        |rt| Ok(rt.host().auto_concurrency_settings());
    /// The host's capacity, when it was probed.
    host_capacity() -> Option<HostCapacity> = "host-capacity",
        |rt| Ok(rt.host().host_capacity());
    /// The resource profiles, over `window` samples when one is named.
    resource_profiles(window: Option<usize>) -> Arc<ProfileSet> = "resource-profiles",
        |rt| match window {
            Some(window) => rt.host().resource_profiles_over(window),
            None => rt.host().resource_profiles(),
        };
    /// The change stamp of each task.
    task_change_stamps() -> Arc<Vec<TaskChangeStamp>> = "task-change-stamps",
        |rt| crate::unit::change_watch::task_change_stamps(rt.stored());
    /// The keys of the active task reservations.
    task_reservation_keys() -> Vec<String> = "task-reservation-keys",
        |rt| rt.stored().active_task_reservation_keys();
    /// Whether the workspace grants leases.
    leases_enabled() -> bool = "leases-enabled",
        |rt| Ok(rt.base().leases_enabled());
}
