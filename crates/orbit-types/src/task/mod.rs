//! Task model, lifecycle status, plan, decision, artifact, readiness, and regression contracts; imports `identity` and `workflow` within `orbit-types` only (I/O-free).

mod artifacts;
mod context;
mod decision;
mod epic;
mod error;
mod fields_updated;
mod granted_tools;
mod history_note;
mod hold;
mod host_labels;
mod light_delivery;
mod model;
mod mutation_proposal;
mod os_requirement;
mod pilot_summary;
mod plan;
mod publication_only;
mod readiness;
mod receipt;
mod regression;
mod reopening;
mod reservation_owner;
mod resolves;
mod schedule;
mod severity;
mod show_fields;
mod source_location;
mod tags_changed;
mod ui_requirement;
mod work_class;

pub use artifacts::{
    ArtifactManifestFileV2, ArtifactManifestV2, ArtifactPayloadLoss, ArtifactWriter,
    CYCLIC_RELATION_TYPES, ORB_TASK_ID_MAX, TASK_ACCEPTANCE_FILE_NAME,
    TASK_ARTIFACT_FILES_DIR_NAME, TASK_ARTIFACT_MANIFEST_FILE_NAME, TASK_ARTIFACT_SCHEMA_VERSION,
    TASK_ARTIFACTS_DIR_NAME, TASK_COMMENTS_FILE_NAME, TASK_DESCRIPTION_FILE_NAME,
    TASK_ENVELOPE_FILE_NAME, TASK_EVENTS_FILE_NAME, TASK_EXECUTION_SUMMARY_FILE_NAME,
    TASK_PLAN_FILE_NAME, TaskArtifactMetadata, TaskCommentRowV2, TaskEnvelopeV2, TaskEventRowV2,
    TaskRelation, TaskRelationEdge, TaskRelationType, canonical_artifact_path, format_task_id,
    is_valid_orb_task_id, is_valid_task_id_prefix, parse_task_number, serialize_task_artifacts,
    task_id_prefix, validate_orb_task_id, validate_relative_artifact_path,
    validate_task_relations_for_source, validate_task_relations_for_sources,
};
pub use context::{
    CONTEXT_CREATION_AUTHORIZED_EVENT, CONTEXT_CREATION_GRANT_VERSION, CONTEXT_FILES_PRUNED_EVENT,
    CONTEXT_FILES_WIDENED_EVENT, ContextCreationGrant, ContextCreationHistoryEvent,
    ContextCreationState, ContextFilesWidening, ContextWideningStep, LegacyContextPruningRecord,
    MAX_CONTEXT_CREATION_SELECTORS, RECOVERY_CONTEXT_RECONCILED_EVENT, context_files_sha256,
    outstanding_recovery_selectors, released_recovery_selectors,
};
pub use decision::{
    ACCEPT_FINDINGS_ANSWER_ID, ACT_ALLOW_ACTOR, ACT_COUNCIL_ACTOR, ACT_COUNCIL_APPROVE,
    ACT_COUNCIL_BALLOT_EVENT, ACT_COUNCIL_DECLINE, ACT_COUNCIL_JOB, ACT_COUNCIL_PASS_UP,
    ACT_COUNCIL_SEATED_EVENT, ACT_COUNCIL_VERDICTS, AGENT_DECISION_MAX_OPTIONS,
    AGENT_DECISION_MIN_OPTIONS, ActAllowCitation, ActApproval, ActCouncil, ActCouncilBallot,
    ActCouncilMember, ActCouncilState, AgentDecisionOptionInput, AgentDecisionRequestError,
    BallotCheck, CODE_SCANNING_DISPOSITIONS_ARTIFACT, CODE_SCANNING_DISPOSITIONS_SCHEMA_VERSION,
    CONSENSUS_CALL_APPROVE, CONSENSUS_CALL_DECLINE, CREW_ASSIGNED_EVENT, CREW_REDRAWN_EVENT,
    CandidateResumeDecision, CandidateResumeOutcome, CandidateResumeTrigger, CiFailureCheck,
    CiFailureExcerptSignature, CiFailureIdentity, CiFailureIdentityError, CiFailureSource,
    ClaimCandidateKept, CodeScanningAlertDisposition, CodeScanningAlertEvidence,
    CodeScanningAlertEvidenceError, CodeScanningDispositionEntry, CodeScanningDispositionReport,
    CodeScanningGroupEvidence, CodeScanningGroupEvidenceError, ConsensusResolutionSource,
    CouncilBallot, CouncilPanel, CouncilRuns, CrewAssignmentCause, CrewAssignmentField,
    CrewAssignmentState, DECISION_ANSWERED_EVENT, DECISION_APPLIED_EVENT,
    DECISION_APPLY_UNKNOWN_GRACE_SECS, DECISION_DIGEST_EXPIRY_WINDOW_HOURS,
    DECISION_MODEL_CONFIRMED_EVENT, DECISION_REOPENED_EVENT, DECISION_REQUESTED_EVENT,
    DECISION_SUPERSEDED_EVENT, DECISION_TOKEN_CONSUMED_EVENT, DECISION_WITHDRAWN_EVENT,
    DEFAULT_DECISION_REQUEST_TTL_HOURS, DecisionAct, DecisionActApply, DecisionActBinding,
    DecisionActInput, DecisionActRow, DecisionActState, DecisionAction, DecisionAnswer,
    DecisionApplied, DecisionApplyOutcome, DecisionApplyProvenance, DecisionApplyRecord,
    DecisionApplyState, DecisionBinding, DecisionGate, DecisionHistoryProjection, DecisionMarks,
    DecisionOption, DecisionOptionError, DecisionOptionInput, DecisionRecommendation,
    DecisionRecommendationSource, DecisionRequest, DecisionRequestState, DecisionResolution,
    DecisionRewrite, DecisionRiskTier, DecisionSummaryAnswer, DecisionSummaryRow, DecisionUndo,
    DecisionUndoState, DesktopMutationReceipt, DesktopMutationReceiptError,
    FINAL_RECOVERY_COMPLETED_EVENT, FINAL_RECOVERY_DECIDED_EVENT, FINDING_VERIFICATION_ACTOR,
    FINDING_VERIFICATION_SCHEMA_VERSION, FINDING_VERIFIED_EVENT, FREE_FORM_ACT_KIND,
    FREE_FORM_COMMAND_MAX_CHARS, FREE_FORM_DEFAULT_TIMEOUT_SECONDS, FREE_FORM_MAX_TIMEOUT_SECONDS,
    FindingEvidence, FindingRejection, FindingVerdict, FindingVerification, FreeFormAct,
    JobStepInvocation, LandingRepairEvidence, LandingRepairLink, LandingRepairLinkStatus,
    MAX_DECISION_ACTS, MAX_LANDING_REPAIR_CAUSE_CHARS, MODEL_ANSWER_ACTOR, MODEL_ANSWER_CONFIRM,
    MODEL_ANSWER_VETO, MachineApproval, MissingLauncher, ModelAnswerCitation,
    ModelAnswerConfirmation, ModelAnswerEnablement, ModelCitedPrecedent, ORBIT_ACT_KIND,
    ORBIT_REQUEST_MECHANISM, OrbitAct, PILOT_ADMISSION_DECIDED_EVENT, PRECEDENT_ACTOR,
    PRECEDENT_BOOKKEEPING_NOTE, PilotAdmissionOperatorRecord, PilotAdmissionRecordRefusal,
    PilotAdmissionVerdict, PluginApply, PrecedentCitation, PrecedentSource,
    PublicationHistoryError, PublicationProofContainer, PublicationProofValue,
    PublicationPushCheckpoint, PublicationPushDecision, PublicationPushPerformed,
    PublicationPushProof, PublicationSettlingDecision, PublicationSettlingObservation,
    PullRequestDeliveryEvidence, RESIDENT_AUTHORITY_GRANT, RESIDENT_AUTHORITY_REJECT,
    REVIEW_SETTLED_EVENT, REVIEW_VERDICT_RECORDED_EVENT, RecordedCrewAssignment,
    RecordedEscalation, RecordedFinalRecovery, RecordedReviewFinding, RecordedReviewSettlement,
    RecordedReviewVerdict, RejectionReason, ReviewSettlementGate, RunFailureBlock, SCRIPT_ACT_KIND,
    SCRIPT_GRANT_GRANT, SCRIPT_GRANT_REJECT, ScriptAct, TaskDecision, UnknownTaskDecision,
    VerdictConfidence, VerdictSource, VerifierVerdict, agent_decision_answers,
    agent_decision_options_in_answer_order, bounded_landing_repair_cause,
    correlate_landing_repairs, current_candidate_identity, decision_answer_line,
    decision_option_answers, decision_requests_from_history, is_precedent_bookkeeping,
    missing_launcher_in, missing_launcher_message, normalize_agent_decision_topic,
    paired_final_recovery_entry, recorded_review_settlements,
};
pub use epic::{EPIC_TAG, EpicHierarchyNode, has_epic_tag, inherited_only_epic_roots};
pub use error::TaskError;
pub use fields_updated::{
    ACCEPTANCE_CRITERIA_DOCUMENT, DESCRIPTION_DOCUMENT, EXECUTION_SUMMARY_DOCUMENT, PLAN_DOCUMENT,
    TASK_FIELDS_UPDATED_EVENT, TaskDocumentKind, task_fields_updated_documents,
    task_fields_updated_note,
};
pub use granted_tools::{
    GRANTED_TOOLS_CHANGED_EVENT, GRANTED_TOOLS_FIELD, TOOL_NAMES_MIGRATED_EVENT,
    granted_tools_change_note, tool_names_migrated_note,
};
pub use history_note::history_note_summary;
pub use hold::{HOLD_RELEASED_EVENT, HOLD_SET_EVENT, TaskHold, TaskHoldInput, TaskHoldText};
pub use host_labels::{
    MAX_HOST_LABEL_BYTES, REQUIRES_LABELS_FIELD, TAG_REQUIRES_LABELS_KEY, TagLabelRequirements,
    effective_host_labels, host_labels_unavailable, host_labels_wait, missing_host_labels,
    normalize_host_labels, quoted_labels,
};
pub use light_delivery::{
    DEFAULT_LIGHT_DELIVERY_PATHS, GuardOutcome, LIGHT_DELIVERY_APPLIED_EVENT,
    LIGHT_DELIVERY_IGNORED_EVENT, LIGHT_DELIVERY_PATHS_KEY, LIGHT_DELIVERY_TAGS,
    LightDeliveryDecision, LightDeliveryJudgement, LightDeliveryReplayKey, MAX_REVIEW_SKIP_TAGS,
    REVIEW_SKIP_TAGS_KEY, RecordedLightDeliveryDecision, RecordedLightDeliveryOutcome,
    RecordedLightDeliveryReason, ReviewSkipProfile, SKIP_REVIEW_TAG, SKIP_VALIDATION_TAG,
};
pub use model::{
    ADMISSION_AFFINITY, APPROVAL_HOLD_TAGS_KEY, AdmissionAffinityReach, ArtifactPresentation,
    CANDIDATE_DISCARDED_EVENT, CANDIDATE_RESUME_EVENT, CI_FAILURE_KEY_TAG_PREFIX,
    CLAIM_CANDIDATE_KEPT_EVENT, CrewSource, DEFAULT_APPROVAL_HOLD_TAGS, DEFAULT_TASK_LIST_LIMIT,
    DELIVERY_JOB_TAG_PREFIX, DERIVED_EXECUTION_SUMMARY_PREFIX, DependencyDeadEnd, DispatchAffinity,
    EXECUTION_SUMMARY_DERIVED_EVENT, ExecutionLocation, ExternalRef, FINDING_ACCEPTANCE_EVENT,
    GITHUB_PR_EXTERNAL_REF_SYSTEM, MAX_TASK_ARTIFACT_CONTENT_BYTES, NEUTRAL_PRESSURE_MILLI,
    NO_AUTO_APPROVE_TAG, NO_DIFF_EXPECTED_TAG, NO_DRAIN_TAG, OrchestratorModelSource,
    PERF_LANE_BUSY_PREFIX, PERF_LANE_TAGS, RedrawReason, ResolvedTaskDependency,
    ResolvedTaskRelation, TASK_REFERENCE_NOT_VERIFIABLE_HERE, Task, TaskArtifact, TaskComment,
    TaskComplexity, TaskCreateStatus, TaskHistoryEntry, TaskOrigin, TaskPriority,
    TaskReferenceIndex, TaskStatus, TaskType, TaskWriteProvenance, TaskWriteSurface, UNSET_BUCKET,
    UnsatisfiableTaskDependency, archived_task_completed_before_archive, artifact_presentation,
    automatic_dispatch_cmp, automatic_dispatch_cmp_with_affinity,
    automatic_dispatch_cmp_with_expiry, complexity_bucket, complexity_bucket_ord,
    delivery_job_selection, deserialize_required_tools, image_bytes_match_media_type,
    inline_safe_artifact_media_type, is_bare_fallback_actor, is_human_attributed_task_actor,
    is_inline_image_media_type, is_system_identity_tag, is_textual_artifact_media_type,
    labeled_or_unset, media_type_for_artifact_path, names_task_delivery_pull_request,
    needs_perf_lane, normalize_required_tools, normalize_task_dependencies, normalize_task_tags,
    normalized_artifact_media_type, perf_lane_detail, perf_lane_hold_reason,
    push_external_ref_if_missing, resolve_task_dependencies, resolve_task_dependencies_with_index,
    satisfy_completed_archived_dependencies, task_dependencies_ready_with_index, task_matches_tags,
    unmet_task_dependencies, unmet_task_dependencies_with_index, unsatisfiable_task_dependencies,
    unsatisfiable_task_dependencies_with_index, validate_task_dependencies_with,
};
pub(crate) use model::{
    LazyTaskReferenceIndex, project_task_relations_lazily, resolve_task_dependencies_lazily,
};
pub use mutation_proposal::{
    MUTATION_PROPOSAL_ARTIFACT_DIR, MUTATION_PROPOSAL_SCHEMA_VERSION,
    MUTATION_RECEIPT_ARTIFACT_DIR, MutationProposal, MutationProposalDraft, MutationReceipt,
    MutationReceiptState, ReviewedMutationProposal, is_mutation_proposal_artifact,
    is_mutation_receipt_artifact, mutation_receipt_artifact_path,
};
pub use os_requirement::{
    ExecutorOsLimit, HostOs, OS_TAG_PREFIX, TaskOsRequirement, validate_os_tags,
};
pub use pilot_summary::PilotCommentView;
pub use plan::{TaskPlan, TaskPlanCheckpoint, TaskPlanSuccessCriterion};
pub use publication_only::{PublicationOnlyRestore, restore_publication_only_change};
pub use readiness::{
    READINESS_WAIVED_TAG, ReadinessGap, ReadinessGapCode, ReadinessSeverity, ReadinessStage,
    ReadinessWaiver, TaskPilotState, TaskReadiness, backlog_footprint_warning,
    declares_no_footprint, footprint_rule_applies, has_readiness_waiver_tag, readiness_gaps,
    readiness_waiver, task_readiness, task_readiness_json,
};
pub use receipt::CommentReceipt;
pub use regression::{
    REGRESSION_RISK_MARKED_EVENT, RegressionClassification, RegressionEscape, RegressionNature,
    RegressionRiskMarks,
};
pub use reopening::{
    CLAIM_REVOKED_EVENT, OPERATOR_TASK_CLOSED_EVENT, OPERATOR_TASK_REOPENED_EVENT, StatusChange,
    reopening_hold_reason, reopening_holds, standing_dashboard_close,
};
pub use reservation_owner::{PipelineChildAdmissionMeta, ReservationOwnerMetadata};
pub use resolves::{
    RESOLVES_SIDE_EFFECT_PENDING_EVENT, RESOLVES_TARGET_NOTE_PREFIX, ResolvesSideEffectRecord,
    ResolvesSideEffectState, pending_resolves_entries, resolves_relation_targets,
    unlinked_friction_mentions,
};
pub use schedule::{
    NOT_BEFORE_FIELD, RecordedScheduleOverride, SCHEDULE_OVERRIDDEN_EVENT, SCHEDULED_HOLD_PREFIX,
    format_not_before, parse_not_before, schedule_overridden, schedule_override_note,
    scheduled_wait, task_started_at,
};
pub use severity::{DefectSeverity, SeveritySource};
pub use show_fields::{
    TASK_SHOW_DELIVERY_FIELD, TASK_SHOW_PROJECTION_FIELDS, TASK_SHOW_PROJECTION_FIELDS_CSV,
    TASK_SHOW_PUBLIC_DTO_FIELDS, is_task_show_projection_field, ordered_external_refs_for_show,
    refuses_implementer_writes, task_artifact_manifest_json, task_base_json,
    task_os_requirement_json, task_show_record_field_json, task_show_reference_field_json,
    unknown_task_show_field_message,
};
pub use source_location::{
    SourceLocationEmptyComponents, SourceLocationParseError, parse_source_location,
};
pub use tags_changed::{TAGS_CHANGED_EVENT, TagsChanged, TagsChangedError, tags_at};
pub use ui_requirement::{
    BROWSER_KIT_INSTALL_COMMAND, UI_TAG, browser_kit_wait, requires_browser_kit,
};
pub use work_class::{
    CHANGE_WORK_CLASS, NO_DIFF_WORK_CLASS, SECURITY_STATE_REVIEW_TAG, auto_task_template,
    is_no_diff_expected, requires_security_state_review, work_class,
};
