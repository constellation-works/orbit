//! The task app: every task and decision command, whichever surface sent it.
//!
//! A surface builds a [`Command`], calls [`exec`] and renders the
//! [`Outcome`]. `exec` runs through `app/exec/`, which admits and audits the
//! command; the flows here do neither. The app owns the writer of its
//! `task.mutation` row (`audit.rs`), which the chokepoint calls.
//!
//! A command is one of three kinds:
//!
//! - A verb of the task or decision operation registry, with fields under
//!   that verb's spec: [`Command::Operation`] and [`Command::Decision`]. The
//!   command line, the generic tool entry and the dashboard all send these,
//!   so `orbit task add`, `orbit.task.add` and `POST /api/tasks` end in the
//!   same arm.
//! - A task command that has no registry verb and stays hand-written on the
//!   command line: archive, flow, locks contention, recheck-blocked,
//!   settle-merged, export, import, reindex and publication.
//! - A read model or a record the dashboard takes: [`Command::Read`] and
//!   [`Command::Record`].
//!
//! Decision commands call the flows in `decision` and `decision_channel`.
//! The tool dispatch shares the tool host's input and JSON helpers.

mod add;
mod audit;
mod mutation_audit;
mod mutation_proposal;
mod screened;
mod transition;
mod update;
mod write_response;

mod blocked_recovery;
mod decision;
mod decision_channel;
mod decision_dispatch;
mod desktop;
mod escalation_triage_step;
mod external_merge;
mod final_recovery;
mod lifecycle;
mod listing;
mod operation;
pub(crate) mod pilot;

mod projection;
mod provider_limit;
mod publication;
mod read;
mod requeue;
mod show;
mod surface;
mod web;

mod why_stuck;
mod write;

use orbit_common::OrbitError;
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_store::TaskCompletionByComplexity;
use orbit_tools::{ActivityBinding, ReservationOwnerContext};
use orbit_types::identity::HumanCrew;
use orbit_types::task::{
    DecisionRequest, PilotAdmissionOperatorRecord, Task, TaskHistoryEntry, TaskStatus, TaskType,
};
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::JobRun;
use orbit_types::workspace::WorkspacePublicationBinding;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::sync::Arc;

use super::exec::{self, App, Operation, SessionAudit};
use crate::Core;
use crate::app::codebase::TaskRiskinessModel;
use crate::app::resident::ResidentActionTicket;
use crate::application::task::{TaskPage, TaskRow};
use crate::application::task_bundle::migration::{ExportOutcome, ImportOutcome, ReindexOutcome};
use crate::application::task_bundle::publication::PublicationRestoreOutcome;

