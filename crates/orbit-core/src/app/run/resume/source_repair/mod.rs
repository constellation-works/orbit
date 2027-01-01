//! Authenticate and admit owner-local published-candidate recovery.

mod admission;
mod adoption;
mod base_only_merge;
mod certified_rebase;
mod completion;
mod escalated_publication;
mod handoff;
mod identity;
mod inline_publication;
mod observation;
mod pre_worktree;
mod proof;
mod publication;
mod published_owner;
mod reconciliation;
mod requeue_route;
mod resident;
mod resumed_recovery;
mod successor;
mod task_crew;

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_store::contract::JobRunQuery;
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    CommitObservationStatus, JobRun, JobRunState, JobV2, JobV2StepBody, PipelineState,
    SOURCE_REPAIR_KEY, SOURCE_REPAIR_LINKED, SourceRepairAdmission, SourceRepairBinding,
    SourceRepairLink,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use crate::app::run::{RunOwnerLiveness, run_finished_and_owner_stopped, run_owner_liveness};
use crate::runtime::Stored;
use crate::runtime::run_input::carried_task_ids;
use admission::source_repair_definition;
use admission::{
    digest, field, refuse, refuse_operator_decision, refuse_run_state, run_evidence_digest,
    task_digest, task_pr_association,
};
use adoption::conflict as adoption_conflict;
use adoption::source_repair_adopted_binding_with;
use certified_rebase::certified_rebase_tip;
use completion::authenticate_quota_completion;
use handoff::{HandoffReads, observe_handoff_publication, observe_handoff_publication_with};
use identity::bind_source_publication_with;
use inline_publication::{
    observe_inline_repair_lineage, observe_retained_patch, retained_patch_unchanged,
};
use observation::{
    PublicationMode, held_completion_retry_lineage, observe_escalated_publication_with,
    observe_held_retry_source, observe_published_source,
};
use proof::authenticate_publication_chain_with;
use published_owner::{
    footprint_held_adopted_source_with, footprint_held_adoption, owner_source_identity,
    published_owner_requeue_record_with, read_owner_publication_binding_with,
    require_current_requeue_source, stopped_failed_requeue_source_with,
};
use reconciliation::{source_repair_linked_run, source_repair_reservation_digests};
use requeue_route::RefusedRecovery;
use resident::{
    check_resident_delivery_recovery, require_resident_review_conflict,
    submit_resident_quota_completion,
};
use resumed_recovery::{resumed_recovery, source_owner_unchanged};
use successor::{
    observe_source_successor, observe_successor_member, refuse_active_task_deliveries,
    refuse_unacknowledged_newer_deliveries, repairable_published_source,
    source_successor_unchanged,
};

pub(crate) use admission::{
    DeliveryRecoveryAuthority, pipeline_conflict_source_repair_route, source_repair_request,
    submit_delivery_recovery, validate_source_repair_admission,
};
pub(crate) use completion::{
    authenticate_published_completion, classify_published_completion, published_completion_policy,
};
pub(crate) use escalated_publication::{
    escalated_publication_local_gate, escalated_publication_local_gate_with,
    escalated_publication_requeue_record_with,
};
pub(crate) use inline_publication::source_repair_retained_patch;
pub(crate) use pre_worktree::{
    PreWorktreeStopRestoration, SOURCE_REPAIR_PRE_WORKTREE_FAILED_EVENT,
    SOURCE_REPAIR_PRE_WORKTREE_STOPPED_EVENT, is_source_repair_linked_coupling,
    pre_worktree_failed_source_repair_from_status, reassess_unchanged_candidate_completion_hold,
};
pub(crate) use proof::{desktop_native_publication_proof, stopped_native_settlement_proof};
pub(crate) use published_owner::PublishedResume;
pub(crate) use published_owner::{
    failure_handoff_local_gate, failure_handoff_requeue_record_with,
    footprint_held_settlement_source, has_kept_publication, held_forge_observation_source,
    owner_publication_binding, owner_published_candidate, preservation_to_append_with,
    published_owner_requeue_record, published_owner_requeue_refusal, published_resume,
    published_resume_for_settlement, read_owner_publication_binding, recorded_push,
    unbound_publication_on_record_with,
};
pub(crate) use resident::record_completion_core_quota_hold;

/// The newest exact task pipeline delivery, without hydrating its steps.
pub(in crate::app::run::resume::source_repair) fn newest_delivery(
    rt: &Stored,
    task: &Task,
) -> Result<Option<JobRun>, OrbitError> {
    let newest = rt.stores().jobs().list_job_runs_filtered(&JobRunQuery {
        job_id: Some(orbit_types::workflow::TASK_PR_PIPELINE_JOB.into()),
        task_id: Some(task.id.clone()),
        limit: Some(1),
        include_steps: false,
        ..Default::default()
    })?;
    Ok(newest.into_iter().next())
}
