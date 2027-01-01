mod delivery_recovery;
mod helper;
mod observe;
mod reconcile_pending;
mod submit;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::Utc;
use orbit_common::governance::authorization::agent_context_declared;
use orbit_common::protocol::tool_input::required_string;
use orbit_common::security::release::sha256_hex;
use orbit_common::{OrbitError, SourceRepairAuthorityRefusal, SourceRepairRunStateRefusal};
use orbit_engine::TaskAutomationUpdate;
use orbit_engine::{HostEnvironment, RunLifecycle};
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::{
    self, JobRun, JobRunState, JobV2, PR_AUTO_FIX_BUDGET, PipelineState,
    RESIDENT_SOURCE_REPAIR_PROVENANCE, ReviewAdmission, SOURCE_REPAIR_KEY, SOURCE_REPAIR_LINKED,
    SOURCE_REPAIR_RESERVED, SourceRepairAdmission, SourceRepairBinding, SourceRepairLink,
    is_claimed_run, pr_auto_fix_attempts,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::adoption_conflict::reservation_ended_in_blocked_adoption_conflict;
use super::pre_worktree::{
    SOURCE_REPAIR_PRE_WORKTREE_RECOVERED_EVENT, latest_pre_worktree_failed_repair_for_source,
    latest_recoverable_repair_stop_for_source, prior_completion_hold_across_pre_worktree_repairs,
    reassess_unchanged_candidate_completion_hold, reservation_ended_in_pre_worktree_failure,
    stranded_pre_worktree_readmission_from_status,
};
use super::{
    PublicationMode, RefusedRecovery, check_resident_delivery_recovery,
    held_completion_retry_lineage, observe_held_retry_source, observe_inline_repair_lineage,
    observe_published_source, observe_retained_patch, observe_source_successor,
    refuse_active_task_deliveries, refuse_unacknowledged_newer_deliveries,
    repairable_published_source, require_current_requeue_source, require_resident_review_conflict,
    resumed_recovery, retained_patch_unchanged, source_owner_unchanged, source_repair_linked_run,
    source_repair_reservation_digests, source_successor_unchanged,
    submit_resident_quota_completion,
};
use crate::app::run::PipelineSubmission;
use crate::app::run::ReviewAdmissionHook;
use crate::app::run::resume::plan::ResumePlan;
use crate::app::run::resume::resume_lineage_run_ids;
use crate::app::run::{RunOwnerLiveness, run_finished_and_owner_stopped, run_owner_liveness};
use crate::app::task;
use crate::app::task::{ConflictSourceRepairRoute, EngineHostPort};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run_input::carried_task_ids;
use delivery_recovery::source_rework_policy;
use observe::{history, observe_source_repair};
use submit::{MAX_UNMET_ACCEPTANCE_BYTES, Request, submit_source_repair};

pub(crate) use delivery_recovery::{
    DeliveryRecoveryAuthority, pipeline_conflict_source_repair_route, submit_delivery_recovery,
    validate_source_repair_admission,
};
pub(super) use helper::{
    digest, field, hold_operator_source_repair_refusal, refuse, refuse_authority,
    refuse_operator_decision, refuse_run_state, run_evidence_digest, task_digest,
    task_pr_association,
};
pub(super) use observe::source_repair_definition;
pub(crate) use submit::source_repair_request;