#[cfg(not(feature = "test-support"))]
pub(crate) use add::{add_task, validate_required_tools};
pub(crate) use add::{add_task_admitted, add_task_admitted_guarded};
pub(crate) use blocked_recovery::steps::{
    apply as apply_blocked_recovery_step, prepare as prepare_blocked_recovery_step,
};
pub(crate) use blocked_recovery::{
    BACKSTOP_DECISIONS, BACKSTOP_LANE_CONTRACT, BLOCKED_TASK_TRIAGED_EVENT,
    BlockedRecoveryPreparation, LegacyBlockedTriageDisposition, LegacyBlockedTriageOutcome,
    LegacyBlockedTriageRecord, TriageCandidacy, TriageTarget, block_json,
    blocked_task_recovery_disabled_reason, blocked_triage_view, create_recovery_checkout,
    decode_blocked_task_triaged, is_legacy_triage_requeue_binding, recovery_checkout_path,
    remove_recovery_checkout, run_blocked_task_recovery_tick, triage_candidacy,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use blocked_recovery::{
    BLOCKED_TASK_RECOVERY_JOB, BlockedRecoveryInput, EpisodeDisposition, FinalRecoveryRecord,
    blocked_next_step, blocked_recovery_view,
};
pub use decision::DecisionListQuery;
#[cfg(not(feature = "test-support"))]
pub(crate) use decision::raise::AgentDecisionRaise;
pub(crate) use decision::{
    DecisionHistoryMatches, decision_request_json, is_plugin_decision_holder,
    resident_triage_refusal,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use decision::{
    DecisionListProfile, answer_decision_request_as_human, decision_request_shown,
    get_decision_request, get_task_decision_requests, list_decision_requests,
    list_decision_requests_projected, open_decisions_json, raise_agent_decision_request,
    reverse_decision_answer, set_decision_rule_auto,
};
pub(crate) use decision::{
    answer_decision_request_as_human_with_commit_hook, answer_final_recovery_triage_as_resident,
    has_open_plugin_decision, list_decision_requests_with_warnings, observe_open_decisions_json_in,
    open_decisions_json_in, raise_plugin_decision, search_decision_history,
    task_decision_requests_in,
};
pub(crate) use decision_channel::ApplyToolAllowlist;
pub use decision_channel::{DecisionApplyTool, DecisionApplyToolState, DecisionChannelInfo};
#[cfg(not(feature = "test-support"))]
pub(crate) use decision_channel::{
    DecisionSubmitCaller, DecisionSubmitParams, decision_digest, list_decision_channels,
    register_decision_channel_with_dkim_requirement, revoke_decision_channel,
    rotate_decision_channel_key, submit_decision_via_channel,
};
pub(crate) use desktop::{
    HandoffPullRequest, bounded_text, criteria, desktop_foreign_execution,
    desktop_task_snapshot_page, observe_handoff_pull_request, read_pull_request_status,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use desktop::{desktop_task_snapshot, desktop_task_write};
pub(crate) use escalation_triage_step::prepare as prepare_escalation_triage_step;
pub(crate) use escalation_triage_step::{
    PILOT_WARNING_TRIAGED_EVENT, PilotWarningCandidacy, TriageInspectionProof,
    check_triage_inspection_proof, observe_pilot_warning_candidacy, pilot_warning_candidacy,
    pilot_warning_candidacy_of, triaged_at,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use escalation_triage_step::{
    PilotWarningDecision, PilotWarningTriageRequest, pilot_warning_candidates_json,
    record_pilot_warning_triage,
};
pub(crate) use external_merge::{
    PullRequestMergeAttribution, audited_delivery_refreshes, audited_forge_merge,
    audited_private_vcs_merge, delivery_target_branch, open_recorded_pull_requests,
    preflight_handoff_landing, refresh_run_delivery_pull_request, settle_externally_merged_task_as,
    settled_merge_commit,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use external_merge::{
    land_completion_authorized_tasks, land_task_pull_request, refresh_task_pull_request,
    settle_externally_merged_task, settle_externally_merged_tasks, settle_recovered_claim_merge,
};
pub(crate) use final_recovery::{
    FINAL_RECOVERY_COMPLETED_EVENT, FinalRecoveryTaskRevision, TERMINAL_REFUSAL_MARK,
    apply_classified_final_recovery, recorded_final_recovery, recorded_final_recovery_with,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use final_recovery::{
    FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest, FinalRecoveryRequeueBound,
    apply_final_recovery, final_recovery_revision,
};
pub(crate) use mutation_audit::current_task_write_provenance;
#[cfg(not(feature = "test-support"))]
pub(crate) use mutation_audit::{
    TaskMutationAudit, audit_status_for_task_mutation_error, record_task_mutation_audit,
    resolve_task_mutation_audit_role, with_task_write_provenance,
};
pub(crate) use mutation_proposal::{
    admit_mutation_proposal, apply_reviewed_mutation_proposals, ensure_mutation_proposals_applied,
    unapplied_mutation_proposals,
};
pub use projection::stamp_human_crew;
pub use provider_limit::{CrewUsagePressure, ProviderLimitReading, ProviderUsageStatus};
pub(crate) use provider_limit::{
    ProviderLimit, ProviderLimitWait, ProviderLimitWaits, UsagePressure, UsagePressureRead,
    admissible_claimed_leaf_crew_candidates, admissible_crew_candidates, explicit_task_crew,
    provider_limit_deferral, provider_limit_gate, provider_limit_reassignment_overridden,
    provider_limit_waits, usage_pressure_read,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use provider_limit::{provider_limits_view, short_time};
pub(crate) use requeue::{
    CandidateRequeue, authenticate_published_backlog_return,
    authenticate_published_backlog_return_with, current_run_requeue_stands, handoff_receipt,
    is_requeue_record, preserved_candidate_bound_with, requeue_blocked_task_as_resident,
    rewrite_strands_candidate, rewrite_strands_candidate_with, run_published_through_pipeline,
    unsettled_run, unsettled_run_with, write_candidate_requeue,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use requeue::{
    discard_task_candidate_as, requeue_blocked_task, requeue_blocked_task_as,
    task_has_discardable_candidate,
};
pub use screened::TaskUpdateAuthority;
#[cfg(not(feature = "test-support"))]
pub(crate) use screened::{
    ScreenedTaskWrite, TaskUpdateIdentity, TaskWriteScreen, add_task_screened,
    approve_task_dashboard_screened, approve_task_screened, update_task_screened,
    update_task_screened_with_note,
};
pub(crate) use screened::{
    add_task_screened_guarded, start_task_screened, transition_task_to_backlog_screened,
    update_task_screened_for_tool,
};
pub use transition::InfraBlockedTask;
pub(crate) use transition::{
    DeferredApprovalEffects, INFRA_BLOCK_CLEARED_EVENT, admit_task_for_workflow_as_system,
    approve_task_for_dashboard, approve_task_guarded_deferring_effects,
    approve_task_guarding_run_ownership, approve_task_with_decision, claim_recovery_targets,
    ensure_claim_recovery_target, ensure_completion_gates, ensure_completion_run_stopped,
    ensure_post_deploy_criteria_met, ensure_resolves_are_workspace_local,
    ensure_status_change_allowed, ensure_task_can_enter_workflow_as_system,
    ensure_task_can_enter_workflow_honouring_schedule, ensure_task_has_execution_plan,
    guard_open_approval_decision, in_progress_transition_requires_plan,
    is_application_consent_actor, is_operator_rescue_close, live_local_run_owning,
    reject_blocked_task_for_triage_decision, reject_task_with_identity,
    run_deferred_approval_effects, start_task_as_system, task_status_transition_allowed,
    task_status_transition_required_field, transition_task_to_backlog_with_identity,
    workflow_admissible_statuses,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use transition::{
    EXTERNAL_MERGE_SETTLED_EVENT, TaskStartRequest, archive_task_as_operator, delete_task_guarded,
    infra_blocked_tasks, reject_task, requeue_cleared_infra_blocked_tasks,
    start_task_with_identity_and_crew,
};
pub(crate) use update::{
    TaskFieldWriter, admit_agent_artifact, task_field_writer, update_task,
    update_task_as_application, update_task_as_decision_automation, update_task_as_precedent,
    update_task_as_system, update_task_with_owner, validate_and_normalize_task_field_edits,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use update::{
    force_update_task_with_identity, update_task_as_human, update_task_from_activity,
    update_task_with_identity,
};
#[cfg(not(feature = "test-support"))]
pub(crate) use write_response::{
    DashboardPageReads, TaskWriteMetadata, TaskWriteResponsePolicy, active_task_triage_map,
    job_run_is_locally_navigable, link_pull_requests, mark_readiness_preparing,
    screened_task_write_response_json, summary_status_transitions,
    task_detail_with_dashboard_extras, task_write_response_from_tool_answer,
    task_write_response_json, tasks_in_pilot_preparation,
};
pub(crate) use write_response::{
    TaskFieldProjection, task_fields_response_json_projected,
    task_fields_response_json_projected_hydrated, task_reference_status_index,
};
// Surface re-exports: what the CLI, dashboard and composition name from this subject.
pub use crate::application::task::{
    LockContentionReport, PostDeployOperatorRecord, PostDeployRecordRefusal, ProposedTaskInput,
    TaskAddParams, TaskArtifactRead, TaskListFilter, TaskListQuery, TaskListResultPolicy,
    TaskListResultProfile, TaskUpdateParams, TransientInfraBlockedTask, artifact_put_result,
};
pub use crate::application::task_bundle::migration::{
    ExportSelection, ImportAction, ImportConflictPolicy,
};
pub use crate::application::task_bundle::publication::{
    AttachmentPolicy, AttachmentPolicyKind, PublicationFreshness, PublicationInspection,
    PublicationPublishOutcome, PublicationPublishStatus, PublicationRecoveryCompleteness,
    PublicationRenderAuthority, ScannerFailureBehavior,
};
pub use crate::unit::backlog_forecast::BacklogForecastHistory;
pub use external_merge::{ExternalMergeSettlement, ExternalMergeSettlementProfile};

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use add::{add_task, add_task_with_identity, validate_required_tools};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use blocked_recovery::{
    BLOCKED_TASK_RECOVERY_JOB, BlockedRecoveryInput, EpisodeDisposition, FinalRecoveryRecord,
    RecheckKind, blocked_next_step, blocked_recovery_view, recheck_blocked_tasks,
};
#[cfg(feature = "test-support")]
pub use decision::answer_checkpoint::with_decision_answer_checkpoint;
#[cfg(feature = "test-support")]
pub use decision::raise::AgentDecisionRaise;
#[cfg(feature = "test-support")]
pub use decision::raise::raise_checkpoint::with_decision_raise_checkpoint;
#[cfg(feature = "test-support")]
pub use decision::rules::{
    CorpusDecisionDocument, CorpusDecisionRule, CorpusDigest, CorpusRuleStatus,
    citable_decision_rules, corpus_content_digest, parse_decision_rules,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use decision::{
    DecisionListProfile, answer_decision_request_as_human, decision_request_shown,
    get_decision_request, get_task_decision_requests, list_decision_requests,
    list_decision_requests_projected, open_decisions_json, raise_agent_decision_request,
    reverse_decision_answer, set_decision_rule_auto,
};
#[cfg(feature = "test-support")]
pub use decision_channel::dkim::DkimTxtResolver;
#[cfg(feature = "test-support")]
pub use decision_channel::dkim::test_support::with_decision_dkim_resolver;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use decision_channel::{
    DecisionDigest, DecisionSubmitCaller, DecisionSubmitParams, decision_digest,
    list_decision_channels, mint_decision_token, register_decision_channel,
    register_decision_channel_with_dkim_requirement, revoke_decision_channel,
    rotate_decision_channel_key, submit_decision_via_channel,
    submit_decision_via_channel_with_resolver,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use desktop::{desktop_task_snapshot, desktop_task_write};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use escalation_triage_step::{
    PilotWarningDecision, PilotWarningTriageRequest, pilot_warning_candidates_json,
    record_pilot_warning_triage,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use external_merge::{
    LANDING_FOLLOW_UP_EVENT, LandingFollowUp, land_completion_authorized_tasks,
    land_task_pull_request, refresh_task_pull_request, settle_externally_merged_task,
    settle_externally_merged_tasks, settle_recovered_claim_merge,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use final_recovery::{
    FINAL_RECOVERY_REQUEUED_EVENT, FinalRecoveryCompletion, FinalRecoveryOutcome,
    FinalRecoveryRequest, FinalRecoveryRequeueBound, apply_final_recovery, final_recovery_revision,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use mutation_audit::{
    TASK_MUTATION_AUDIT_COMMAND, TaskMutationAudit, audit_status_for_task_mutation_error,
    record_task_mutation_audit, resolve_task_mutation_audit_role, with_task_write_provenance,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use provider_limit::{provider_limits_view, short_time};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use requeue::{
    discard_task_candidate_as, requeue_blocked_task, requeue_blocked_task_as,
    task_has_discardable_candidate,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use screened::{
    ScreenedTaskWrite, TaskUpdateIdentity, TaskWriteScreen, add_task_screened,
    approve_task_dashboard_screened, approve_task_screened, update_task_screened,
    update_task_screened_with_note,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use transition::{
    EXTERNAL_MERGE_SETTLED_EVENT, TaskStartRequest, approve_task, archive_task_as_operator,
    delete_task, delete_task_guarded, infra_blocked_tasks, reject_task,
    requeue_cleared_infra_blocked_tasks, start_task, start_task_with_identity_and_crew,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use update::{
    force_update_task_with_identity, update_task_as_human, update_task_from_activity,
    update_task_with_identity,
};
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use write_response::{
    DashboardPageReads, TaskWriteMetadata, TaskWriteResponsePolicy, active_task_triage_map,
    job_run_is_locally_navigable, link_pull_requests, mark_readiness_preparing,
    screened_task_write_response_json, summary_status_transitions,
    task_detail_with_dashboard_extras, task_write_response_from_tool_answer,
    task_write_response_json, tasks_in_pilot_preparation,
};
// Entry points a shipped build reaches only through `exec`; fixtures drive them directly.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use pilot::{
    has_resolvable_pilot_admission_hold, task_pilot_blocker_warnings, task_pilot_warning_findings,
};

macro_rules! outcome_accessors {
    ($($(#[$doc:meta])* $method:ident => $variant:ident($inner:ty)),* $(,)?) => {
        impl Outcome {
            $(
                $(#[$doc])*
                pub fn $method(self) -> Result<$inner, crate::Error> {
                    match self {
                        Self::$variant(inner) => Ok(inner),
                        _ => Err(unexpected_outcome(stringify!($variant))),
                    }
                }
            )*
        }
    };
}

/// One task command.
pub enum Command<'a> {
    /// A verb of the task operation registry.
    Operation(TaskVerb, Input<'a>),
    /// A verb of the decision operation registry.
    Decision(DecisionVerb, Input<'a>),
    /// Archive a task in any status.
    Archive(Archive),
    /// Every task carrying the tags, each with its history.
    Flow {
        /// Tags a task must carry; none selects every task.
        tags: Vec<String>,
        /// Only tasks of this type.
        task_type: Option<TaskType>,
    },
    /// The lock contention across the backlog: `orbit task locks contention`.
    Contention,
    /// The infra-blocked tasks, requeueing the cleared ones on `confirm`.
    RecheckBlocked {
        /// Return the cleared tasks to backlog.
        confirm: bool,
    },
    /// Settle tasks whose delivery pull request merged outside Orbit.
    SettleMerged(SettleMerged),
    /// Pack task bundles into an archive.
    Export {
        /// Task-registry workspace to export from; the bound one when absent.
        task_workspace: Option<String>,
        /// Which tasks to export.
        selection: ExportSelection,
        /// The archive to write.
        output: PathBuf,
    },
    /// Unpack an archive of task bundles.
    Import {
        /// The archive to read.
        archive: PathBuf,
        /// Task-registry workspace to import into; the bound one when absent.
        task_workspace: Option<String>,
        /// What to do with a task id that already exists.
        on_conflict: ImportConflictPolicy,
    },
    /// Rebuild the task index from the bundles on disk.
    Reindex {
        /// Task-registry workspace to reindex; the bound one when absent.
        task_workspace: Option<String>,
    },
    /// The task-publication and recovery workflow.
    Publication(Publication),
    /// A record the dashboard's operator writes that has no registry verb.
    Record(DashboardWrite),
    /// A read model the dashboard takes.
    Read(Read),
}

impl Command<'static> {
    /// The command of one dashboard write. A write that is a registry verb
    /// is that verb's command, so it ends in the arm the command line and
    /// the tool reach.
    pub fn dashboard(write: DashboardWrite) -> Self {
        let input = |write| Input {
            request: Request::Dashboard(Box::new(write)),
        };
        match &write.action {
            DashboardAction::Add { .. } => Self::Operation(TaskVerb::Add, input(write)),
            DashboardAction::Update { .. }
            | DashboardAction::Comment { .. }
            | DashboardAction::Approve { .. } => Self::Operation(TaskVerb::Update, input(write)),
            DashboardAction::Reject { .. } => Self::Operation(TaskVerb::Reject, input(write)),
            DashboardAction::Requeue { .. } => Self::Operation(TaskVerb::Requeue, input(write)),
            DashboardAction::AnswerDecision { .. } => {
                Self::Decision(DecisionVerb::Answer, input(write))
            }
            DashboardAction::Archive { .. }
            | DashboardAction::SettleMerged { .. }
            | DashboardAction::PilotAdmission { .. }
            | DashboardAction::PostDeploy { .. }
            | DashboardAction::Propose(_) => Self::Record(write),
        }
    }
}

/// What a registry verb is called with.
pub struct Input<'a> {
    request: Request<'a>,
}

/// The form a registry verb's request arrived in.
enum Request<'a> {
    /// Fields under the verb's spec, from a command line or a server.
    Fields(Value),
    /// The call the generic tool entry admitted.
    Tool(Value, Box<ToolCall<'a>>),
    /// A typed write from the dashboard.
    Dashboard(Box<DashboardWrite>),
}

impl Input<'static> {
    /// A request's fields, named as the verb's spec names them.
    pub fn new(fields: Map<String, Value>) -> Self {
        Self {
            request: Request::Fields(Value::Object(fields)),
        }
    }
}

impl<'a> Input<'a> {
    /// The call the generic tool entry admitted: its input and its caller.
    pub(crate) fn from_tool_entry(input: Value, call: ToolCall<'a>) -> Self {
        Self {
            request: Request::Tool(input, Box::new(call)),
        }
    }

    /// The fields a request names, for the audit row's target.
    fn fields(&self) -> &Value {
        match &self.request {
            Request::Fields(fields) | Request::Tool(fields, _) => fields,
            Request::Dashboard(_) => &Value::Null,
        }
    }
}

/// Everything the tool entry knows about *who* is making a call.
///
/// Grouped rather than passed as four more parameters because the flows
/// consume different subsets of it: attribution for a persisted record, the
/// reservation owner for a lock write, and the session itself for the one
/// operation whose decision depends on the caller.
pub(crate) struct ToolCaller<'a> {
    pub(crate) session_context: &'a ToolSessionContext,
    pub(crate) agent: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) reservation_owner: Option<ReservationOwnerContext>,
    /// The managed activity the dispatching host attested for this call.
    pub(crate) activity: Option<&'a ActivityBinding>,
}

/// A tool call as the generic tool entry admitted it.
pub(crate) struct ToolCall<'a> {
    pub(crate) caller: ToolCaller<'a>,
    /// The caller holds operator capability and names no agent.
    pub(crate) operator: bool,
    /// The authenticated resident cycle's action key, when one made the call.
    pub(crate) resident_action_key: Option<&'a str>,
    pub(crate) resident_ticket: Option<&'a ResidentActionTicket>,
}

/// Archive one task.
pub struct Archive {
    /// The task.
    pub id: String,
    /// Archive even if a live local run owns the task.
    pub force: bool,
}

/// Which merged deliveries to settle.
pub enum SettleMerged {
    /// Every task whose delivery merged recently.
    All,
    /// One task, reading each of its pull requests.
    Task {
        /// The task.
        id: String,
    },
    /// One task whose refused follower handoff was rescued by hand.
    RecoveredClaim {
        /// The task.
        id: String,
        /// The owner-recovered follower claim.
        claim: String,
        /// The merged delivery pull request.
        pull_request: u64,
        /// The original published head commit the operator attests.
        published_head: String,
    },
}

/// One command of the task-publication workflow.
pub enum Publication {
    /// Publish the bound workspace's task snapshot.
    Publish {
        /// What to do with attachments.
        policy: AttachmentPolicy,
    },
    /// The bound publication's recorded and remote state.
    Status,
    /// Read a published snapshot.
    Inspect(PublicationSource),
    /// Restore a published snapshot into this workspace's task store.
    Restore {
        /// The snapshot to restore.
        source: PublicationSource,
        /// Accept a destination that already holds the identical snapshot.
        allow_identical_retry: bool,
    },
}

/// The publication a consumer names.
#[derive(Clone)]
pub struct PublicationSource {
    /// The workspace the snapshot was published from.
    pub workspace_id: String,
    /// The source repository's remote.
    pub source_repository_fingerprint: String,
    /// The publication.
    pub publication_id: String,
    /// The machine holding publication authority.
    pub authority_machine_id: String,
    /// The publication remote.
    pub remote: String,
    /// The publication branch.
    pub branch: String,
    /// One commit of the publication; its tip when absent.
    pub commit: Option<String>,
}

/// One write from the dashboard, and what its mutation row records.
pub struct DashboardWrite {
    /// The mutation row's verb.
    pub verb: &'static str,
    /// The record the request names, when it names one.
    pub target_id: Option<String>,
    /// The forwarding caller, when the request came through another host.
    pub caller: Option<String>,
    /// The role recorded for the write; resolved from `model` when absent.
    pub role: Option<String>,
    /// The model the request attributes the write to.
    pub model: Option<String>,
    /// The mutation row's detail.
    pub detail: Value,
    /// What to write.
    pub action: DashboardAction,
}

/// What one dashboard write does.
pub enum DashboardAction {
    /// Create a task.
    Add {
        /// The task's fields.
        params: Box<TaskAddParams>,
        /// Store context selectors whose targets do not exist yet.
        allow_missing_context: bool,
    },
    /// Apply a partial update.
    Update {
        /// The task.
        id: String,
        /// The fields to change.
        params: Box<TaskUpdateParams>,
        /// Store context selectors whose targets do not exist yet.
        allow_missing_context: bool,
        /// Whether a status change follows the lifecycle table.
        authority: TaskUpdateAuthority,
        /// The note recorded with a status change.
        status_note: Option<String>,
    },
    /// Append a human comment.
    Comment {
        /// The task.
        id: String,
        /// The comment.
        message: String,
        /// The human author.
        author: String,
    },
    /// Approve a task in review.
    Approve {
        /// The task.
        id: String,
        /// The approval note.
        note: Option<String>,
        /// A comment recorded with the approval.
        comment: Option<String>,
    },
    /// Reject a task.
    Reject {
        /// The task.
        id: String,
        /// The rejection note.
        note: String,
        /// A comment recorded with the rejection.
        comment: Option<String>,
    },
    /// Return a blocked task to backlog, or discard its candidate.
    Requeue {
        /// The task.
        id: String,
        /// Why; recorded with the decision.
        reason: String,
        /// Discard the published candidate instead of resuming it.
        discard_candidate: bool,
        /// The actor recorded in task history.
        actor: &'static str,
    },
    /// Answer a decision request as a human.
    AnswerDecision {
        /// The decision request.
        id: String,
        /// The chosen answer.
        answer: String,
        /// A note recorded with the answer.
        note: Option<String>,
        /// The human author.
        author: String,
    },
    /// Archive a task in any status.
    Archive {
        /// The task.
        id: String,
        /// Archive even if a live local run owns the task.
        force: bool,
    },
    /// Settle one task whose delivery merged outside Orbit.
    SettleMerged {
        /// The task.
        id: String,
        /// The actor recorded in task history.
        actor: &'static str,
    },
    /// Record the operator's pilot admission verdict.
    PilotAdmission {
        /// The task.
        id: String,
        /// The verdict and its evidence.
        record: PilotAdmissionOperatorRecord,
        /// The actor recorded in task history.
        actor: &'static str,
    },
    /// Record a post-deploy criterion's measurement.
    PostDeploy {
        /// The task.
        id: String,
        /// The criterion, its outcome and the evidence.
        record: PostDeployOperatorRecord,
        /// The actor recorded in task history.
        actor: &'static str,
    },
    /// Create a proposed task from a frozen submission.
    Propose(Box<ProposedTaskInput>),
}

/// One read model of the dashboard.
pub enum Read {
    /// Task pages of the bound workspace.
    Pages {
        /// Names the pages. It receives the workspace's id, which a
        /// continuation cursor is bound to.
        select: PageSelect,
        /// A task whose detail the page holding it answers.
        detail: Option<String>,
        /// The riskiness model the rows and the detail are estimated from.
        riskiness: Option<Arc<TaskRiskinessModel>>,
        /// Whether the detail reports a published candidate.
        detail_candidate: bool,
    },
    /// One task's row, with the statuses of its dependencies.
    Row {
        /// The task.
        id: String,
    },
    /// The dashboard's detail of a row this workspace answered.
    Detail {
        /// The row.
        read: Box<RowRead>,
        /// The riskiness model the detail is estimated from.
        riskiness: Option<Arc<TaskRiskinessModel>>,
        /// Whether the detail reports a published candidate.
        include_candidate: bool,
    },
    /// The dashboard's summary rows of this workspace's tasks, in order.
    Rows(Box<RowsRead>),
    /// The live lock and reservation snapshot.
    Locks,
    /// The status distribution of tasks per complexity.
    CompletionByComplexity,
}

/// Names the task pages to read once the workspace's id is known.
pub struct PageSelect(Box<SelectPages>);

/// Names the pages of the workspace whose id it is called with.
type SelectPages = dyn FnOnce(&str) -> Result<PageSelection, OrbitError> + Send;

impl PageSelect {
    /// Select pages with `select`, called with the bound workspace's id.
    pub fn new(
        select: impl FnOnce(&str) -> Result<PageSelection, OrbitError> + Send + 'static,
    ) -> Self {
        Self(Box::new(select))
    }
}

/// The task pages one read asks for.
pub enum PageSelection {
    /// One page.
    One(TaskListQuery),
    /// One page per filter and limit, selected in one batch under `query`.
    Sections {
        /// The fields every section shares.
        query: TaskListQuery,
        /// Each section's filter and limit.
        sections: Vec<(TaskListFilter, usize)>,
    },
}

/// What a command answers.
pub enum Outcome {
    /// A registry verb's answer, or another JSON document.
    Answer(Value),
    /// A tool call's answer and the id it persisted, for the tool entry.
    ToolAnswer(Value, Option<String>),
    /// A task write from the command line.
    Written(Box<Written>),
    /// A lock reservation's answer; a refused one exits non-zero.
    Reservation(Value),
    /// A task's full record, with what the command line shows beside it.
    Shown(Box<Shown>),
    /// Tasks with their histories.
    Flow(Vec<(Task, Vec<TaskHistoryEntry>)>),
    /// The backlog's lock contention report.
    Contention(LockContentionReport),
    /// The infra-blocked tasks and the ones requeued.
    Rechecked(Rechecked),
    /// The settled tasks.
    Settled(Vec<ExternalMergeSettlement>),
    /// What an export packed.
    Exported(ExportOutcome),
    /// What an import unpacked.
    Imported(ImportOutcome),
    /// What a reindex rebuilt.
    Reindexed(ReindexOutcome),
    /// A published snapshot and its binding.
    Published(Box<(WorkspacePublicationBinding, PublicationPublishOutcome)>),
    /// A publication binding and, once it has a snapshot, the remote's.
    PublicationStatus(Box<(WorkspacePublicationBinding, Option<PublicationInspection>)>),
    /// A published snapshot.
    Inspected(Box<PublicationInspection>),
    /// What a restore wrote.
    Restored(PublicationRestoreOutcome),
    /// A decision request after a write.
    DecisionRequest(Box<DecisionRequest>),
    /// A decision channel after a write.
    Channel(DecisionChannelInfo),
    /// This host's decision channels.
    Channels(Vec<DecisionChannelInfo>),
    /// A decision apply tool after an allow or revoke.
    ApplyTool(Box<DecisionApplyTool>),
    /// This host's allowed decision apply tools.
    ApplyTools(Vec<DecisionApplyTool>),
    /// A dashboard write that answers the task.
    Screened(Box<ScreenedWrite>),
    /// A task after a record was written on it.
    Task(Box<Task>),
    /// The id of a created task.
    Created(String),
    /// A write with nothing to answer.
    Done,
    /// Task pages.
    Pages(TaskPages),
    /// One task's row.
    Row(Box<RowRead>),
    /// Rendered task rows.
    Rows(Vec<Value>),
    /// Task counts per complexity.
    Completion(Vec<TaskCompletionByComplexity>),
}

/// A command-line task write: the stored task's full record and the write's
/// notices.
pub struct Written {
    /// The full-record projection of the stored task.
    pub document: Value,
    /// The stored task.
    pub task: Task,
    /// The write's warnings.
    pub warnings: Vec<String>,
    /// Context selectors stored without a verified target.
    pub context_files_unverified: Vec<String>,
}

/// A task's full record as the command line shows it.
pub struct Shown {
    /// The tool's answer.
    pub answer: Value,
    /// The registered workspace the record was read from: its id and name.
    pub workspace: Option<(String, String)>,
    /// The status of each relation target that has one.
    pub relation_statuses: BTreeMap<String, TaskStatus>,
    /// The task's run, when it is active or in review and names one. `None`
    /// inside means the run could not be read.
    pub run: Option<Option<JobRun>>,
}

/// The infra-blocked tasks of one recheck.
pub struct Rechecked {
    /// Tasks blocked by a missing provider launcher.
    pub found: Vec<InfraBlockedTask>,
    /// Tasks blocked by transient infrastructure.
    pub transient: Vec<TransientInfraBlockedTask>,
    /// The launcher-blocked tasks this recheck requeued.
    pub requeued: Vec<InfraBlockedTask>,
    /// The transient-blocked tasks this recheck requeued.
    pub transient_requeued: Vec<TransientInfraBlockedTask>,
}

/// A dashboard write that answers the task it wrote.
pub struct ScreenedWrite {
    /// The write.
    pub written: ScreenedTaskWrite,
    /// The dashboard's full record of the task. The write stands when the
    /// record cannot be rendered.
    pub document: Result<Value, OrbitError>,
    /// The human crew the task is assigned to, when it is one.
    pub human_crew: Option<HumanCrew>,
}

/// Task pages of one workspace.
pub struct TaskPages {
    /// The workspace's id.
    pub workspace_id: String,
    /// The pages, in the order they were selected. A failed read is
    /// answered beside the workspace, which was resolved.
    pub pages: Result<Vec<PageRead>, OrbitError>,
}

/// One task page, rendered for the dashboard.
pub struct PageRead {
    /// The page.
    pub page: TaskPage,
    /// The summary row of each of the page's tasks, in page order.
    pub items: Vec<Value>,
    /// The detail of the read's `detail` task, when this page holds it.
    pub detail: Option<Result<Value, OrbitError>>,
}

/// Rows of one workspace to render as dashboard summary rows.
pub struct RowsRead {
    /// The rows.
    pub rows: Vec<TaskRow>,
    /// The status of each dependency of the rows.
    pub dependency_statuses: BTreeMap<String, TaskStatus>,
    /// Delivery attention per task id.
    pub delivery_attention: BTreeMap<String, Value>,
    /// The local run branch per task id.
    pub run_branches: BTreeMap<String, String>,
    /// The riskiness model the rows are estimated from.
    pub riskiness: Option<Arc<TaskRiskinessModel>>,
}

/// One task's row.
pub struct RowRead {
    /// The row.
    pub row: TaskRow,
    /// The status of each of the task's dependencies. A failed lookup is
    /// answered beside the row, which was read.
    pub dependency_statuses: Result<BTreeMap<String, TaskStatus>, OrbitError>,
}

outcome_accessors! {
    /// The JSON answer.
    into_answer => Answer(Value),
    /// The command-line task write.
    into_written => Written(Box<Written>),
    /// The lock reservation's answer.
    into_reservation => Reservation(Value),
    /// The task record the command line shows.
    into_shown => Shown(Box<Shown>),
    /// The tasks with their histories.
    into_flow => Flow(Vec<(Task, Vec<TaskHistoryEntry>)>),
    /// The lock contention report.
    into_contention => Contention(LockContentionReport),
    /// The rechecked infra-blocked tasks.
    into_rechecked => Rechecked(Rechecked),
    /// The settled tasks.
    into_settled => Settled(Vec<ExternalMergeSettlement>),
    /// The export.
    into_exported => Exported(ExportOutcome),
    /// The import.
    into_imported => Imported(ImportOutcome),
    /// The reindex.
    into_reindexed => Reindexed(ReindexOutcome),
    /// The published snapshot and its binding.
    into_published => Published(Box<(WorkspacePublicationBinding, PublicationPublishOutcome)>),
    /// The publication binding and the remote's snapshot.
    into_publication_status =>
        PublicationStatus(Box<(WorkspacePublicationBinding, Option<PublicationInspection>)>),
    /// The published snapshot.
    into_inspected => Inspected(Box<PublicationInspection>),
    /// The restore.
    into_restored => Restored(PublicationRestoreOutcome),
    /// The decision request.
    into_decision_request => DecisionRequest(Box<DecisionRequest>),
    /// The decision channel.
    into_channel => Channel(DecisionChannelInfo),
    /// The decision channels.
    into_channels => Channels(Vec<DecisionChannelInfo>),
    /// The decision apply tool.
    into_apply_tool => ApplyTool(Box<DecisionApplyTool>),
    /// The decision apply tools.
    into_apply_tools => ApplyTools(Vec<DecisionApplyTool>),
    /// The dashboard write and its record.
    into_screened => Screened(Box<ScreenedWrite>),
    /// The task.
    into_task => Task(Box<Task>),
    /// The created task's id.
    into_created => Created(String),
    /// The task pages.
    into_pages => Pages(TaskPages),
    /// The task row.
    into_row => Row(Box<RowRead>),
    /// The rendered task rows.
    into_rows => Rows(Vec<Value>),
    /// The task counts per complexity.
    into_completion => Completion(Vec<TaskCompletionByComplexity>),
}

impl Outcome {
    /// A tool call's answer and the id it persisted.
    pub(crate) fn into_tool_answer(self) -> Result<(Value, Option<String>), crate::Error> {
        match self {
            Self::ToolAnswer(value, persisted) => Ok((value, persisted)),
            _ => Err(unexpected_outcome("ToolAnswer")),
        }
    }
}

/// Why a task command failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The flow that ran the command failed.
    #[error(transparent)]
    Flow(#[from] OrbitError),
}

impl From<Error> for crate::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::Flow(error) => error,
        }
    }
}

struct TaskApp<'a>(PhantomData<&'a ()>);

impl<'a> App for TaskApp<'a> {
    type Command = Command<'a>;
    type Outcome = Outcome;
    type Error = Error;

    fn operation(command: &Command<'a>) -> Operation {
        surface::operation(command)
    }

    fn run(core: &Core, command: Command<'a>) -> Result<Outcome, Error> {
        let runtime = core.runtime();
        let outcome = match command {
            Command::Operation(verb, input) => match input.request {
                Request::Tool(fields, call) => operation::dispatch(runtime, *call, verb, fields)
                    .map(|(value, persisted)| Outcome::ToolAnswer(value, persisted)),
                Request::Fields(fields) => surface::operation_fields(core, verb, fields),
                Request::Dashboard(write) => web::write(runtime, *write),
            },
            Command::Decision(verb, input) => match input.request {
                Request::Tool(fields, call) => decision_dispatch::dispatch(
                    runtime,
                    verb,
                    fields,
                    call.caller.session_context,
                    call.caller.agent.as_deref(),
                    call.caller.model.as_deref(),
                    call.resident_action_key,
                )
                .map(|value| Outcome::ToolAnswer(value, None)),
                Request::Fields(fields) => surface::decision_fields(core, verb, fields),
                Request::Dashboard(write) => web::write(runtime, *write),
            },
            Command::Archive(archive) => surface::archive(runtime, archive),
            Command::Flow { tags, task_type } => surface::flow(runtime, &tags, task_type),
            Command::Contention => runtime
                .task_lock_contention(&[TaskStatus::Backlog])
                .map(Outcome::Contention),
            Command::RecheckBlocked { confirm } => surface::recheck_blocked(runtime, confirm),
            Command::SettleMerged(settle) => surface::settle_merged(runtime, settle),
            Command::Export {
                task_workspace,
                selection,
                output,
            } => runtime
                .export_tasks(task_workspace.as_deref(), selection, &output)
                .map(Outcome::Exported),
            Command::Import {
                archive,
                task_workspace,
                on_conflict,
            } => runtime
                .import_tasks(&archive, task_workspace.as_deref(), on_conflict)
                .map(Outcome::Imported),
            Command::Reindex { task_workspace } => runtime
                .reindex_tasks(task_workspace.as_deref())
                .map(Outcome::Reindexed),
            Command::Publication(command) => publication::run(runtime, command),
            Command::Record(write) => web::write(runtime, write),
            Command::Read(read) => web::read(runtime, read),
        };
        outcome.map_err(Error::Flow)
    }

    fn exit_code(outcome: &Outcome) -> i32 {
        match outcome {
            Outcome::Reservation(value) if value["reserved"].as_bool() != Some(true) => 3,
            _ => 0,
        }
    }

    fn session_audit(command: &Command<'a>) -> Option<SessionAudit<Outcome>> {
        let write = match command {
            Command::Operation(_, input) | Command::Decision(_, input) => match &input.request {
                Request::Dashboard(write) => write.as_ref(),
                Request::Fields(_) | Request::Tool(..) => return None,
            },
            Command::Record(write) => write,
            _ => return None,
        };
        Some(audit::writer(write))
    }
}

/// A command answered another outcome than the one its surface renders.
fn unexpected_outcome(expected: &str) -> crate::Error {
    OrbitError::Execution(format!(
        "task command answered an outcome other than {expected}"
    ))
}

/// Run one task command: authorize it, audit it, run it.
pub fn exec<'a>(core: &Core, command: Command<'a>) -> Result<Outcome, crate::Error> {
    exec::run::<TaskApp<'a>>(core, command)
}
