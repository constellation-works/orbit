//! The typed records automation reads from task history: each is a
//! [`TaskDecision`] on its event, persisted under the decision's `kind`, and
//! an entry written before typed decisions still yields it from its note
//! alone. A decision of another kind is never read through the note.

use chrono::{DateTime, Duration, Utc};
use orbit_types::desktop::DesktopReviewDecision;
use orbit_types::task::{
    CONTEXT_FILES_WIDENED_EVENT, ConsensusResolutionSource, ContextFilesWidening,
    ContextWideningStep, CouncilPanel, DECISION_ANSWERED_EVENT, DECISION_APPLIED_EVENT,
    DecisionActApply, DecisionActRow, DecisionActState, DecisionAnswer, DecisionApplied,
    DecisionApplyOutcome, DecisionApplyRecord, DecisionApplyState, DecisionBinding, DecisionGate,
    DecisionRequest, DecisionRequestState, DecisionResolution, FINDING_VERIFICATION_ACTOR,
    FINDING_VERIFICATION_SCHEMA_VERSION, FINDING_VERIFIED_EVENT, FindingEvidence, FindingRejection,
    FindingVerdict, FindingVerification, HostOs, MissingLauncher,
    RECOVERY_CONTEXT_RECONCILED_EVENT, REVIEW_VERDICT_RECORDED_EVENT, RecordedReviewVerdict,
    RecordedScheduleOverride, RejectionReason, RunFailureBlock, TASK_ARTIFACT_SCHEMA_VERSION,
    TASK_FIELDS_UPDATED_EVENT, Task, TaskComplexity, TaskDecision, TaskDocumentKind,
    TaskEventRowV2, TaskHistoryEntry, TaskStatus, TaskWriteProvenance, TaskWriteSurface,
    VerdictConfidence, VerdictSource, VerifierVerdict, decision_requests_from_history,
    missing_launcher_in, missing_launcher_message, outstanding_recovery_selectors,
    schedule_overridden, task_fields_updated_note,
};
use orbit_types::workflow::handoff::{
    EXTERNAL_MERGE_SETTLED_EVENT, ExternalMergeSettlementEvidence, LANDING_COMPLETED_EVENT,
};
use orbit_types::workflow::{
    AgentBlocker, BaselineRedFailures, CANDIDATE_HELD_EVENT, CONSENSUS_ELECTION_TAG,
    CONSENSUS_PEER_ACTOR, ConsensusCallRoute, ConsensusDecision, ConsensusElection, ConsensusList,
    ConsensusReaderRoute, ELECTION_KEPT_PROVENANCE, FLAKY_VALIDATION_EVENT, FlakyValidation,
    HeldCandidate, HeldReviewEvidenceDecision, HeldReviewEvidenceOutcome,
    KNOWN_RED_VALIDATION_EVENT, KnownRedValidation, MERGE_QUOTA_RECOVERY_EVENT,
    MergeQuotaRecoveryRecord, OwedCriterion, POST_DEPLOY_OWED_EVENT, POST_DEPLOY_RECORDED_EVENT,
    PR_AUTO_FIX_NO_EDIT_RERUN_EVENT, PR_BASE_UPDATE_RESERVED_EVENT,
    PR_INFRASTRUCTURE_RESERVED_EVENT, PUBLISHED_OWNER_REQUEUED_EVENT, PostDeployOutcome,
    PostDeployOwed, PostDeployResult, PrAutoFixNoEditRerun, PrBaseUpdateAdmission,
    PrBaseUpdateRefusal, PrBaseUpdateReservation, PrFailedWorkflowRun, PrInfrastructureAdmission,
    PrInfrastructureEvidence, PrInfrastructureFailure, PrInfrastructureReservation, PrLedgerError,
    PreservedPublication, REVIEW_EVIDENCE_FINDINGS_EVENT, REVIEW_EVIDENCE_RECEIVED_EVENT,
    RequiredGate, ReviewAdmission, ReviewBudget, ReviewGateHistoryNote, ReviewTiming,
    SOURCE_REPAIR_LINKED, SOURCE_REPAIR_RECONCILED, SOURCE_REPAIR_RESERVED, SourceRepairAdmission,
    SourceRepairBinding, SourceRepairLink, SourceRepairReconciliation, TASK_BLOCKED_BY_AGENT_EVENT,
    TASK_BLOCKED_BY_AGENT_MARKER, TRANSIENT_INFRA_BLOCKED_EVENT, TRANSIENT_INFRA_REQUEUED_EVENT,
    TransientInfraBlock, TransientInfraRequeue, TransientInfrastructure, decide_pr_base_update,
    decide_pr_infrastructure, pr_auto_fix_no_edit_reruns, pr_base_update_reservations,
    pr_infrastructure_reservations, source_repair_authorizations, source_repair_reservations,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fmt::Debug;

/// One record's history shapes, read through its `from_entry`.
struct Shapes<T> {
    event: &'static str,
    kind: &'static str,
    record: T,
    note: fn(&T) -> String,
    decision: fn(T) -> TaskDecision,
    read: fn(&TaskHistoryEntry) -> Option<T>,
}

impl<T: Clone + PartialEq + Debug> Shapes<T> {
    fn check(self) {
        let kind = self.kind;
        let note = (self.note)(&self.record);
        let decision = (self.decision)(self.record.clone());
        let typed = entry(self.event, note.clone(), Some(decision));
        assert_eq!((self.read)(&typed).as_ref(), Some(&self.record), "{kind}");

        // The persisted shape: the decision under its `kind`, beside the
        // unchanged note, read back whole.
        let stored = persisted(&typed, kind);
        assert_eq!(stored["decision"]["kind"], kind, "{stored}");
        assert_eq!(stored["note"], Value::String(note.clone()), "{kind}");

        let legacy = entry(self.event, note.clone(), None);
        assert_eq!(
            (self.read)(&legacy).as_ref(),
            Some(&self.record),
            "{kind}: an entry written before typed decisions is read from its note"
        );

        let other = entry(self.event, note, Some(other_kind()));
        assert_eq!(
            (self.read)(&other),
            None,
            "{kind}: a decision of another kind is not read through the note"
        );
    }
}

/// One record's decision beside notes that must neither override it nor stand
/// in for a decision of another kind.
struct Precedence<T, R: Fn(&TaskHistoryEntry) -> Option<T>> {
    case: &'static str,
    event: &'static str,
    decision: TaskDecision,
    /// A note that yields a record when no decision is beside it.
    note: String,
    record: T,
    read: R,
}

impl<T: PartialEq + Debug, R: Fn(&TaskHistoryEntry) -> Option<T>> Precedence<T, R> {
    #[track_caller]
    fn wins_over<const N: usize>(&self, notes: [Option<&str>; N]) {
        for note in notes {
            let row = entry(
                self.event,
                note.map(str::to_string),
                Some(self.decision.clone()),
            );
            assert_eq!(
                (self.read)(&row).as_ref(),
                Some(&self.record),
                "{}: the decision wins over note {note:?}",
                self.case
            );
        }
    }

    #[track_caller]
    fn refuses<const N: usize>(&self, decisions: [TaskDecision; N]) {
        for decision in decisions {
            let row = entry(self.event, self.note.clone(), Some(decision.clone()));
            assert_eq!(
                (self.read)(&row),
                None,
                "{}: {decision:?} is not read through the note",
                self.case
            );
        }
    }

    #[track_caller]
    fn refuses_another_event(&self) {
        let row = entry(
            "other_event",
            self.note.clone(),
            Some(self.decision.clone()),
        );
        assert_eq!((self.read)(&row), None, "{}: wrong event", self.case);
    }
}

fn entry(
    event: &str,
    note: impl Into<Option<String>>,
    decision: Option<TaskDecision>,
) -> TaskHistoryEntry {
    TaskHistoryEntry {
        actor: None,
        at: Utc::now(),
        by: "system".into(),
        event: event.into(),
        note: note.into(),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision,
        surface: None,
        caller: None,
    }
}

/// `value` as persisted, checked to read back whole.
#[track_caller]
fn persisted<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: &T, case: &str) -> Value {
    let stored = serde_json::to_value(value).unwrap();
    let restored: T = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(&restored, value, "{case}");
    stored
}

/// The row `raw` as written before typed decisions, and the same row with
/// `decision`: both round-trip and only the `decision` field is new on disk
/// and on the wire. Returns both entries and the persisted decision.
#[track_caller]
fn typed_beside_legacy(
    raw: &Value,
    decision: TaskDecision,
) -> (TaskHistoryEntry, TaskHistoryEntry, Value) {
    let legacy: TaskHistoryEntry = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(legacy.decision, None, "{raw}");
    assert_eq!(&serde_json::to_value(&legacy).unwrap(), raw);
    let typed = TaskHistoryEntry {
        decision: Some(decision),
        ..legacy.clone()
    };
    let mut stored = persisted(&typed, &raw.to_string());
    let decision = stored.as_object_mut().unwrap().remove("decision");
    assert_eq!(&stored, raw, "only the decision field is new");
    (
        legacy,
        typed,
        decision.expect("typed entry persists its decision"),
    )
}

/// Check a literal legacy row and its typed counterpart with the same reader.
#[track_caller]
fn read_both<T: PartialEq + Debug>(
    raw: &Value,
    decision: TaskDecision,
    expected: &T,
    read: impl Fn(&TaskHistoryEntry) -> T,
    case: &str,
) -> Value {
    let (legacy, typed, stored) = typed_beside_legacy(raw, decision);
    for (shape, row) in [("legacy", &legacy), ("typed", &typed)] {
        assert_eq!(&read(row), expected, "{case}: {shape}");
    }
    stored
}

fn instant(rfc3339: &str) -> DateTime<Utc> {
    rfc3339.parse().unwrap()
}

/// A decision no record reader in this file accepts.
fn other_kind() -> TaskDecision {
    TaskDecision::DrainApprovalHeld {
        classification: "other".into(),
    }
}

fn fields_updated(documents: &[TaskDocumentKind]) -> Option<TaskDecision> {
    Some(TaskDecision::FieldsUpdated {
        documents: documents.to_vec(),
    })
}

fn task(status: &str, at: DateTime<Utc>) -> Task {
    serde_json::from_value(json!({
        "id": "ORB-1", "title": "Fixture", "description": "Fixture.",
        "context_files": [], "status": status, "priority": "medium",
        "task_type": "chore", "created_at": at, "updated_at": at,
    }))
    .unwrap()
}

/// An answer with every optional field unset.
fn resolution(
    request_id: &str,
    answer_id: &str,
    answered_by: &str,
    answered_at: DateTime<Utc>,
) -> DecisionResolution {
    DecisionResolution {
        actor: None,
        request_id: request_id.into(),
        answer_id: answer_id.into(),
        answered_by: answered_by.into(),
        provenance: None,
        consensus_source: None,
        note: None,
        answered_at,
        precedent: None,
        model: None,
        confirmation: None,
        apply: None,
        act_apply: None,
        allowed: None,
    }
}

/// A request on `ORB-1` with no stated answers.
fn request(
    gate: DecisionGate,
    binding: DecisionBinding,
    source: &str,
    at: DateTime<Utc>,
) -> DecisionRequest {
    DecisionRequest::new("ORB-1".into(), gate, vec![], binding, source.into(), at)
}

fn json_note<T: Serialize>(record: &T) -> String {
    serde_json::to_string(record).unwrap()
}

/// A JSON history row the system wrote, carrying only a note.
fn system_row(at: &str, event: &str, note: &str) -> Value {
    json!({"at": at, "by": "system", "event": event, "note": note})
}

fn answered(resolution: &DecisionResolution) -> TaskHistoryEntry {
    let note = serde_json::to_string(resolution).unwrap();
    entry(DECISION_ANSWERED_EVENT, note, None)
}

fn held() -> HeldCandidate {
    HeldCandidate {
        run_id: "jrun-held".into(),
        machine_id: Some("machine-a".into()),
        branch: "orbit/ORB-00001-held".into(),
        head_sha: "a".repeat(40),
        failed_step_id: "validate".into(),
        durable_ref: Some("refs/orbit/candidates/ORB-00001/jrun-held".into()),
        carry_failure: None,
        task_spec_digest: "spec".into(),
    }
}

fn widening() -> ContextFilesWidening {
    ContextFilesWidening {
        run_id: "jrun-widen".into(),
        step: ContextWideningStep::Recovery,
        activity: "final_recovery".into(),
        selectors: vec!["file:src/widened.rs".into()],
    }
}

fn known_red() -> KnownRedValidation {
    KnownRedValidation {
        command: "make ci-test-affected".into(),
        base_sha: "b".repeat(40),
        tested_head: "c".repeat(40),
        run_id: "jrun-red".into(),
        failures: BaselineRedFailures {
            identities: vec!["test suite::broken".into()],
            ..Default::default()
        },
    }
}

fn flaky() -> FlakyValidation {
    let record = FlakyValidation {
        command: "make ci-test-affected".into(),
        base_sha: "b".repeat(40),
        tested_head: "c".repeat(40),
        run_id: "jrun-flaky".into(),
        failures: BTreeSet::from(["test suite::flaky".to_string()]),
        selection: json!({"failing_tests": ["suite::flaky"]}),
        original_exit_code: 100,
        original_output: "FAIL suite::flaky".into(),
        base_output: "ok".into(),
        rerun_output: "PASS suite::flaky".into(),
        rerun_tests_run: 1,
        validation_env: json!({}),
    };
    assert!(record.valid());
    record
}

fn check_schedule_override_history() {
    let legacy = json!({
        "at": "2026-12-01T00:00:00Z", "by": "operator", "event": "schedule_overridden",
        "note": "scheduled for 2099-01-01T09:00:00.900Z; operator `operator` started it \
                 early with an explicit ship"
    });
    let original = instant("2099-01-01T09:00:00.900Z");
    let later = original + Duration::nanoseconds(1);
    let matches = |entry: &TaskHistoryEntry, instant| {
        schedule_overridden(std::slice::from_ref(entry), instant)
    };

    let (mut row, typed, decision) = typed_beside_legacy(
        &legacy,
        TaskDecision::ScheduleOverride(RecordedScheduleOverride { not_before: later }),
    );
    assert!(matches(&row, original));
    assert!(!matches(&row, later));
    assert!(matches(&typed, later));
    assert!(!matches(&typed, original));
    assert_eq!(
        decision,
        json!({"kind": "schedule_override", "not_before": "2099-01-01T09:00:00.900000001Z"})
    );
    row.decision = Some(other_kind());
    assert!(!matches(&row, original));
}

fn check_finding_verification_history() {
    let verified_at = instant("2026-12-17T00:00:00Z");
    let record = FindingVerification {
        schema_version: FINDING_VERIFICATION_SCHEMA_VERSION,
        source: VerdictSource::TaskPilot,
        verdict: FindingVerdict::Rejected,
        confidence: VerdictConfidence::High,
        verified_sha: "a".repeat(40),
        finding_fingerprint: Some("f".repeat(64)),
        base_branch: "agent-main".into(),
        severity: None,
        evidence: vec![FindingEvidence {
            location: "src/lib.rs:42".into(),
            note: "Guard already prevents the claimed path.".into(),
        }],
        reasoning: "The claimed defect is absent at the verified commit.".into(),
        reproduction: None,
        rejection: Some(FindingRejection {
            reason: RejectionReason::PremiseWrong,
            fixed_at: None,
            duplicate_of: None,
            detail: "The claimed defect is absent at the verified commit.".into(),
        }),
        crews: vec![VerifierVerdict {
            crew: "neon".into(),
            tier: TaskComplexity::Hard,
            verdict: FindingVerdict::Rejected,
            confidence: VerdictConfidence::High,
        }],
        escalated: false,
        run_id: Some("jrun-verify".into()),
        verified_at,
    };
    let note = serde_json::to_string(&record).unwrap();
    let legacy_json = json!({
        "at": "2026-12-17T00:00:00Z",
        "by": FINDING_VERIFICATION_ACTOR,
        "event": FINDING_VERIFIED_EVENT,
        "note": note,
    });
    let (legacy, typed, decision) = typed_beside_legacy(
        &legacy_json,
        TaskDecision::FindingVerification(record.clone()),
    );
    for (case, row) in [("legacy", &legacy), ("typed", &typed)] {
        let expected = Some(record.clone());
        assert_eq!(FindingVerification::from_entry(row), expected, "{case}");
        let latest = FindingVerification::latest(std::slice::from_ref(row));
        assert_eq!(latest, expected, "{case}");
    }
    assert_eq!(decision["kind"], "finding_verification");
    assert_eq!(decision["verdict"], "REJECTED");
    assert_eq!(decision["source"], "task_pilot");

    let mut conflicting = record.clone();
    conflicting.verdict = FindingVerdict::Confirmed;
    conflicting.rejection = None;
    let mut unsupported = record.clone();
    unsupported.schema_version = 99;

    // A conflicting note cannot override a typed decision.
    let conflict = TaskHistoryEntry {
        note: Some(json_note(&conflicting)),
        ..typed.clone()
    };
    let kept = Some(record.clone());
    assert_eq!(FindingVerification::from_entry(&conflict), kept);
    assert_eq!(FindingVerification::latest(&[conflict]), kept);

    let foreign = TaskHistoryEntry {
        by: "human:daniel".into(),
        ..typed.clone()
    };
    let wrong_event = TaskHistoryEntry {
        event: "status_changed".into(),
        ..typed.clone()
    };
    let mismatched = TaskHistoryEntry {
        decision: Some(other_kind()),
        ..legacy.clone()
    };
    let unsupported_typed = TaskHistoryEntry {
        decision: Some(TaskDecision::FindingVerification(unsupported.clone())),
        ..legacy.clone()
    };
    let unsupported_legacy = TaskHistoryEntry {
        note: Some(json_note(&unsupported)),
        ..legacy
    };
    // None of these reads. An ignored row keeps the earlier trusted verdict; a
    // mismatched or unsupported one never revives it.
    for (case, row, latest) in [
        ("a foreign writer", foreign, kept.clone()),
        ("a different event", wrong_event, kept),
        ("a mismatched decision", mismatched, None),
        ("unsupported typed schema", unsupported_typed, None),
        ("unsupported legacy schema", unsupported_legacy, None),
    ] {
        assert_eq!(FindingVerification::from_entry(&row), None, "{case}");
        let history = [typed.clone(), row];
        assert_eq!(FindingVerification::latest(&history), latest, "{case}");
    }
}

fn check_review_verdict_history() {
    let verdict = RecordedReviewVerdict {
        decision: DesktopReviewDecision::Accept,
        head: "a".repeat(40),
        pull_request: "https://github.com/owner/repository/pull/17".into(),
        reviewer: "claude".into(),
    };
    let decision = TaskDecision::ReviewVerdict(verdict.clone());
    let typed = entry(REVIEW_VERDICT_RECORDED_EVENT, None, Some(decision.clone()));
    assert_eq!(
        persisted(&typed, "review verdict")["decision"],
        json!({
            "kind": "review_verdict",
            "decision": "accept",
            "head": verdict.head,
            "pull_request": verdict.pull_request,
            "reviewer": "claude",
        })
    );
    assert_eq!(RecordedReviewVerdict::from_entry(&typed), Some(&verdict));

    // Neither the note, another event nor another decision is a verdict.
    let note = json_note(&verdict);
    for (case, row) in [
        (
            "a note alone",
            entry(REVIEW_VERDICT_RECORDED_EVENT, note.clone(), None),
        ),
        ("another event", entry("commented", None, Some(decision))),
        (
            "another decision",
            entry(REVIEW_VERDICT_RECORDED_EVENT, note, Some(other_kind())),
        ),
    ] {
        assert_eq!(RecordedReviewVerdict::from_entry(&row), None, "{case}");
    }
}

fn check_transient_infra_history() {
    let block = TransientInfraBlock {
        schema_version: 1,
        run_id: "run".into(),
        failed_step_id: "git_push".into(),
        class: TransientInfrastructure::StoreLocked,
    };
    let retry = TransientInfraRequeue {
        schema_version: 1,
        run_id: block.run_id.clone(),
        class: block.class,
        pull_request: None,
    };
    for (event, note, decision, kind) in [
        (
            TRANSIENT_INFRA_BLOCKED_EVENT,
            r#"{"schema_version":1,"run_id":"run","failed_step_id":"git_push","class":"store_locked"}"#,
            TaskDecision::TransientInfraBlock(block.clone()),
            "transient_infra_block",
        ),
        (
            TRANSIENT_INFRA_REQUEUED_EVENT,
            r#"{"schema_version":1,"run_id":"run","class":"store_locked"}"#,
            TaskDecision::TransientInfraRequeue(retry.clone()),
            "transient_infra_requeue",
        ),
    ] {
        let raw = json!({"at":"2026-12-01T00:00:00Z","by":"system","event":event,"note":note});
        let read = |row: &TaskHistoryEntry| {
            TransientInfraBlock::from_entry(row)
                .map(TaskDecision::TransientInfraBlock)
                .or_else(|| {
                    TransientInfraRequeue::from_entry(row).map(TaskDecision::TransientInfraRequeue)
                })
        };
        let (legacy, mut row, stored) = typed_beside_legacy(&raw, decision.clone());
        assert_eq!(read(&legacy).as_ref(), Some(&decision), "{kind}");
        assert_eq!(stored["kind"], kind);
        row.note = Some(note.replace(r#""run""#, r#""other""#));
        assert_eq!(read(&row), Some(decision), "{kind}");
        row.decision = Some(TaskDecision::RunTransition {
            run_id: "other".into(),
            failure: None,
        });
        assert_eq!(read(&row), None, "{kind}");
    }
}

#[test]
fn each_history_record_is_read_from_its_decision_or_a_legacy_note() {
    check_schedule_override_history();
    check_finding_verification_history();
    check_review_verdict_history();
    check_transient_infra_history();

    Shapes {
        event: CANDIDATE_HELD_EVENT,
        kind: "candidate_held",
        record: held(),
        note: HeldCandidate::text,
        decision: TaskDecision::CandidateHeld,
        read: HeldCandidate::from_entry,
    }
    .check();
    Shapes {
        event: CONTEXT_FILES_WIDENED_EVENT,
        kind: "context_files_widened",
        record: widening(),
        note: json_note,
        decision: TaskDecision::ContextFilesWidened,
        read: ContextFilesWidening::from_entry,
    }
    .check();
    Shapes {
        event: KNOWN_RED_VALIDATION_EVENT,
        kind: "known_red_validation",
        record: known_red(),
        note: |record| record.text("Required validation fails only with tests the base fails too."),
        decision: TaskDecision::KnownRedValidation,
        read: KnownRedValidation::from_entry,
    }
    .check();
    Shapes {
        event: FLAKY_VALIDATION_EVENT,
        kind: "flaky_validation",
        record: flaky(),
        note: FlakyValidation::text,
        decision: TaskDecision::FlakyValidation,
        read: FlakyValidation::from_entry,
    }
    .check();
    Shapes {
        event: POST_DEPLOY_OWED_EVENT,
        kind: "post_deploy_owed",
        record: PostDeployOwed {
            run_id: "jrun-post-deploy".into(),
            criteria: vec![OwedCriterion {
                criterion: 2,
                host: "deploy-host".into(),
                command: "measure-p95".into(),
                target: "p95 <= 150 ms".into(),
                candidate_evidence: "local unit check passed".into(),
            }],
        },
        note: json_note,
        decision: TaskDecision::PostDeployOwed,
        read: PostDeployOwed::from_entry,
    }
    .check();
    Shapes {
        event: POST_DEPLOY_RECORDED_EVENT,
        kind: "post_deploy_result",
        record: PostDeployResult {
            criterion: 2,
            outcome: PostDeployOutcome::Met,
            evidence: "p95 was 121 ms on deploy-host".into(),
        },
        note: json_note,
        decision: TaskDecision::PostDeployResult,
        read: PostDeployResult::from_entry,
    }
    .check();
}

/// An agent blocker is persisted under its own key, beside the decision's
/// `kind` tag, and its kind is read from the decision; an entry written
/// before the decision yields the kind from its note.
#[test]
fn an_agent_blocker_kind_is_read_from_its_decision_or_a_legacy_note() {
    let blocker = AgentBlocker {
        kind: "missing_acceptance_criteria".into(),
        evidence: "criterion 2 names no command".into(),
        requires_os: None,
    };
    let note = format!(
        "{TASK_BLOCKED_BY_AGENT_MARKER} kind={} an agent declared a blocker: run=jrun-a, \
         failed_step=implement, candidate=abc, branch=orbit/x; no PR was opened",
        blocker.kind
    );
    let decision = TaskDecision::AgentBlocked {
        blocker: blocker.clone(),
    };
    assert_eq!(
        serde_json::to_value(&decision).unwrap(),
        json!({
            "kind": "agent_blocked",
            "blocker": {"kind": "missing_acceptance_criteria", "evidence": "criterion 2 names no command"},
        })
    );

    let row = entry(
        TASK_BLOCKED_BY_AGENT_EVENT,
        "operator note without a marker".to_string(),
        Some(decision.clone()),
    );
    let typed: TaskHistoryEntry = serde_json::from_value(persisted(&row, "typed")).unwrap();
    assert_eq!(typed.decision, Some(decision));
    assert_eq!(
        typed.agent_blocker_kind(),
        Some("missing_acceptance_criteria"),
        "the decision, not the note, names the kind"
    );

    let legacy = entry(TASK_BLOCKED_BY_AGENT_EVENT, note.clone(), None);
    let stored = persisted(&legacy, "legacy");
    assert!(stored.get("decision").is_none(), "{stored}");
    assert_eq!(
        legacy.agent_blocker_kind(),
        Some("missing_acceptance_criteria")
    );

    assert_eq!(
        entry("workflow_run_failed", note.clone(), None).agent_blocker_kind(),
        None,
        "another event's note is not read for a blocker"
    );
    let other = entry(
        TASK_BLOCKED_BY_AGENT_EVENT,
        note,
        Some(TaskDecision::RunTransition {
            run_id: "jrun-a".into(),
            failure: None,
        }),
    );
    assert_eq!(
        other.agent_blocker_kind(),
        None,
        "a decision of another kind is not read through the note"
    );

    assert_eq!(
        AgentBlocker::from_step_failure_message(&blocker.step_failure_message()),
        Some(blocker),
        "the step failure text carries the blocker whole"
    );
}

/// A blocker names the OS a required check needs as a typed field; it
/// survives the step failure text, persists under its own key, and an OS
/// outside the `os:` namespace leaves it unset.
#[test]
fn an_agent_blocker_carries_a_required_os_typed() {
    let declared = |requires_os: &str| {
        orbit_types::workflow::agent_blocker_from_output(&json!({"blocker": {
            "kind": "validation_unavailable",
            "evidence": "the regression is Linux-gated",
            "requires_os": requires_os,
        }}))
        .expect("a well-formed blocker")
    };
    let blocker = declared(" Linux ");
    assert_eq!(blocker.requires_os, Some(HostOs::Linux));
    let message = blocker.step_failure_message();
    assert!(
        message
            .starts_with("[task_blocked_by_agent] kind=validation_unavailable requires_os=linux\n"),
        "{message}"
    );
    assert_eq!(
        AgentBlocker::from_step_failure_message(&message),
        Some(blocker.clone())
    );
    assert_eq!(
        serde_json::to_value(&blocker).unwrap()["requires_os"],
        "linux"
    );
    assert_eq!(
        blocker.foreign_os_requirement(Some(HostOs::Macos)),
        Some(HostOs::Linux)
    );
    assert_eq!(blocker.foreign_os_requirement(None), Some(HostOs::Linux));
    assert_eq!(blocker.foreign_os_requirement(Some(HostOs::Linux)), None);

    let unknown = declared("solaris");
    assert_eq!(
        unknown.requires_os, None,
        "an unknown OS is not a requirement"
    );
    assert_eq!(unknown.foreign_os_requirement(Some(HostOs::Macos)), None);
    assert!(
        serde_json::to_value(&unknown)
            .unwrap()
            .get("requires_os")
            .is_none()
    );
}

/// A flaky record that fails its own bounds is none, whichever shape
/// carries it, as the note reader always refused it.
#[test]
fn an_invalid_flaky_record_is_refused_in_either_shape() {
    let mut record = flaky();
    record.rerun_tests_run = 0;
    let typed = entry(
        FLAKY_VALIDATION_EVENT,
        record.text(),
        Some(TaskDecision::FlakyValidation(record.clone())),
    );
    assert_eq!(FlakyValidation::from_entry(&typed), None);
    let legacy = entry(FLAKY_VALIDATION_EVENT, record.text(), None);
    assert_eq!(FlakyValidation::from_entry(&legacy), None);
}

/// Binding invalidation must not erase a recorded answer or change expiry
/// while the bound hold remains current.
#[test]
fn invalidated_decision_bindings_preserve_answers_and_current_expiry() {
    let now = instant("2026-10-25T00:00:00Z");
    let task = task("backlog", now);
    let binding = DecisionBinding::PilotOperation {
        operation_id: "held-assessment".into(),
    };
    let request = request(DecisionGate::PilotAdmission, binding, "task_pilot", now);
    let mut history = vec![request.history_entry("task-pilot")];
    let state = |pinned, at| decision_requests_from_history(&task, &history, pinned, at)[0].state;
    let held = Some("held-assessment");
    assert_eq!(state(held, now), DecisionRequestState::Open);
    assert_eq!(
        state(held, request.expires_at),
        DecisionRequestState::Expired
    );
    assert_eq!(state(None, now), DecisionRequestState::Superseded);
    let resolution = resolution(&request.id, "clear", "human:fixture", now);
    history.push(answered(&resolution));
    let answered = decision_requests_from_history(&task, &history, None, request.expires_at);
    assert_eq!(answered[0].state, DecisionRequestState::Answered);
    assert_eq!(answered[0].resolution.as_ref(), Some(&resolution));
}

/// A task-revision approval request stays superseded once an edit, status
/// move or candidate change follows its raise, even if the task is restored.
#[test]
fn a_task_revision_request_stays_superseded_after_the_task_is_restored() {
    use TaskDocumentKind::{AcceptanceCriteria, Description, ExecutionSummary, Plan};

    let raised_at = instant("2026-10-25T00:00:00Z");
    let task = task("proposed", raised_at);
    let binding = DecisionBinding::for_task(&task, None);
    let request = request(DecisionGate::ProposedApproval, binding, "digest", raised_at);
    let state = |history: &[TaskHistoryEntry]| {
        decision_requests_from_history(&task, history, None, raised_at)[0].state
    };
    let later = |event: &str, note: Option<String>, decision: Option<TaskDecision>| {
        let mut entry = entry(event, note, decision);
        entry.at = raised_at + Duration::seconds(1);
        entry
    };
    let raise = request.history_entry("digest");
    assert_eq!(
        state(std::slice::from_ref(&raise)),
        DecisionRequestState::Open
    );

    // Bookkeeping that does not change what the request rendered is harmless.
    // A description or acceptance_criteria edit supersedes it permanently
    // although the task now reads as it did when raised. Both hold for typed
    // decisions and for pre-change note-only entries.
    use DecisionRequestState::{Open, Superseded};
    let typed = |documents: &[TaskDocumentKind]| {
        let note = TaskDocumentKind::updated_note(documents);
        (Some(note), fields_updated(documents))
    };
    let legacy = |documents: &[&str]| (Some(task_fields_updated_note(documents)), None);
    let unnoted = (None, fields_updated(&[AcceptanceCriteria]));
    let criteria = legacy(&["acceptance_criteria"]);
    for (case, (note, decision), expected) in [
        ("typed plan-only", typed(&[Plan]), Open),
        (
            "typed execution_summary-only",
            typed(&[ExecutionSummary]),
            Open,
        ),
        ("typed envelope-only", typed(&[]), Open),
        ("legacy plan-only", legacy(&["plan"]), Open),
        ("legacy envelope-only", legacy(&[]), Open),
        ("typed description", typed(&[Description]), Superseded),
        (
            "typed acceptance_criteria without note",
            unnoted,
            Superseded,
        ),
        ("legacy description", legacy(&["description"]), Superseded),
        ("legacy acceptance_criteria", criteria, Superseded),
    ] {
        let edit = later(TASK_FIELDS_UPDATED_EVENT, note, decision);
        assert_eq!(state(&[raise.clone(), edit]), expected, "{case}");
    }
    // So does leaving the status and coming back.
    let moved = |from, to| TaskHistoryEntry {
        from_status: Some(from),
        to_status: Some(to),
        ..later("status_changed", None, None)
    };
    assert_eq!(
        state(&[
            raise,
            moved(TaskStatus::Proposed, TaskStatus::Backlog),
            moved(TaskStatus::Backlog, TaskStatus::Proposed),
        ]),
        DecisionRequestState::Superseded
    );
}

/// Pre-change `TaskHistoryEntry` and `TaskEventRowV2` JSON without `surface`
/// or `caller` still deserialize and validate, and human provenance stamps
/// only human-attributed non-auto-drain events.
#[test]
fn legacy_history_and_event_rows_without_surface_or_caller_load_and_omit_unset_fields() {
    let legacy_history: TaskHistoryEntry = serde_json::from_value(json!({
        "at": "2026-11-01T12:00:00Z",
        "by": "human:daniel",
        "event": "status_changed",
        "note": null,
        "from_status": "proposed",
        "to_status": "backlog"
    }))
    .expect("legacy history entry deserializes");
    assert_eq!(legacy_history.surface, None);
    assert_eq!(legacy_history.caller, None);
    let roundtrip_history = serde_json::to_value(&legacy_history).expect("serialize legacy entry");
    assert!(roundtrip_history.get("surface").is_none());
    assert!(roundtrip_history.get("caller").is_none());

    let mut legacy_event: TaskEventRowV2 = serde_json::from_value(json!({
        "schema_version": TASK_ARTIFACT_SCHEMA_VERSION,
        "event_id": "evt-0001",
        "at": "2026-11-01T12:00:00Z",
        "by": "human:daniel",
        "type": "status_changed",
        "from_status": "proposed",
        "to_status": "backlog"
    }))
    .expect("legacy event row deserializes");
    legacy_event.validate().expect("legacy event row validates");
    assert_eq!(legacy_event.surface, None);
    assert_eq!(legacy_event.caller, None);
    let roundtrip_event = serde_json::to_value(&legacy_event).expect("serialize legacy event");
    assert!(roundtrip_event.get("surface").is_none());
    assert!(roundtrip_event.get("caller").is_none());

    let mcp_provenance = TaskWriteProvenance::new(
        Some(TaskWriteSurface::Mcp),
        Some("claude-code:mcp-session-42".into()),
    );
    legacy_event.stamp_human_provenance(Some(&mcp_provenance));
    legacy_event
        .validate()
        .expect("stamped event row validates");
    assert_eq!(legacy_event.surface, Some(TaskWriteSurface::Mcp));
    assert_eq!(
        legacy_event.caller.as_deref(),
        Some("claude-code:mcp-session-42")
    );

    let mut agent_event = TaskEventRowV2 {
        by: "codex".into(),
        surface: None,
        caller: None,
        ..legacy_event.clone()
    };
    agent_event.stamp_human_provenance(Some(&mcp_provenance));
    assert_eq!(agent_event.surface, None);
    assert_eq!(agent_event.caller, None);

    let mut drain_event = TaskEventRowV2 {
        by: "human:daniel".into(),
        from_status: Some(TaskStatus::Proposed),
        to_status: Some(TaskStatus::Backlog),
        decision: Some(TaskDecision::DrainApproved {
            drain_run_id: "jrun-drain-1".into(),
            operation_id: None,
        }),
        surface: None,
        caller: None,
        ..legacy_event
    };
    drain_event.stamp_human_provenance(Some(&TaskWriteProvenance::new(
        Some(TaskWriteSurface::Cli),
        None,
    )));
    assert_eq!(
        drain_event.surface, None,
        "auto-drain promotion must not stamp operator CLI provenance"
    );
    assert_eq!(drain_event.caller, None);
}

/// An answered plugin request's apply state is derived on read: `pending`
/// until its `decision_applied` outcome, then `applied` or `failed` with the
/// plugin's code kept verbatim, and `unknown` once a pending apply outlives
/// its timeout plus the grace. The first recorded outcome stands.
#[test]
fn a_plugin_answer_derives_its_apply_state_from_history() {
    let now = instant("2026-11-28T00:00:00Z");
    let task = task("backlog", now);
    let binding = DecisionBinding::PluginObject {
        plugin: "demo".into(),
        subject: "result-1".into(),
        revision: "r1".into(),
        manifest_digest: "sha256:abc".into(),
    };
    let request = request(DecisionGate::PluginRequest, binding, "plugin", now);
    let resolution = DecisionResolution {
        provenance: Some("dashboard".into()),
        apply: Some(DecisionApplyRecord {
            tool: "demo.settle".into(),
            input_sha256: "0".repeat(64),
            revision: "r1".into(),
            state: DecisionApplyState::Pending,
            timeout_ms: Some(1_000),
            writer_pid: None,
            code: None,
            summary: None,
            finished_at: None,
        }),
        ..resolution(&request.id, "accept", "daniel", now)
    };
    let answered_history = vec![request.history_entry("plugin:demo"), answered(&resolution)];
    let apply_at = |history: &[TaskHistoryEntry], at| {
        let read = decision_requests_from_history(&task, history, None, at);
        assert_eq!(read[0].state, DecisionRequestState::Answered);
        read[0].apply().cloned().unwrap()
    };
    for (seconds, expected, case) in [
        (0, DecisionApplyState::Pending, "just answered"),
        (
            60,
            DecisionApplyState::Pending,
            "within timeout plus the grace",
        ),
        (62, DecisionApplyState::Unknown, "past the grace"),
    ] {
        let apply = apply_at(&answered_history, now + Duration::seconds(seconds));
        assert_eq!(apply.state, expected, "{case}");
    }

    let outcome = |outcome, code: Option<&str>| {
        let applied = DecisionApplied {
            request_id: request.id.clone(),
            outcome,
            code: code.map(str::to_string),
            summary: Some("stale revision".into()),
            finished_at: now,
            acts: Vec::new(),
        };
        let note = serde_json::to_string(&applied).unwrap();
        entry(DECISION_APPLIED_EVENT, note, None)
    };
    let mut failed = answered_history.clone();
    failed.push(outcome(
        DecisionApplyOutcome::Failed,
        Some("stale_revision"),
    ));
    failed.push(outcome(DecisionApplyOutcome::Applied, None));
    let later = now + Duration::hours(1);
    let apply = apply_at(&failed, later);
    assert_eq!(apply.state, DecisionApplyState::Failed);
    assert_eq!(apply.code.as_deref(), Some("stale_revision"));
    assert_eq!(apply.summary.as_deref(), Some("stale revision"));

    // A timed-out call records `unknown` at once, well inside the grace.
    let mut unknown = answered_history.clone();
    unknown.push(outcome(DecisionApplyOutcome::Unknown, Some("timeout")));
    unknown.push(outcome(DecisionApplyOutcome::Applied, None));
    let apply = apply_at(&unknown, now);
    assert_eq!(apply.state, DecisionApplyState::Unknown);
    assert_eq!(apply.code.as_deref(), Some("timeout"));

    let mut applied = answered_history;
    applied.push(outcome(DecisionApplyOutcome::Applied, None));
    assert_eq!(apply_at(&applied, later).state, DecisionApplyState::Applied);
}

#[test]
fn external_merge_settlement_evidence_reads_typed_decision_and_legacy_notes() {
    let merge_sha = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";
    let head_sha = "1234567890abcdef1234567890abcdef12345678";
    let short_sha = &merge_sha[..12];
    let outside = |sha: &str| {
        format!(
            "settled from pull request #42, merged into main at 2026-11-27T00:33:03Z as {sha} outside Orbit"
        )
    };
    let by_owner = |sha: &str| {
        format!("settled from pull request #41, merged into main as {sha} by owner decision")
    };
    let verified =
        |head: &str| format!("; verified accepted candidate plus base merges at head {head}");
    let verified_head_note = format!(
        "settled from pull request #4938, merged into release-landing at 2026-11-27T00:33:03Z as {merge_sha} outside Orbit{}",
        verified(head_sha)
    );
    let evidence =
        |pr_number, base_branch: &str, merge_commit: &str| ExternalMergeSettlementEvidence {
            pr_number,
            base_branch: base_branch.into(),
            merge_commit: merge_commit.into(),
        };
    let expected = evidence(4938, "release-landing", merge_sha);
    let read = ExternalMergeSettlementEvidence::from_history_entry;

    // Typed decision round-trips under its kind tag and is read without depending on note prose.
    let typed = TaskHistoryEntry {
        to_status: Some(TaskStatus::Done),
        ..entry(
            EXTERNAL_MERGE_SETTLED_EVENT,
            verified_head_note.clone(),
            Some(TaskDecision::ExternalMergeSettled(expected.clone())),
        )
    };
    assert_eq!(read(&typed), Some(expected.clone()));
    let stored = persisted(&typed, "external merge");
    assert_eq!(
        stored["decision"],
        json!({
            "kind": "external_merge_settled", "pr_number": 4938,
            "base_branch": "release-landing", "merge_commit": merge_sha,
        })
    );
    assert_eq!(stored["note"], verified_head_note);

    let typed_without_note = TaskHistoryEntry {
        actor: None,
        note: None,
        ..typed.clone()
    };
    assert_eq!(read(&typed_without_note), Some(expected.clone()));

    // Malformed or unrelated typed decisions never fall through to a valid legacy note.
    let settled =
        |pr, branch: &str, sha: &str| TaskDecision::ExternalMergeSettled(evidence(pr, branch, sha));
    for (case, bad_decision) in [
        ("zero pr number", settled(0, "release-landing", merge_sha)),
        ("blank branch", settled(4938, " ", merge_sha)),
        (
            "abbreviated sha",
            settled(4938, "release-landing", short_sha),
        ),
        ("unrelated decision", other_kind()),
    ] {
        let malformed = TaskHistoryEntry {
            decision: Some(bad_decision),
            ..typed.clone()
        };
        assert_eq!(
            read(&malformed),
            None,
            "{case}: must not fall through to legacy note"
        );
    }

    // Wrong event or non-Done status grants no evidence even with typed decision or valid note.
    use TaskStatus::{Done, Review};
    let landing = LANDING_COMPLETED_EVENT;
    let settled_event = EXTERNAL_MERGE_SETTLED_EVENT;
    for (case, event, to_status) in [
        ("unrelated event", "status_changed", Some(Done)),
        ("landing completed event", landing, Some(Done)),
        ("missing to_status", settled_event, None),
        ("non-done to_status", settled_event, Some(Review)),
    ] {
        let wrong_typed = TaskHistoryEntry {
            actor: None,
            event: event.into(),
            to_status,
            ..typed.clone()
        };
        assert_eq!(read(&wrong_typed), None, "{case} (typed)");
        let wrong_legacy = TaskHistoryEntry {
            decision: None,
            ..wrong_typed
        };
        assert_eq!(read(&wrong_legacy), None, "{case} (legacy)");
    }

    // Legacy notes without a decision resolve all historical forms.
    let legacy = |note: String| TaskHistoryEntry {
        to_status: Some(TaskStatus::Done),
        ..entry(EXTERNAL_MERGE_SETTLED_EVENT, note, None)
    };
    for (case, note, want) in [
        (
            "plain outside Orbit",
            outside(merge_sha).replace("main", "agent-main"),
            evidence(42, "agent-main", merge_sha),
        ),
        (
            "base-refreshed outside Orbit",
            format!(
                "settled from pull request #42 (verified head {head_sha}; delivered head {head_sha} adds only base merges), merged into agent-main at 2026-11-27T00:33:03Z as {merge_sha} outside Orbit"
            ),
            evidence(42, "agent-main", merge_sha),
        ),
        (
            "outside Orbit without timestamp",
            format!(
                "settled from pull request #42, merged into agent-main as {merge_sha} outside Orbit"
            ),
            evidence(42, "agent-main", merge_sha),
        ),
        (
            "owner decision",
            by_owner(merge_sha),
            evidence(41, "main", merge_sha),
        ),
        ("verified-head suffix", verified_head_note, expected),
    ] {
        assert_eq!(read(&legacy(note)), Some(want), "{case}");
    }

    // Abbreviated SHAs and malformed suffixes grant no evidence.
    for (case, bad_note) in [
        ("abbreviated outside Orbit", outside(short_sha)),
        ("abbreviated owner decision", by_owner(short_sha)),
        (
            "abbreviated merge sha with verified-head suffix",
            outside(short_sha) + &verified(head_sha),
        ),
        (
            "abbreviated verified-head sha",
            outside(merge_sha) + &verified(&head_sha[..12]),
        ),
        (
            "trailing text after verified-head suffix",
            outside(merge_sha) + &verified(head_sha) + " extra",
        ),
        (
            "unknown suffix after outside Orbit",
            outside(merge_sha) + "; unexpected",
        ),
        (
            "verified-head suffix on owner decision",
            by_owner(merge_sha) + &verified(head_sha),
        ),
        (
            "empty timestamp after at",
            outside(merge_sha).replace("2026-11-27T00:33:03Z", ""),
        ),
        ("zero pr number", by_owner(merge_sha).replace("#41", "#0")),
    ] {
        assert_eq!(read(&legacy(bad_note)), None, "{case}");
    }
}

/// `TaskDecision::FieldsUpdated` roundtrips with snake_case `TaskDocumentKind`
/// values (including empty `documents` for envelope-only updates), and
/// `TaskHistoryEntry::updated_documents` prefers the typed decision while
/// falling back to legacy notes only when `decision.is_none()`, ignoring
/// unknown legacy tokens without error.
#[test]
fn fields_updated_decision_roundtrip_and_legacy_fallback() {
    use TaskDocumentKind::{AcceptanceCriteria, Description, ExecutionSummary, Plan};

    let all_docs = [Description, AcceptanceCriteria, Plan, ExecutionSummary];
    let expected_note =
        "task fields updated: description, acceptance_criteria, plan, execution_summary";
    assert_eq!(TaskDocumentKind::updated_note(&all_docs), expected_note);
    assert_eq!(TaskDocumentKind::updated_note(&[]), "task fields updated");

    let typed = entry(
        TASK_FIELDS_UPDATED_EVENT,
        expected_note.to_string(),
        fields_updated(&all_docs),
    );
    let stored = persisted(&typed, "all documents");
    assert_eq!(
        stored["decision"],
        json!({
            "kind": "fields_updated",
            "documents": ["description", "acceptance_criteria", "plan", "execution_summary"],
        })
    );
    assert_eq!(stored["note"], expected_note);
    assert_eq!(typed.updated_documents().as_deref(), Some(&all_docs[..]));

    // Envelope-only typed update carries empty documents and overrides any note text.
    let envelope_only = entry(
        TASK_FIELDS_UPDATED_EVENT,
        "task fields updated: description".to_string(),
        fields_updated(&[]),
    );
    let stored_empty = persisted(&envelope_only, "envelope-only");
    assert_eq!(
        stored_empty["decision"],
        json!({"kind": "fields_updated", "documents": []})
    );
    assert_eq!(envelope_only.updated_documents().as_deref(), Some(&[][..]));

    // An unrelated decision never falls back to parsing the note, and a
    // non-updated event yields nothing even with a matching decision or note.
    let note = task_fields_updated_note(&["description"]);
    let unrelated = entry(TASK_FIELDS_UPDATED_EVENT, note.clone(), Some(other_kind()));
    assert_eq!(unrelated.updated_documents(), None);
    let wrong_event = entry("status_changed", note, fields_updated(&[Description]));
    assert_eq!(wrong_event.updated_documents(), None);

    // Pre-change note-only entries parse the note and ignore unknown tokens.
    let known = task_fields_updated_note(&["description", "acceptance_criteria"]);
    let unknown = "task fields updated: description, future_doc, plan, bogus";
    for (case, note, documents) in [
        ("known", Some(known), &[Description, AcceptanceCriteria][..]),
        ("unknown tokens", Some(unknown.into()), &[Description, Plan]),
        ("envelope", Some("task fields updated".into()), &[]),
        ("no note", None, &[]),
    ] {
        let row = entry(TASK_FIELDS_UPDATED_EVENT, note, None);
        let read = row.updated_documents();
        assert_eq!(read.as_deref(), Some(documents), "legacy {case}");
    }
}

/// `ConsensusResolutionSource` serializes with a tagged `kind` discriminator,
/// is omitted when `None`, takes precedence over legacy `provenance` text,
/// and falls back to parsing legacy `provenance` only on pre-change records
/// where `consensus_source` is absent.
#[test]
fn consensus_resolution_source_reads_typed_field_or_legacy_provenance() {
    let now = instant("2026-12-08T00:00:00Z");
    let seat = |seat: &str| ConsensusResolutionSource::Seat { seat: seat.into() };
    use ConsensusResolutionSource::{ElectionIncumbentKept as Kept, QuorumPanel};

    // Tagged serde round-trip for every variant.
    for (source, expected) in [
        (seat("alpha"), json!({"kind": "seat", "seat": "alpha"})),
        (QuorumPanel, json!({"kind": "quorum_panel"})),
        (Kept, json!({"kind": "election_incumbent_kept"})),
    ] {
        assert_eq!(persisted(&source, &expected.to_string()), expected);
    }
    // Non-consensus resolution omits `consensus_source` on serialization.
    let operator = DecisionResolution {
        provenance: Some("dashboard".into()),
        ..resolution("dr-op", "approve", "human:daniel", now)
    };
    let encoded_op = serde_json::to_value(&operator).unwrap();
    assert!(encoded_op.get("consensus_source").is_none());
    assert_eq!(operator.consensus_resolution_source(), None);

    // Pre-change persisted fixtures without `consensus_source` deserialize
    // via `#[serde(default)]` and resolve through legacy `provenance`.
    for (provenance, expected) in [
        (Some("seat alpha"), Some(seat("alpha"))),
        (Some("quorum panel"), Some(QuorumPanel)),
        (Some(ELECTION_KEPT_PROVENANCE), Some(Kept)),
        (Some("seat "), None),
        (Some("dashboard"), None),
        (None, None),
    ] {
        let mut raw = json!({
            "request_id": "dr-legacy",
            "answer_id": "approve",
            "answered_by": CONSENSUS_PEER_ACTOR,
            "answered_at": now,
        });
        if let Some(provenance) = provenance {
            raw["provenance"] = json!(provenance);
        }
        let legacy: DecisionResolution = serde_json::from_value(raw).unwrap();
        assert_eq!(legacy.consensus_source, None, "{provenance:?}");
        let source = legacy.consensus_resolution_source();
        assert_eq!(source, expected, "{provenance:?}");
    }

    // Typed `consensus_source` takes precedence over `provenance` text.
    let typed_override = DecisionResolution {
        provenance: Some("seat stale".into()),
        consensus_source: Some(ConsensusResolutionSource::QuorumPanel),
        ..operator
    };
    assert_eq!(
        typed_override.consensus_resolution_source(),
        Some(ConsensusResolutionSource::QuorumPanel)
    );

    // Derived election incumbent-kept settlement sets both typed `consensus_source`
    // and legacy `provenance`.
    let task = task("in-progress", now);
    let mut election = DecisionRequest::new(
        "ORB-1".into(),
        DecisionGate::ConsensusDecision,
        vec![
            DecisionAnswer::plain("alpha", "alpha", "Seat alpha leads"),
            DecisionAnswer::plain("beta", "beta", "Seat beta leads"),
        ],
        DecisionBinding::ResidentAuthority { revision: 0 },
        "consensus_decision".into(),
        now,
    );
    election.consensus_decision = Some(Box::new(ConsensusDecision {
        tags: vec![CONSENSUS_ELECTION_TAG.into()],
        cycle: "rcy-1".into(),
        route: ConsensusCallRoute {
            list: ConsensusList::QuorumApproval,
            decided_by: CONSENSUS_ELECTION_TAG.into(),
            leader_term: None,
            to_operator: false,
            reader: Some(ConsensusReaderRoute {
                requester: "gamma".into(),
                requester_family: None,
                shadow: false,
            }),
            panel: Some(CouncilPanel {
                seats: vec!["alpha".into(), "beta".into()],
                required: 2,
                opened_at: now,
                ballots: Vec::new(),
                tally: Default::default(),
            }),
        },
        verdicts: Vec::new(),
        disputes: Vec::new(),
        election: Some(ConsensusElection {
            incumbent: Some("alpha".into()),
            cites: vec!["dr-disputed".into()],
            reason: "Fixture election.".into(),
        }),
    }));
    let folded = decision_requests_from_history(
        &task,
        &[election.history_entry("gamma")],
        None,
        now + Duration::hours(3),
    );
    assert_eq!(folded[0].state, DecisionRequestState::Answered);
    let kept = folded[0].resolution.as_ref().unwrap();
    assert_eq!(kept.answer_id, "alpha");
    assert_eq!(kept.provenance.as_deref(), Some(ELECTION_KEPT_PROVENANCE));
    assert_eq!(
        kept.consensus_source,
        Some(ConsensusResolutionSource::ElectionIncumbentKept)
    );
    assert_eq!(
        kept.consensus_resolution_source(),
        Some(ConsensusResolutionSource::ElectionIncumbentKept)
    );
}

/// An act request's outcome: a `script` act's row stays `pending` with its
/// run until the run records it, and the run's outcome settles that row
/// whether it is written before or after the press's own outcome. A row
/// once settled never changes.
#[test]
fn a_script_act_row_is_settled_by_its_run_in_either_write_order() {
    let now = Utc::now();
    let task = task("backlog", now);
    let binding = DecisionBinding::BlockEpisode {
        episode: "fixture".into(),
    };
    let request = request(DecisionGate::ActRequest, binding, "agent", now);
    let row = |tool: &str, digest: &str| DecisionActRow {
        tool: tool.into(),
        digest: digest.into(),
        state: DecisionActState::Pending,
        code: None,
        message: None,
        finished_at: None,
        run_id: None,
        output: None,
    };
    let pending = vec![
        row("orbit.task.update", "sha256:v2:call"),
        row("script:greet", "sha256:v2:script"),
    ];
    let resolution = DecisionResolution {
        provenance: Some("cli".into()),
        act_apply: Some(DecisionActApply {
            writer_pid: None,
            rows: pending.clone(),
        }),
        ..resolution(&request.id, "1", "human:operator", now)
    };
    let applied = |rows: Vec<DecisionActRow>| {
        let applied = DecisionApplied::of_act_rows(request.id.clone(), now, rows);
        let note = serde_json::to_string(&applied).unwrap();
        entry(DECISION_APPLIED_EVENT, note, None)
    };
    // The press: the call applied and the script's run started.
    let mut pressed = pending.clone();
    pressed[0].state = DecisionActState::Applied;
    pressed[1].run_id = Some("jrun-act".into());
    // The run: its own row settled, the others left pending.
    let mut ran = pending.clone();
    ran[1].state = DecisionActState::Applied;
    ran[1].run_id = Some("jrun-act".into());
    ran[1].output = Some(json!({"greeted": "ada"}));

    let read = |entries: Vec<TaskHistoryEntry>| {
        let mut history = vec![request.history_entry("agent"), answered(&resolution)];
        history.extend(entries);
        decision_requests_from_history(&task, &history, None, now)
            .remove(0)
            .resolution
            .unwrap()
            .act_apply
            .unwrap()
            .rows
    };

    let started = read(vec![applied(pressed.clone())]);
    assert_eq!(started[0].state, DecisionActState::Applied);
    assert_eq!(started[1].state, DecisionActState::Pending);
    assert_eq!(started[1].run_id.as_deref(), Some("jrun-act"));
    let outcome = DecisionApplied::of_act_rows(request.id.clone(), now, pressed.clone());
    assert_eq!(outcome.outcome, DecisionApplyOutcome::Unknown);
    assert!(
        outcome
            .summary
            .as_deref()
            .is_some_and(|summary| summary.contains("runs as run jrun-act")),
        "{outcome:?}"
    );

    for (case, order) in [
        (
            "press first",
            vec![applied(pressed.clone()), applied(ran.clone())],
        ),
        (
            "run first",
            vec![applied(ran.clone()), applied(pressed.clone())],
        ),
    ] {
        let rows = read(order);
        assert_eq!(rows[0].state, DecisionActState::Applied, "{case}");
        assert_eq!(rows[1].state, DecisionActState::Applied, "{case}");
        assert_eq!(rows[1].run_id.as_deref(), Some("jrun-act"), "{case}");
        assert_eq!(rows[1].output, Some(json!({"greeted": "ada"})), "{case}");
    }

    // A settled row never changes: a later outcome for it is ignored.
    let mut failed = ran.clone();
    failed[1].state = DecisionActState::Failed;
    failed[1].code = Some("script_exited".into());
    let rows = read(vec![applied(pressed), applied(ran), applied(failed)]);
    assert_eq!(rows[1].state, DecisionActState::Applied);
    assert!(rows[1].code.is_none());
}

/// `TaskDecision::ResumeCoupling` serializes as snake_case `resume_coupling` on
/// both `resume_readmitted` and `resume_review_restored` entries and event
/// rows, changes only the raw `decision` field, and leaves decisionless legacy
/// JSON entries with and without the exact auto-fix suffix loadable.
#[test]
fn resume_coupling_decision_roundtrips_and_legacy_rows_load_without_decision() {
    let at = instant("2026-12-17T00:00:00Z");
    let decision = TaskDecision::ResumeCoupling {
        owner_run_id: "batch".into(),
        resumed_run_id: "retry".into(),
    };
    let expected_decision = json!({
        "kind": "resume_coupling",
        "owner_run_id": "batch",
        "resumed_run_id": "retry",
    });
    assert_eq!(serde_json::to_value(&decision).unwrap(), expected_decision);

    for (event, to_status, stage, reused_promotion) in [
        (
            "resume_readmitted",
            TaskStatus::InProgress,
            "in-progress",
            false,
        ),
        ("resume_review_restored", TaskStatus::Review, "review", true),
    ] {
        for suffix in ["", "; out_of_run_auto_fix=true"] {
            let note = format!(
                "resume lineage reconciliation: run 'retry' resumes 'batch'; stage={stage}; \
                 blocking_run=batch; reused_promotion={reused_promotion}; owner_run_id=batch{suffix}"
            );
            // Actual pre-change raw JSON without a `decision` key.
            let raw = json!({
                "at": "2026-12-17T00:00:00Z",
                "by": "system",
                "event": event,
                "note": note,
                "from_status": "blocked",
                "to_status": to_status,
            });
            let (_, _, stored) = typed_beside_legacy(&raw, decision.clone());
            assert_eq!(stored, expected_decision, "{event}{suffix}");

            let event_row = TaskEventRowV2 {
                actor: None,
                schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                event_id: "E-0001".into(),
                at,
                by: "system".into(),
                event_type: event.into(),
                note: Some(note.clone()),
                from_status: Some(TaskStatus::Blocked),
                to_status: Some(to_status),
                operation_id: None,
                decision: Some(decision.clone()),
                surface: None,
                caller: None,
            };
            event_row.validate().unwrap();
            let mut row_json = persisted(&event_row, note.as_str());
            assert_eq!(row_json["decision"], expected_decision, "{event}{suffix}");

            row_json.as_object_mut().unwrap().remove("decision");
            let legacy_row: TaskEventRowV2 = serde_json::from_value(row_json).unwrap();
            legacy_row.validate().unwrap();
            assert_eq!(legacy_row.decision, None, "{event}{suffix}");
            assert_eq!(legacy_row.note.as_deref(), Some(note.as_str()));
        }
    }
}

/// `PreservedPublication::from_history_entry` decodes legacy decisionless JSON
/// notes (with `failure_handoff` omitted or `true`), prefers a matching
/// `TaskDecision::PreservedPublication` even when `entry.note` disagrees or is
/// non-JSON, and refuses a mismatched decision or wrong event without falling
/// back to the note.
#[test]
fn preserved_publication_is_read_from_its_decision_or_a_legacy_note() {
    let pipeline_record = PreservedPublication {
        schema_version: 1,
        source_run_id: "jrun-pipeline".into(),
        task_digest: "digest-a".into(),
        failure_handoff: false,
    };
    let handoff_record = PreservedPublication {
        schema_version: 1,
        source_run_id: "jrun-handoff".into(),
        task_digest: "digest-b".into(),
        failure_handoff: true,
    };

    // (1) Actual legacy decisionless JSON-note fixtures: omitted and true.
    for (raw_note, expected) in [
        (
            r#"{"schema_version":1,"source_run_id":"jrun-pipeline","task_digest":"digest-a"}"#,
            &pipeline_record,
        ),
        (
            r#"{"schema_version":1,"source_run_id":"jrun-handoff","task_digest":"digest-b","failure_handoff":true}"#,
            &handoff_record,
        ),
    ] {
        let at = "2026-12-19T00:00:00Z";
        let raw_legacy = system_row(at, PUBLISHED_OWNER_REQUEUED_EVENT, raw_note);
        let decision = read_both(
            &raw_legacy,
            TaskDecision::PreservedPublication(expected.clone()),
            expected,
            |row| PreservedPublication::from_history_entry(row).unwrap(),
            raw_note,
        );
        assert_eq!(decision["kind"], "preserved_publication");
        assert_eq!(
            decision.get("failure_handoff").is_some(),
            expected.failure_handoff
        );
    }

    // (2) Matching typed decision wins even when note disagrees or is non-JSON.
    // (3) A mismatched decision or wrong event beside a valid note is refused.
    let disagreeing_note = serde_json::to_string(&handoff_record).unwrap();
    let precedence = Precedence {
        case: "preserved publication",
        event: PUBLISHED_OWNER_REQUEUED_EVENT,
        decision: TaskDecision::PreservedPublication(pipeline_record.clone()),
        note: serde_json::to_string(&pipeline_record).unwrap(),
        record: pipeline_record,
        read: |row: &TaskHistoryEntry| PreservedPublication::from_history_entry(row).ok(),
    };
    precedence.wins_over([Some(&disagreeing_note), Some("not-json-at-all")]);
    precedence.refuses([other_kind()]);
    precedence.refuses_another_event();

    // Unknown fields in legacy note are still rejected by deny_unknown_fields.
    let unknown_field = entry(
        PUBLISHED_OWNER_REQUEUED_EVENT,
        r#"{"schema_version":1,"source_run_id":"jrun-x","task_digest":"d","extra":true}"#
            .to_string(),
        None,
    );
    assert!(PreservedPublication::from_history_entry(&unknown_field).is_err());
}

/// `source_repair_reservations` and `source_repair_authorizations` decode
/// legacy decisionless JSON notes for both `SOURCE_REPAIR_RESERVED` and
/// `SOURCE_REPAIR_RECONCILED`, prefer matching typed `TaskDecision` payloads
/// even when `entry.note` disagrees or is non-JSON, refuse mismatched
/// decisions beside valid JSON notes, and enforce typed `PartialEq`
/// reconciliation immutability.
#[test]
fn source_repair_reservations_and_reconciliations_read_typed_decisions_or_legacy_notes() {
    let reserved_at = instant("2026-12-19T10:00:00Z");
    let reconciled_at = instant("2026-12-19T10:05:00Z");

    let reservation = SourceRepairAdmission {
        request_key: "repair-1".into(),
        binding: SourceRepairBinding {
            schema_version: 1,
            workspace_id: "ws_orbit".into(),
            task_id: "ORB-1".into(),
            source_run_id: "jrun-src".into(),
            machine_id: "hm_owner".into(),
            source_digest: "src-digest".into(),
            task_digest: "task-digest-v1".into(),
            repository: "owner/repo".into(),
            remote_url: "https://example.invalid/owner/repo.git".into(),
            branch: "orbit/ORB-1".into(),
            pull_request: "17".into(),
            pull_request_url: "https://example.invalid/owner/repo/pull/17".into(),
            head_sha: "a".repeat(40),
            base_sha: "b".repeat(40),
            base_branch: "agent-main".into(),
            superseded: None,
            checkpoint_owner: None,
            candidate_head_sha: None,
            candidate_ref: None,
            retained_patch: None,
            base_only_merge: None,
            held_resume_tip: None,
        },
        diagnosis: "Fix compiler defect on PR #17".into(),
        unmet_acceptance: None,
        policy_digest: Some("policy-digest-1".into()),
        authorized_by: "human:daniel".into(),
        authorizer_provenance: "operator-override".into(),
        authorized_at: reserved_at,
        attempt: 1,
        review: ReviewAdmission {
            contract_version: 1,
            policy_version: 1,
            timing: ReviewTiming::BeforePr,
            timing_source: "workspace".into(),
            crew: Some("neon@high".into()),
            crew_source: "workspace".into(),
            crew_pool: Vec::new(),
            budget: ReviewBudget { minutes: 30 },
            required_validation_commands: Some(vec!["make ci-guards".into()]),
            baseline_commands: Vec::new(),
            host_evidence: Vec::new(),
            selective_before_landing: None,
            captured_at: reserved_at,
        },
        preserved_completion_hold: None,
    };

    let mut authorization = reservation.clone();
    authorization.binding.task_digest = "task-digest-v2".into();
    authorization.authorized_at = reconciled_at;
    authorization.review.captured_at = reconciled_at;
    let reconciliation = SourceRepairReconciliation {
        reservation: reservation.clone(),
        authorization: authorization.clone(),
    };

    // (1) Actual legacy decisionless JSON-note fixtures for both events.
    let legacy_reserved_note = concat!(
        r#"{"request_key":"repair-1","binding":{"schema_version":1,"workspace_id":"ws_orbit","#,
        r#""task_id":"ORB-1","source_run_id":"jrun-src","machine_id":"hm_owner","#,
        r#""source_digest":"src-digest","task_digest":"task-digest-v1","repository":"owner/repo","#,
        r#""remote_url":"https://example.invalid/owner/repo.git","branch":"orbit/ORB-1","#,
        r#""pull_request":"17","pull_request_url":"https://example.invalid/owner/repo/pull/17","#,
        r#""head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","#,
        r#""base_sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","base_branch":"agent-main"},"#,
        r#""diagnosis":"Fix compiler defect on PR #17","policy_digest":"policy-digest-1","#,
        r#""authorized_by":"human:daniel","authorizer_provenance":"operator-override","#,
        r#""authorized_at":"2026-12-19T10:00:00Z","attempt":1,"review":{"contract_version":1,"#,
        r#""policy_version":1,"timing":"before-pr","timing_source":"workspace","#,
        r#""crew":"neon@high","crew_source":"workspace","budget":{"minutes":30},"#,
        r#""required_validation_commands":["make ci-guards"],"#,
        r#""captured_at":"2026-12-19T10:00:00Z"}}"#
    );
    let legacy_reconciled_note = format!(
        r#"{{"reservation":{legacy_reserved_note},"authorization":{}}}"#,
        serde_json::to_string(&authorization).unwrap()
    );

    let raw_legacy_reserved = system_row(
        "2026-12-19T10:00:00Z",
        SOURCE_REPAIR_RESERVED,
        legacy_reserved_note,
    );
    let raw_legacy_reconciled = system_row(
        "2026-12-19T10:05:00Z",
        SOURCE_REPAIR_RECONCILED,
        &legacy_reconciled_note,
    );
    // Typed entries persist their decision tag beside the legacy note and
    // round-trip cleanly.
    let (legacy_reserved, typed_reserved, decision) = typed_beside_legacy(
        &raw_legacy_reserved,
        TaskDecision::SourceRepairReserved(Box::new(reservation.clone())),
    );
    assert_eq!(decision["kind"], "source_repair_reserved");
    let (legacy_reconciled, typed_reconciled, decision) = typed_beside_legacy(
        &raw_legacy_reconciled,
        TaskDecision::SourceRepairReconciled(Box::new(reconciliation.clone())),
    );
    assert_eq!(decision["kind"], "source_repair_reconciled");

    for (case, reserved, reconciled) in [
        ("legacy", &legacy_reserved, &legacy_reconciled),
        ("typed", &typed_reserved, &typed_reconciled),
    ] {
        let reservations = source_repair_reservations(std::slice::from_ref(reserved)).unwrap();
        assert_eq!(reservations, vec![reservation.clone()], "{case}");
        let history = [reserved.clone(), reconciled.clone()];
        let authorizations = source_repair_authorizations(&history).unwrap();
        assert_eq!(authorizations, vec![authorization.clone()], "{case}");
    }

    // (2) Matching typed TaskDecision wins even when entry.note disagrees or is non-JSON.
    // (3) Mismatched TaskDecision beside a valid JSON note is refused for both events.
    let mut different_admission = reservation.clone();
    different_admission.diagnosis = "disagreeing note diagnosis".into();
    let disagreeing_reserved_note = serde_json::to_string(&different_admission).unwrap();
    let disagreeing_reconciled_note = serde_json::to_string(&SourceRepairReconciliation {
        reservation: different_admission.clone(),
        authorization: different_admission,
    })
    .unwrap();

    type Read = fn(&TaskHistoryEntry) -> Option<Vec<SourceRepairAdmission>>;
    let reserved_reads: [(&str, Read); 2] = [
        ("reserved reservations", |row| {
            source_repair_reservations(std::slice::from_ref(row)).ok()
        }),
        ("reserved authorizations", |row| {
            source_repair_authorizations(std::slice::from_ref(row)).ok()
        }),
    ];
    for (case, read) in reserved_reads {
        let precedence = Precedence {
            case,
            event: SOURCE_REPAIR_RESERVED,
            decision: TaskDecision::SourceRepairReserved(Box::new(reservation.clone())),
            note: legacy_reserved_note.into(),
            record: vec![reservation.clone()],
            read,
        };
        precedence.wins_over([Some(&disagreeing_reserved_note), Some("not-json-at-all")]);
        precedence.refuses([
            other_kind(),
            TaskDecision::SourceRepairReconciled(Box::new(reconciliation.clone())),
        ]);
    }

    let precedence = Precedence {
        case: "reconciled authorizations",
        event: SOURCE_REPAIR_RECONCILED,
        decision: TaskDecision::SourceRepairReconciled(Box::new(reconciliation.clone())),
        note: legacy_reconciled_note,
        record: vec![authorization],
        read: |row: &TaskHistoryEntry| {
            source_repair_authorizations(&[typed_reserved.clone(), row.clone()]).ok()
        },
    };
    precedence.wins_over([Some(&disagreeing_reconciled_note), Some("not-json-at-all")]);
    precedence.refuses([
        other_kind(),
        TaskDecision::SourceRepairReserved(Box::new(reservation.clone())),
    ]);

    // Typed PartialEq immutability check refuses divergent reconciliation fields.
    let mut drifted_reconciliation = reconciliation;
    drifted_reconciliation.authorization.diagnosis = "changed diagnosis".into();
    let drifted_entry = entry(
        SOURCE_REPAIR_RECONCILED,
        serde_json::to_string(&drifted_reconciliation).unwrap(),
        Some(TaskDecision::SourceRepairReconciled(Box::new(
            drifted_reconciliation,
        ))),
    );
    assert!(source_repair_authorizations(&[typed_reserved, drifted_entry]).is_err());
}

#[test]
fn unknown_decision_kind_round_trips_losslessly_and_is_absent_to_readers() {
    let raw_decision_str = concat!(
        r#"{"kind":"future_widget_recorded","zeta":"last","alpha":1,"ratio":2.5,"#,
        r#""whole_float":3.0,"flag":true,"empty":null,"#,
        r#""nested":{"b":[1,{"k":"v"},null,false],"a":"first"}}"#,
    );
    let raw_decision: Value = serde_json::from_str(raw_decision_str).unwrap();

    // Standalone TaskDecision decodes and re-serializes verbatim (including key order).
    let decoded_decision: TaskDecision = serde_json::from_str(raw_decision_str).unwrap();
    let reencoded_decision_str = serde_json::to_string(&decoded_decision).unwrap();
    assert_eq!(reencoded_decision_str, raw_decision_str);
    assert_eq!(
        serde_json::to_value(&decoded_decision).unwrap(),
        raw_decision
    );
    assert!(!matches!(
        decoded_decision,
        TaskDecision::RunTransition { .. }
            | TaskDecision::DrainApproved { .. }
            | TaskDecision::DrainApprovalHeld { .. }
            | TaskDecision::AgentBlocked { .. }
            | TaskDecision::FieldsUpdated { .. }
    ));

    // TaskHistoryEntry carrying an unknown decision beside a valid legacy note
    // keeps the decision verbatim and never falls back to the note.
    let blocker_note = format!(
        "{TASK_BLOCKED_BY_AGENT_MARKER} kind=missing_acceptance_criteria an agent declared a blocker"
    );
    let history_json = json!({
        "at": "2026-12-20T00:00:00Z",
        "by": "system",
        "event": TASK_BLOCKED_BY_AGENT_EVENT,
        "note": blocker_note,
        "decision": raw_decision,
    });
    let history_entry: TaskHistoryEntry = serde_json::from_value(history_json.clone()).unwrap();
    assert_eq!(serde_json::to_value(&history_entry).unwrap(), history_json);
    assert_eq!(
        serde_json::to_string(history_entry.decision.as_ref().unwrap()).unwrap(),
        raw_decision_str
    );
    assert_eq!(history_entry.agent_blocker_kind(), None);
    assert_eq!(HeldCandidate::from_entry(&history_entry), None);
    assert_eq!(ContextFilesWidening::from_entry(&history_entry), None);
    assert_eq!(KnownRedValidation::from_entry(&history_entry), None);
    assert_eq!(FlakyValidation::from_entry(&history_entry), None);
    assert_eq!(PostDeployOwed::from_entry(&history_entry), None);
    assert_eq!(PostDeployResult::from_entry(&history_entry), None);
    assert!(!schedule_overridden(
        std::slice::from_ref(&history_entry),
        history_entry.at
    ));
    assert_eq!(history_entry.updated_documents(), None);

    // A known FieldsUpdated entry, a legacy decisionless entry, and an unknown
    // entry all round-trip together without altering any of them.
    let legacy_json = json!({
        "at": "2026-12-20T00:00:00Z",
        "by": "system",
        "event": "created",
        "note": "legacy"
    });
    let known_json = json!({
        "at": "2026-12-20T00:00:01Z",
        "by": "system",
        "event": "updated",
        "note": null,
        "decision": {
            "kind": "fields_updated",
            "documents": ["plan"]
        }
    });
    let list_json = Value::Array(vec![legacy_json, known_json, history_json]);
    let list: Vec<TaskHistoryEntry> = serde_json::from_value(list_json.clone()).unwrap();
    assert_eq!(
        list[1].updated_documents().as_deref(),
        Some(&[TaskDocumentKind::Plan][..])
    );
    assert_eq!(serde_json::to_value(&list).unwrap(), list_json);

    // TaskEventRowV2 (events.jsonl persistence shape) also round-trips verbatim.
    let event_row_json = json!({
        "schema_version": TASK_ARTIFACT_SCHEMA_VERSION,
        "event_id": "EV-0099",
        "at": "2026-12-20T00:00:02Z",
        "by": "system",
        "type": "future_event",
        "decision": raw_decision,
    });
    let event_row: TaskEventRowV2 = serde_json::from_value(event_row_json.clone()).unwrap();
    assert_eq!(serde_json::to_value(&event_row).unwrap(), event_row_json);
    assert_eq!(
        serde_json::to_string(event_row.decision.as_ref().unwrap()).unwrap(),
        raw_decision_str
    );

    // Exhaustive matches handle Unknown explicitly without panicking.
    let is_known_variant = match &decoded_decision {
        TaskDecision::Unknown(_) => false,
        TaskDecision::ReviewSettlement(_)
        | TaskDecision::DesktopMutation(_)
        | TaskDecision::FinalRecovery { .. }
        | TaskDecision::TransientInfraBlock(_)
        | TaskDecision::TransientInfraRequeue(_)
        | TaskDecision::PilotAdmission { .. }
        | TaskDecision::PilotOperatorHandoff { .. }
        | TaskDecision::PilotAssessmentEdited { .. }
        | TaskDecision::PilotUnresolved { .. }
        | TaskDecision::DrainApproved { .. }
        | TaskDecision::RunTransition { .. }
        | TaskDecision::ScheduleOverride(_)
        | TaskDecision::WorkflowAdmission { .. }
        | TaskDecision::DrainApprovalHeld { .. }
        | TaskDecision::CandidateHeld(_)
        | TaskDecision::ContextFilesWidened(_)
        | TaskDecision::KnownRedValidation(_)
        | TaskDecision::FlakyValidation(_)
        | TaskDecision::BaselineRedHold(_)
        | TaskDecision::BaselineHoldVerdict(_)
        | TaskDecision::RegressionRiskMarked(_)
        | TaskDecision::SourceRepairPublication(_)
        | TaskDecision::PrSectionGap(_)
        | TaskDecision::PrEvidenceFollowup(_)
        | TaskDecision::PrDraftRecovery(_)
        | TaskDecision::PrAutoFixReadDeferred(_)
        | TaskDecision::PrAutoFixBaseRed(_)
        | TaskDecision::PrAutoFixHeadFailure(_)
        | TaskDecision::PrAutoFixSharedRepair(_)
        | TaskDecision::CodeScanningAlert(_)
        | TaskDecision::CodeScanningGroup(_)
        | TaskDecision::CiFailureIdentity(_)
        | TaskDecision::TagsChanged(_)
        | TaskDecision::JobStepInvocation(_)
        | TaskDecision::AgentBlocked { .. }
        | TaskDecision::CompletionHeld(_)
        | TaskDecision::CompletionHoldPending(_)
        | TaskDecision::CompletionHoldReconciled { .. }
        | TaskDecision::CrewAssignment(_)
        | TaskDecision::CiRerunReserved(_)
        | TaskDecision::ExternalMergeSettled(_)
        | TaskDecision::FieldsUpdated { .. }
        | TaskDecision::ContextCreationAuthorized(_)
        | TaskDecision::PostDeployOwed(_)
        | TaskDecision::PostDeployResult(_)
        | TaskDecision::ResumeCoupling { .. }
        | TaskDecision::FindingVerification(_)
        | TaskDecision::LandingRepairRequeued(_)
        | TaskDecision::LandingRepairExhausted(_)
        | TaskDecision::ClaimCandidateKept(_)
        | TaskDecision::CandidateResume(_)
        | TaskDecision::PreservedPublication(_)
        | TaskDecision::SourceRepairReserved(_)
        | TaskDecision::SourceRepairReconciled(_)
        | TaskDecision::SourceRepairLinked(_)
        | TaskDecision::MergeQuotaRecovery(_)
        | TaskDecision::PrAutoFixOutOfRunStart(_)
        | TaskDecision::PrAutoFixAdmitted(_)
        | TaskDecision::PrAutoFixNoEditRerun(_)
        | TaskDecision::PrChecksRetrigger(_)
        | TaskDecision::PullRequestDelivered(_)
        | TaskDecision::ReviewVerdict(_)
        | TaskDecision::PrBaseUpdateReserved(_)
        | TaskDecision::PrInfrastructureReserved(_)
        | TaskDecision::HeldReviewEvidence(_) => true,
    };
    assert!(!is_known_variant);

    // Malformed payloads for known kinds, missing/non-string kind, and non-objects
    // are still rejected rather than downgraded to Unknown.
    for invalid in [
        json!({"kind": "run_transition"}),
        json!({"kind": "run_transition", "run_id": 123}),
        json!({"kind": "pilot_admission", "operation_id": "op", "verdict": "not_a_verdict"}),
        json!({"kind": "fields_updated", "documents": ["not_a_doc"]}),
        json!({"run_id": "jrun-1"}),
        json!({"kind": 42}),
        json!(null),
        json!("run_transition"),
        json!([]),
    ] {
        assert!(
            serde_json::from_value::<TaskDecision>(invalid.clone()).is_err(),
            "malformed decision must still fail to deserialize: {invalid}"
        );
    }
}

/// `SourceRepairLink::from_history_entry` decodes legacy decisionless JSON
/// notes, prefers a matching `TaskDecision::SourceRepairLinked` even when
/// `entry.note` disagrees, is non-JSON, or is absent, and refuses a mismatched
/// decision, wrong event, or unknown legacy field without falling back to the
/// note.
#[test]
fn source_repair_link_is_read_from_its_decision_or_a_legacy_note() {
    let record = SourceRepairLink {
        request_key: "repair-1".into(),
        run_id: "jrun-repair-1".into(),
    };

    // (1) Actual legacy decisionless JSON-note fixture decodes cleanly.
    let raw_note = r#"{"request_key":"repair-1","run_id":"jrun-repair-1"}"#;
    let raw_legacy = system_row("2026-12-19T10:01:00Z", SOURCE_REPAIR_LINKED, raw_note);
    // The typed entry persists `kind = "source_repair_linked"` beside the
    // retained JSON note and round-trips cleanly.
    let decision = read_both(
        &raw_legacy,
        TaskDecision::SourceRepairLinked(record.clone()),
        &record,
        |row| SourceRepairLink::from_history_entry(row).unwrap(),
        "source repair link",
    );
    assert_eq!(
        decision,
        json!({
            "kind": "source_repair_linked",
            "request_key": "repair-1",
            "run_id": "jrun-repair-1",
        })
    );

    // (2) Matching typed decision wins even when note disagrees, is non-JSON, or is absent.
    // (3) A mismatched decision or wrong event beside a valid note is refused.
    let disagreeing_note = serde_json::to_string(&SourceRepairLink {
        request_key: "other-key".into(),
        run_id: "jrun-other".into(),
    })
    .unwrap();
    let precedence = Precedence {
        case: "source repair link",
        event: SOURCE_REPAIR_LINKED,
        decision: TaskDecision::SourceRepairLinked(record.clone()),
        note: raw_note.into(),
        record,
        read: |row: &TaskHistoryEntry| SourceRepairLink::from_history_entry(row).ok(),
    };
    precedence.wins_over([Some(&disagreeing_note), Some("not-json-at-all"), None]);
    precedence.refuses([
        other_kind(),
        TaskDecision::RunTransition {
            run_id: "jrun-repair-1".into(),
            failure: None,
        },
    ]);
    precedence.refuses_another_event();

    // Unknown fields in legacy note are rejected by deny_unknown_fields.
    let unknown_field = entry(
        SOURCE_REPAIR_LINKED,
        r#"{"request_key":"repair-1","run_id":"jrun-repair-1","extra":true}"#.to_string(),
        None,
    );
    assert!(SourceRepairLink::from_history_entry(&unknown_field).is_err());
}

/// A drain's merge-quota recovery audit is read from its
/// `TaskDecision::MergeQuotaRecovery`, which wins over any note beside it; an
/// entry written before the decision is read from its 7-key JSON note; and a
/// decision of another kind is never read through the note.
#[test]
fn merge_quota_recovery_is_read_from_its_decision_or_a_legacy_note() {
    let record = MergeQuotaRecoveryRecord {
        pr_number: "501".into(),
        source_run_id: "jrun-held".into(),
        resumed_run_id: "jrun-resumed".into(),
        reset_epoch_seconds: 1_798_000_000,
        reset_at: chrono::DateTime::from_timestamp(1_798_000_000, 0).unwrap(),
        attempt: 2,
        drain_run_id: "jrun-drain".into(),
    };

    // (1) A history entry exactly as written before the typed decision.
    let raw_note = concat!(
        r#"{"pr_number":"501","source_run_id":"jrun-held","resumed_run_id":"jrun-resumed","#,
        r#""reset_epoch_seconds":1798000000,"reset_at":"2026-12-23T04:26:40Z","attempt":2,"#,
        r#""drain_run_id":"jrun-drain"}"#,
    );
    let at = "2026-12-23T07:10:00Z";
    let raw_legacy = system_row(at, MERGE_QUOTA_RECOVERY_EVENT, raw_note);
    // The typed entry keeps the legacy note byte for byte and adds the
    // decision under its `kind`.
    assert_eq!(serde_json::to_string(&record).unwrap(), raw_note);
    let decision = read_both(
        &raw_legacy,
        TaskDecision::MergeQuotaRecovery(record.clone()),
        &Some(record.clone()),
        MergeQuotaRecoveryRecord::from_history_entry,
        "merge quota recovery",
    );
    let mut expected: Value = serde_json::from_str(raw_note).unwrap();
    expected
        .as_object_mut()
        .unwrap()
        .shift_insert(0, "kind".into(), json!("merge_quota_recovery"));
    assert_eq!(decision, expected);

    // (2) A matching decision wins over a disagreeing, non-JSON or absent note.
    // (3) Another kind of decision, or another event, yields nothing.
    let disagreeing = serde_json::to_string(&MergeQuotaRecoveryRecord {
        pr_number: "999".into(),
        resumed_run_id: "jrun-other".into(),
        ..record.clone()
    })
    .unwrap();
    let precedence = Precedence {
        case: "merge quota recovery",
        event: MERGE_QUOTA_RECOVERY_EVENT,
        decision: TaskDecision::MergeQuotaRecovery(record.clone()),
        note: raw_note.into(),
        record,
        read: MergeQuotaRecoveryRecord::from_history_entry,
    };
    precedence.wins_over([Some(&disagreeing), Some("not json"), None]);
    precedence.refuses([
        other_kind(),
        TaskDecision::RunTransition {
            run_id: "jrun-resumed".into(),
            failure: None,
        },
    ]);
    precedence.refuses_another_event();
}

#[test]
fn review_fix_validation_failure_times_ignores_quoted_or_comment_only_escalation_prose() {
    use orbit_types::task::TaskComment;
    use orbit_types::workflow::{
        REVIEW_FIX_VALIDATION_FAILURE_SCHEMA_VERSION, RecordedReviewFixValidationFailure,
        review_fix_validation_failure_times,
    };

    let at = chrono::DateTime::parse_from_rfc3339("2026-12-23T08:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let quoted_comment = TaskComment {
        actor: None,
        at,
        by: "system".to_string(),
        message: "Quoted example: ## Review gate escalation — Verdict: `reject`.".to_string(),
        operation_id: None,
    };
    let legacy_prose_comment = TaskComment {
        actor: None,
        at: at + chrono::Duration::seconds(5),
        by: "system".to_string(),
        message: concat!(
            "## Review gate escalation\n\n",
            "Verdict: `reject`. The reviewer's fixes did not pass owner revalidation."
        )
        .to_string(),
        operation_id: None,
    };
    assert_eq!(
        review_fix_validation_failure_times(&[], &[quoted_comment.clone(), legacy_prose_comment]),
        Vec::<chrono::DateTime<chrono::Utc>>::new(),
        "expired comment-only decoder must not count prose or quoted phrases"
    );

    let typed = RecordedReviewFixValidationFailure {
        schema_version: REVIEW_FIX_VALIDATION_FAILURE_SCHEMA_VERSION,
        run_id: "jrun-fix-1".to_string(),
        attempt_id: Some("rv-1".to_string()),
        candidate_commit: "a".repeat(40),
    }
    .history_entry(at, "system")
    .unwrap();
    assert_eq!(
        review_fix_validation_failure_times(&[typed], &[quoted_comment]),
        vec![at],
        "typed review_fix_validation_failed history entries still count"
    );
}

#[test]
fn pull_request_delivered_is_read_from_its_decision_or_a_legacy_note() {
    use orbit_types::task::PullRequestDeliveryEvidence;

    let commit = "b".repeat(40);
    let other_commit = "c".repeat(40);
    let raw_note = format!(
        "completion authorized by run jrun-1; delivered by pull request #412 merged as {commit}"
    );
    let raw_legacy = json!({
        "at": "2026-12-23T09:00:00Z",
        "by": "system",
        "event": "status_changed",
        "note": raw_note,
        "to_status": "done",
    });
    let expected = PullRequestDeliveryEvidence {
        pr_number: 412,
        merge_commit: commit.clone(),
    };
    let (legacy, typed, decision) = typed_beside_legacy(
        &raw_legacy,
        TaskDecision::PullRequestDelivered(expected.clone()),
    );
    assert_eq!(
        decision,
        json!({
            "kind": "pull_request_delivered",
            "pr_number": 412,
            "merge_commit": commit,
        })
    );
    // The standalone decision has the same wire shape as the embedded one.
    let direct = TaskDecision::PullRequestDelivered(expected.clone());
    assert_eq!(serde_json::to_value(&direct).unwrap(), decision);
    assert_eq!(
        serde_json::from_value::<TaskDecision>(decision).unwrap(),
        direct
    );
    for (case, row) in [("legacy", &legacy), ("typed", &typed)] {
        let parsed = PullRequestDeliveryEvidence::from_history_entry(row);
        assert_eq!(parsed.as_ref(), Some(&expected), "{case}");
        assert_eq!(
            parsed.as_ref().and_then(|e| e.verified_merge_commit()),
            Some(expected.merge_commit.as_str()),
            "{case}"
        );
    }

    // A PullRequestDelivered decision wins over a disagreeing, non-delivery,
    // or absent note.
    let disagreeing_note = format!(
        "completion authorized by run jrun-2; delivered by pull request #999 merged as {other_commit}"
    );
    for note in [Some(disagreeing_note), Some("plain note".into()), None] {
        let row = TaskHistoryEntry {
            note,
            ..typed.clone()
        };
        assert_eq!(
            PullRequestDeliveryEvidence::from_history_entry(&row),
            Some(expected.clone())
        );
    }

    // Empty or abbreviated merge_commit on a typed decision still returns the
    // PR number from `from_history_entry` (for `landing_pr`), while
    // `verified_merge_commit` refuses it.
    for bad_commit in ["", &commit[..12], "not-a-commit"] {
        let partial = PullRequestDeliveryEvidence {
            pr_number: 412,
            merge_commit: bad_commit.into(),
        };
        let row = TaskHistoryEntry {
            note: Some(raw_note.clone()),
            decision: Some(TaskDecision::PullRequestDelivered(partial.clone())),
            ..legacy.clone()
        };
        let read = PullRequestDeliveryEvidence::from_history_entry(&row).unwrap();
        assert_eq!(read, partial);
        assert_eq!(read.verified_merge_commit(), None);
    }

    // A zero PR number on a typed decision returns None without consulting the note.
    let zero_pr = TaskHistoryEntry {
        decision: Some(TaskDecision::PullRequestDelivered(
            PullRequestDeliveryEvidence {
                pr_number: 0,
                merge_commit: commit.clone(),
            },
        )),
        ..legacy.clone()
    };
    assert_eq!(
        PullRequestDeliveryEvidence::from_history_entry(&zero_pr),
        None
    );

    // An entry with a different decision never falls back to the legacy note.
    for other_decision in [
        other_kind(),
        TaskDecision::RunTransition {
            run_id: "jrun-1".into(),
            failure: None,
        },
        TaskDecision::ExternalMergeSettled(ExternalMergeSettlementEvidence {
            pr_number: 412,
            base_branch: "agent-main".into(),
            merge_commit: commit.clone(),
        }),
    ] {
        let row = TaskHistoryEntry {
            decision: Some(other_decision),
            ..legacy.clone()
        };
        assert_eq!(PullRequestDeliveryEvidence::from_history_entry(&row), None);
    }

    // Legacy notes with an abbreviated commit or non-done transition return None.
    let abbreviated = TaskHistoryEntry {
        note: Some(format!(
            "completion authorized; delivered by pull request #412 merged as {}",
            &commit[..12]
        )),
        ..legacy.clone()
    };
    assert_eq!(
        PullRequestDeliveryEvidence::from_history_entry(&abbreviated),
        None
    );
    let not_done = TaskHistoryEntry {
        to_status: Some(TaskStatus::Review),
        ..typed
    };
    assert_eq!(
        PullRequestDeliveryEvidence::from_history_entry(&not_done),
        None
    );
}

#[test]
fn final_recovery_completed_commit_is_read_from_paired_decision_or_legacy_note() {
    use orbit_types::task::{
        FINAL_RECOVERY_COMPLETED_EVENT, FINAL_RECOVERY_DECIDED_EVENT, RecordedFinalRecovery,
        paired_final_recovery_entry,
    };
    use orbit_types::workflow::RecoveryFault;

    let at = instant("2026-12-23T10:00:00Z");
    let commit = "d".repeat(40);
    let other_commit = "e".repeat(40);
    let tie_commit = "f".repeat(40);
    let legacy_note = format!(
        "final recovery (run_id=jrun-rec): covering commit {commit} is reachable from 'agent-main'"
    );
    let make_completed = |note: Option<String>, decision: Option<TaskDecision>| TaskHistoryEntry {
        at,
        to_status: Some(TaskStatus::Done),
        ..entry(FINAL_RECOVERY_COMPLETED_EVENT, note, decision)
    };
    let make_decided_with_fault =
        |at: DateTime<Utc>, run_id: &str, outcome: RecordedFinalRecovery, fault: RecoveryFault| {
            TaskHistoryEntry {
                at,
                ..entry(
                    FINAL_RECOVERY_DECIDED_EVENT,
                    Some(format!(
                        "final_recovery run_id={run_id} decision=complete_no_diff"
                    )),
                    Some(TaskDecision::FinalRecovery {
                        run_id: run_id.into(),
                        decision: "complete_no_diff".into(),
                        outcome,
                        fault,
                        fault_evidence: String::new(),
                        fault_judged_by: None,
                    }),
                )
            }
        };
    let make_decided = |at: DateTime<Utc>, run_id: &str, outcome: RecordedFinalRecovery| {
        make_decided_with_fault(at, run_id, outcome, RecoveryFault::Unknown)
    };
    let completed = |evidence_commit: String| RecordedFinalRecovery::Completed {
        status: TaskStatus::Done,
        evidence_commit,
    };

    // Legacy completion reads its note; a paired decision takes precedence.
    let legacy = make_completed(Some(legacy_note.clone()), None);
    let legacy_abbreviated = make_completed(
        Some(format!(
            "final recovery (run_id=jrun-rec): covering commit {} is reachable from 'agent-main'",
            &commit[..12]
        )),
        None,
    );
    for (case, row, expected) in [
        ("legacy", &legacy, Some(commit.as_str())),
        ("legacy abbreviated", &legacy_abbreviated, None),
    ] {
        assert_eq!(
            RecordedFinalRecovery::completed_commit(row, std::slice::from_ref(row)),
            expected,
            "{case}"
        );
    }

    let decided = make_decided(at, "jrun-rec", completed(other_commit.clone()));
    let transition = || {
        Some(TaskDecision::RunTransition {
            run_id: "jrun-rec".into(),
            failure: None,
        })
    };
    let disagreeing = make_completed(Some(legacy_note.clone()), transition());
    let unnoted = make_completed(None, transition());
    for (case, completed) in [
        ("disagreeing note", &disagreeing),
        ("absent note", &unnoted),
        ("legacy note", &legacy),
    ] {
        let history = [decided.clone(), completed.clone()];
        assert_eq!(
            RecordedFinalRecovery::completed_commit(completed, &history),
            Some(other_commit.as_str()),
            "{case}"
        );
    }

    // Nearest decided entry for the same run wins; another run's decision is ignored.
    let earlier_refused = make_decided(
        at - Duration::minutes(5),
        "jrun-rec",
        RecordedFinalRecovery::Refused {
            reason: "earlier".into(),
        },
    );
    let history = [earlier_refused, decided.clone(), unnoted.clone()];
    assert_eq!(
        RecordedFinalRecovery::completed_commit(&unnoted, &history),
        Some(other_commit.as_str())
    );
    let other_run_decided = make_decided(at, "jrun-other", completed(other_commit.clone()));
    assert_eq!(
        RecordedFinalRecovery::completed_commit(&legacy, &[other_run_decided, legacy.clone()]),
        Some(commit.as_str())
    );

    // Paired decision with an abbreviated commit or non-Completed outcome
    // returns None without falling back to the legacy prose.
    for bad_outcome in [
        completed(commit[..12].into()),
        RecordedFinalRecovery::Requeued,
    ] {
        let bad_decided = make_decided(at, "jrun-rec", bad_outcome);
        let history = [bad_decided, disagreeing.clone()];
        assert_eq!(
            RecordedFinalRecovery::completed_commit(&disagreeing, &history),
            None
        );
    }

    // An unrelated decision on the completion entry never reads the prose note.
    let unrelated = make_completed(Some(legacy_note.clone()), Some(other_kind()));
    assert_eq!(
        RecordedFinalRecovery::completed_commit(&unrelated, std::slice::from_ref(&unrelated)),
        None
    );

    // Equidistant same-run decisions tie-break to the later entry in history,
    // both for symmetric offsets around `at` and for identical timestamps.
    let before_tie = make_decided_with_fault(
        at - Duration::seconds(5),
        "jrun-rec",
        completed(other_commit.clone()),
        RecoveryFault::Infrastructure,
    );
    let after_tie = make_decided_with_fault(
        at + Duration::seconds(5),
        "jrun-rec",
        completed(tie_commit.clone()),
        RecoveryFault::Specification,
    );
    let same_at_first = make_decided_with_fault(
        at,
        "jrun-rec",
        completed(other_commit.clone()),
        RecoveryFault::Implementer,
    );
    let same_at_second = make_decided_with_fault(
        at,
        "jrun-rec",
        completed(tie_commit.clone()),
        RecoveryFault::Specification,
    );
    for (case, history, expected) in [
        (
            "symmetric equidistant tie",
            [before_tie.clone(), unnoted.clone(), after_tie.clone()],
            &after_tie,
        ),
        (
            "same-timestamp tie",
            [same_at_first, same_at_second.clone(), unnoted.clone()],
            &same_at_second,
        ),
    ] {
        assert_eq!(
            paired_final_recovery_entry(&unnoted, &history, "jrun-rec"),
            Some(expected),
            "{case} picks the later entry in history"
        );
        assert_eq!(
            RecordedFinalRecovery::completed_commit(&unnoted, &history),
            Some(tie_commit.as_str()),
            "{case}"
        );
    }

    // Non-decided events and other runs are ignored by `paired_final_recovery_entry`,
    // and persisted completion/decision rows serialize with unchanged wire names.
    let wrong_event = TaskHistoryEntry {
        event: "status_changed".into(),
        ..same_at_second.clone()
    };
    assert_eq!(
        paired_final_recovery_entry(&unnoted, &[wrong_event, before_tie.clone()], "jrun-rec"),
        Some(&before_tie)
    );
    let raw_completed = json!({
        "at": "2026-12-23T10:00:00Z",
        "by": "system",
        "event": "final_recovery_completed",
        "note": legacy_note,
        "to_status": "done",
    });
    let (_, _, stored_decision) = typed_beside_legacy(
        &raw_completed,
        TaskDecision::RunTransition {
            run_id: "jrun-rec".into(),
            failure: None,
        },
    );
    assert_eq!(
        stored_decision,
        json!({"kind": "run_transition", "run_id": "jrun-rec"})
    );
}

#[test]
fn run_transition_old_shape_round_trips_unchanged_and_typed_failure_is_optional() {
    // Old-shape fixture: a `run_transition` decision with only `run_id`
    // deserializes with `failure: None`, keeps `transition_run_id` working,
    // and serializes back unchanged without adding a `failure` key.
    let old_shape = json!({
        "at": "2026-12-26T00:00:00Z",
        "by": "system",
        "event": "workflow_run_failed",
        "note": concat!(
            "workflow run failed: job=task_pr_pipeline, run_id=jrun-old-1, ",
            "error_code=STEP_FAILED, error=failed"
        ),
        "to_status": "blocked",
        "decision": {
            "kind": "run_transition",
            "run_id": "jrun-old-1"
        }
    });
    let opened: TaskHistoryEntry = serde_json::from_value(old_shape.clone()).unwrap();
    assert_eq!(
        opened.decision,
        Some(TaskDecision::RunTransition {
            run_id: "jrun-old-1".into(),
            failure: None,
        })
    );
    assert_eq!(opened.transition_run_id(), Some("jrun-old-1"));
    assert_eq!(
        serde_json::to_value(&opened).unwrap(),
        old_shape,
        "old-shape run_transition must serialize back unchanged"
    );

    // New-shape `RunTransition` with `failure` omits absent optional fields
    // on `RunFailureBlock` and keeps `transition_run_id` unchanged.
    let minimal_failure = RunFailureBlock {
        job_id: "task_pr_pipeline".into(),
        error_code: None,
        missing_launcher: None,
    };
    let minimal_decision = TaskDecision::RunTransition {
        run_id: "jrun-new-1".into(),
        failure: Some(minimal_failure.clone()),
    };
    let minimal_json = serde_json::to_value(&minimal_decision).unwrap();
    assert_eq!(
        minimal_json,
        json!({
            "kind": "run_transition",
            "run_id": "jrun-new-1",
            "failure": {
                "job_id": "task_pr_pipeline"
            }
        })
    );
    assert_eq!(
        serde_json::from_value::<TaskDecision>(minimal_json).unwrap(),
        minimal_decision
    );

    let full_failure = RunFailureBlock {
        job_id: "task_gate_pipeline".into(),
        error_code: Some("STEP_FAILED".into()),
        missing_launcher: Some(MissingLauncher {
            program: "/opt/bin/codex".into(),
            provider: "codex".into(),
        }),
    };
    let full_entry = entry(
        "workflow_run_failed",
        concat!(
            "workflow run failed: job=task_gate_pipeline, run_id=jrun-new-2, ",
            "error_code=STEP_FAILED, error=boom"
        )
        .to_string(),
        Some(TaskDecision::RunTransition {
            run_id: "jrun-new-2".into(),
            failure: Some(full_failure.clone()),
        }),
    );
    assert_eq!(full_entry.transition_run_id(), Some("jrun-new-2"));
    let stored = persisted(&full_entry, "run_transition with full failure");
    assert_eq!(
        stored["decision"],
        json!({
            "kind": "run_transition",
            "run_id": "jrun-new-2",
            "failure": {
                "job_id": "task_gate_pipeline",
                "error_code": "STEP_FAILED",
                "missing_launcher": {
                    "program": "/opt/bin/codex",
                    "provider": "codex"
                }
            }
        })
    );

    // Canonical missing-launcher sentence round-trips byte for byte.
    let sentence = missing_launcher_message("/opt/bin/codex", "codex");
    assert_eq!(
        sentence,
        "provider launcher `/opt/bin/codex` for provider `codex` was not found"
    );
    assert_eq!(
        missing_launcher_in(&format!("prefix: {sentence}; searched: /usr/bin/codex")),
        Some(MissingLauncher {
            program: "/opt/bin/codex".into(),
            provider: "codex".into(),
        })
    );
    assert_eq!(
        missing_launcher_in("provider launcher `` for provider `codex` was not found"),
        None
    );
    assert_eq!(
        missing_launcher_in("provider launcher `a`b` for provider `codex` was not found"),
        None
    );
}

/// A release counts only for a selector a recovery had added before it and no
/// other step took over; a release or takeover that comes later changes that.
#[test]
fn a_recovery_selector_is_outstanding_until_it_is_released_or_taken_over() {
    let widened = |by: &str, step, activity: &str| {
        let note = json_note(&ContextFilesWidening {
            run_id: "jrun-1".into(),
            step,
            activity: activity.into(),
            selectors: vec!["file:a.rs".into()],
        });
        TaskHistoryEntry::new(Utc::now(), by, CONTEXT_FILES_WIDENED_EVENT).with_note(Some(note))
    };
    let added = || {
        widened(
            "system",
            ContextWideningStep::Recovery,
            "step_failure_recovery",
        )
    };
    let taken_over = || widened("system", ContextWideningStep::Implement, "implement");
    let released = |note: &str| {
        TaskHistoryEntry::new(Utc::now(), "system", RECOVERY_CONTEXT_RECONCILED_EVENT)
            .with_note(Some(note.into()))
    };
    let release = || released(r#"{"selectors":["file:a.rs"]}"#);
    let forged = widened(
        "agent:x",
        ContextWideningStep::Recovery,
        "step_failure_recovery",
    );
    for (case, history, expected) in [
        ("added", vec![added()], Some(1)),
        ("released", vec![added(), release()], Some(0)),
        (
            "released before it was added",
            vec![release(), added()],
            Some(1),
        ),
        ("taken over", vec![added(), taken_over()], Some(0)),
        ("never added", vec![taken_over()], Some(0)),
        ("not written by Orbit", vec![forged], Some(0)),
        ("unreadable release", vec![added(), released("{}")], None),
    ] {
        let outstanding = outstanding_recovery_selectors(&history);
        assert_eq!(outstanding.map(|found| found.len()), expected, "{case}");
    }
}

#[test]
fn source_repair_completion_hold_continuity_respects_ordinary_transitions() {
    use orbit_types::workflow::{
        COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField, SOURCE_REPAIR_READMITTED,
        current_completion_hold, pending_source_repair_completion_hold,
        unresolved_source_repair_completion_hold,
    };

    let hold = CompletionHold {
        rule: "canon-security-paths".into(),
        field: CompletionHoldField::Paths,
        pattern: "docs/standards/**".into(),
        matched: "docs/standards/STD-01.md".into(),
        matched_task_id: None,
        run_id: "jrun-pub".into(),
    };
    let status_entry = |event: &str, from: TaskStatus, to: TaskStatus| {
        TaskHistoryEntry::new(Utc::now(), "system", event).with_status_change(Some(from), Some(to))
    };
    let hold_entry = || {
        TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
            .with_note(Some(hold.summary()))
            .with_decision(Some(TaskDecision::CompletionHeld(hold.clone())))
    };

    let base = vec![
        status_entry("pr_promoted", TaskStatus::InProgress, TaskStatus::Review),
        hold_entry(),
    ];
    assert_eq!(
        current_completion_hold(TaskStatus::Review, &base),
        Some(&hold)
    );

    // Managed source_repair readmission exposes the pending gate during in-progress.
    let mut repair = base.clone();
    repair.push(status_entry(
        SOURCE_REPAIR_READMITTED,
        TaskStatus::Review,
        TaskStatus::InProgress,
    ));
    assert_eq!(
        current_completion_hold(TaskStatus::InProgress, &repair),
        Some(&hold)
    );
    assert_eq!(
        pending_source_repair_completion_hold(TaskStatus::InProgress, &repair),
        Some(&hold)
    );

    // Ordinary review -> in-progress does NOT expose or preserve the hold.
    let mut ordinary = base.clone();
    ordinary.push(status_entry(
        "status_changed",
        TaskStatus::Review,
        TaskStatus::InProgress,
    ));
    assert_eq!(
        current_completion_hold(TaskStatus::InProgress, &ordinary),
        None
    );
    assert_eq!(
        unresolved_source_repair_completion_hold(TaskStatus::InProgress, &ordinary),
        None
    );

    // Unheld review -> source_repair_readmitted has no hold.
    let unheld = vec![
        status_entry("pr_promoted", TaskStatus::InProgress, TaskStatus::Review),
        status_entry(
            SOURCE_REPAIR_READMITTED,
            TaskStatus::Review,
            TaskStatus::InProgress,
        ),
    ];
    assert_eq!(
        current_completion_hold(TaskStatus::InProgress, &unheld),
        None
    );

    // Managed repair stop preserves unresolved hold, but explicit release/requeue clears it.
    let mut stopped = repair.clone();
    stopped.push(status_entry(
        "workflow_run_cancelled",
        TaskStatus::InProgress,
        TaskStatus::Blocked,
    ));
    assert_eq!(current_completion_hold(TaskStatus::Blocked, &stopped), None);
    assert_eq!(
        unresolved_source_repair_completion_hold(TaskStatus::Blocked, &stopped),
        Some(&hold)
    );
    let mut requeue = status_entry(
        "operator_requeued",
        TaskStatus::Blocked,
        TaskStatus::Backlog,
    );
    requeue.actor = Some(Box::new(orbit_types::identity::RecordActor::new(
        orbit_types::identity::RecordActorKind::Human,
        "human",
    )));
    stopped.push(requeue);
    assert_eq!(
        unresolved_source_repair_completion_hold(TaskStatus::Backlog, &stopped),
        None
    );

    let released_done = base.clone();
    let mut released = released_done;
    released.push(status_entry(
        "completed",
        TaskStatus::Review,
        TaskStatus::Done,
    ));
    released.push(status_entry(
        "status_changed",
        TaskStatus::Done,
        TaskStatus::Backlog,
    ));
    assert_eq!(
        unresolved_source_repair_completion_hold(TaskStatus::Backlog, &released),
        None
    );

    // Durable pending gate across reviewer publication and reconciliation.
    use orbit_types::workflow::{
        COMPLETION_HOLD_PENDING_EVENT, COMPLETION_HOLD_RECONCILED_EVENT,
        CompletionHoldGateSettlement, CompletionHoldPublicationGate,
        CompletionHoldReconciliationProvenance, active_pending_completion_hold_gate,
        completion_hold_gate_settled, has_pending_completion_hold_gate,
        latest_pending_completion_hold_gate, settled_completion_hold_reconciliation,
    };
    let pending_gate = CompletionHoldPublicationGate {
        run_id: "jrun-repair".into(),
        pr_number: "17".into(),
        from_head_sha: "1111111111111111111111111111111111111111".into(),
        to_head_sha: "2222222222222222222222222222222222222222".into(),
        hold: CompletionHold {
            run_id: "jrun-repair".into(),
            matched: "pending reassessment".into(),
            ..hold.clone()
        },
    };
    let mut pending = vec![
        status_entry("pr_promoted", TaskStatus::InProgress, TaskStatus::Review),
        TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HOLD_PENDING_EVENT).with_decision(
            Some(TaskDecision::CompletionHoldPending(pending_gate.clone())),
        ),
    ];
    assert_eq!(
        current_completion_hold(TaskStatus::Review, &pending),
        Some(&pending_gate.hold)
    );
    assert_eq!(
        active_pending_completion_hold_gate(TaskStatus::Review, &pending),
        Some(&pending_gate)
    );
    assert_eq!(
        latest_pending_completion_hold_gate(TaskStatus::Review, &pending),
        Some(&pending_gate)
    );
    assert!(has_pending_completion_hold_gate(
        &pending,
        "jrun-repair",
        "17",
        &pending_gate.from_head_sha,
        &pending_gate.to_head_sha,
    ));
    assert!(!completion_hold_gate_settled(
        &pending,
        "jrun-repair",
        "17",
        &pending_gate.from_head_sha,
        &pending_gate.to_head_sha,
    ));
    pending.push(
        TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HOLD_RECONCILED_EVENT)
            .with_decision(Some(TaskDecision::CompletionHoldReconciled {
                run_id: "jrun-repair".into(),
                pr_number: "17".into(),
                head_sha: pending_gate.to_head_sha.clone(),
                provenance: CompletionHoldReconciliationProvenance::VerifiedPublication,
                reconciled_by: None,
            })),
    );
    assert_eq!(current_completion_hold(TaskStatus::Review, &pending), None);
    assert_eq!(
        active_pending_completion_hold_gate(TaskStatus::Review, &pending),
        None
    );
    assert_eq!(
        latest_pending_completion_hold_gate(TaskStatus::Review, &pending),
        Some(&pending_gate)
    );
    assert!(completion_hold_gate_settled(
        &pending,
        "jrun-repair",
        "17",
        &pending_gate.from_head_sha,
        &pending_gate.to_head_sha,
    ));
    assert_eq!(
        settled_completion_hold_reconciliation(
            &pending,
            "jrun-repair",
            "17",
            &pending_gate.from_head_sha,
            &pending_gate.to_head_sha,
        ),
        Some(CompletionHoldGateSettlement::Reconciled {
            provenance: CompletionHoldReconciliationProvenance::VerifiedPublication,
            reconciled_by: None,
        })
    );

    // Operator disposition provenance is preserved distinctly from verified publication.
    let mut operator_reconciled = vec![
        status_entry("pr_promoted", TaskStatus::InProgress, TaskStatus::Review),
        TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HOLD_PENDING_EVENT).with_decision(
            Some(TaskDecision::CompletionHoldPending(pending_gate.clone())),
        ),
        TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HOLD_RECONCILED_EVENT)
            .with_decision(Some(TaskDecision::CompletionHoldReconciled {
                run_id: "jrun-repair".into(),
                pr_number: "17".into(),
                head_sha: pending_gate.to_head_sha.clone(),
                provenance:
                    CompletionHoldReconciliationProvenance::ObservedPublicationOperatorDisposition,
                reconciled_by: Some("operator".into()),
            })),
    ];
    assert_eq!(
        settled_completion_hold_reconciliation(
            &operator_reconciled,
            "jrun-repair",
            "17",
            &pending_gate.from_head_sha,
            &pending_gate.to_head_sha,
        ),
        Some(CompletionHoldGateSettlement::Reconciled {
            provenance:
                CompletionHoldReconciliationProvenance::ObservedPublicationOperatorDisposition,
            reconciled_by: Some("operator".into()),
        })
    );
    operator_reconciled.push(status_entry(
        "status_changed",
        TaskStatus::Review,
        TaskStatus::Backlog,
    ));
    assert_eq!(
        settled_completion_hold_reconciliation(
            &operator_reconciled,
            "jrun-repair",
            "17",
            &pending_gate.from_head_sha,
            &pending_gate.to_head_sha,
        ),
        None
    );
}

/// Cumulative pull-request base-update and infrastructure reservations persist
/// typed [`TaskDecision`] variants beside their JSON notes, prefer matching
/// decisions over notes, replay legacy decisionless notes, refuse mismatched
/// or invalid evidence, and survive older-reader `Unknown` round-tripping.
#[test]
fn pr_recovery_reservations_prefer_typed_decisions_and_replay_legacy_notes() {
    let base_request = PrBaseUpdateReservation {
        execution: "run-1".into(),
        repository: "orbit/test".into(),
        pr_number: "42".into(),
        head_sha: "a".repeat(40),
        head_branch: "candidate".into(),
        base_branch: "agent-main".into(),
        base_sha: "b".repeat(40),
        deadline_ms: 12_345,
        evidence: json!({"cause": "absent", "policy": "frozen"}),
    };
    let base_note = serde_json::to_string(&base_request).unwrap();
    let legacy_base: TaskHistoryEntry = serde_json::from_value(json!({
        "at": "2026-12-20T00:00:00Z",
        "by": "system",
        "event": PR_BASE_UPDATE_RESERVED_EVENT,
        "note": base_note,
    }))
    .unwrap();
    assert_eq!(
        pr_base_update_reservations(std::slice::from_ref(&legacy_base)).unwrap(),
        vec![base_request.clone()]
    );
    assert_eq!(
        decide_pr_base_update(std::slice::from_ref(&legacy_base), &base_request),
        PrBaseUpdateAdmission::Observe(Box::new(base_request.clone()))
    );

    let typed_base = entry(
        PR_BASE_UPDATE_RESERVED_EVENT,
        base_note.clone(),
        Some(TaskDecision::PrBaseUpdateReserved(base_request.clone())),
    );
    let persisted_base = persisted(&typed_base, "pr_base_update_reserved");
    assert_eq!(persisted_base["note"], base_note);
    let mut expected_base_decision: Value = serde_json::from_str(&base_note).unwrap();
    expected_base_decision["kind"] = json!("pr_base_update_reserved");
    assert_eq!(persisted_base["decision"], expected_base_decision);

    let disagreeing_base = serde_json::to_string(&PrBaseUpdateReservation {
        head_sha: "c".repeat(40),
        ..base_request.clone()
    })
    .unwrap();
    for note in [
        Some(base_note.as_str()),
        Some(disagreeing_base.as_str()),
        Some("not-json"),
        None,
    ] {
        let row = TaskHistoryEntry::new(Utc::now(), "system", PR_BASE_UPDATE_RESERVED_EVENT)
            .with_note(note.map(str::to_string))
            .with_decision(Some(TaskDecision::PrBaseUpdateReserved(
                base_request.clone(),
            )));
        assert_eq!(
            pr_base_update_reservations(std::slice::from_ref(&row)).unwrap(),
            vec![base_request.clone()],
            "typed decision wins over note {note:?}"
        );
    }

    let invalid_typed_base =
        TaskHistoryEntry::new(Utc::now(), "system", PR_BASE_UPDATE_RESERVED_EVENT)
            .with_note(Some(base_note.clone()))
            .with_decision(Some(TaskDecision::PrBaseUpdateReserved(
                PrBaseUpdateReservation {
                    deadline_ms: 0,
                    ..base_request.clone()
                },
            )));
    assert!(matches!(
        decide_pr_base_update(std::slice::from_ref(&invalid_typed_base), &base_request),
        PrBaseUpdateAdmission::Refused(PrBaseUpdateRefusal::UnreadableHistory(_))
    ));

    let foreign = TaskDecision::RunTransition {
        run_id: "run-1".into(),
        failure: None,
    };
    let unknown: TaskDecision = serde_json::from_value(json!({"kind": "from_the_future"})).unwrap();

    let infra_evidence = |failure: PrInfrastructureFailure| PrInfrastructureEvidence {
        repository: "orbit/test".into(),
        repository_id: 500,
        pr_number: "42".into(),
        head_sha: "a".repeat(40),
        head_branch: "candidate".into(),
        base_branch: "agent-main".into(),
        base_sha: "b".repeat(40),
        required: vec![RequiredGate {
            context: "protected".into(),
            app_id: Some(900),
        }],
        missing: RequiredGate {
            context: "protected".into(),
            app_id: Some(900),
        },
        app_id: 900,
        workflow_id: 600,
        workflow_path: ".github/workflows/ci.yml".into(),
        workflow_source: "jobs: {}".into(),
        workflow_blob: "c".repeat(40),
        failure,
        run_id: 700,
        run_attempt: 1,
        event: "pull_request".into(),
        policy: json!({"effective_rules": []}),
        provider: json!({}),
        run: json!({"id": 700}),
        jobs: json!({"total_count": 1}),
        log: "gh: Service Unavailable (HTTP 503)".into(),
    };
    let infra_cases = [
        PrInfrastructureReservation {
            execution: "run-1".into(),
            evidence: infra_evidence(PrInfrastructureFailure::Prerequisite {
                workflow_job: "protected".into(),
                prerequisite: "state".into(),
                prerequisite_job_id: 1000,
            }),
        },
        PrInfrastructureReservation {
            execution: "run-2".into(),
            evidence: infra_evidence(PrInfrastructureFailure::WorkflowRun {
                failed_workflow_run: PrFailedWorkflowRun {
                    candidate_owned: false,
                    provider_message: Some("workflow file issue".into()),
                },
            }),
        },
    ];

    for mismatched in [
        foreign.clone(),
        unknown.clone(),
        TaskDecision::PrInfrastructureReserved(Box::new(infra_cases[0].clone())),
    ] {
        let row = entry(
            PR_BASE_UPDATE_RESERVED_EVENT,
            base_note.clone(),
            Some(mismatched),
        );
        assert!(pr_base_update_reservations(std::slice::from_ref(&row)).is_err());
        assert!(matches!(
            decide_pr_base_update(std::slice::from_ref(&row), &base_request),
            PrBaseUpdateAdmission::Refused(PrBaseUpdateRefusal::UnreadableHistory(_))
        ));
    }

    let mut unknown_base_json = persisted_base;
    unknown_base_json["decision"]["kind"] = json!("pr_base_update_reserved_unknown");
    let loaded_base: TaskHistoryEntry = serde_json::from_value(unknown_base_json.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(&loaded_base).unwrap(),
        unknown_base_json
    );
    assert!(matches!(
        loaded_base.decision,
        Some(TaskDecision::Unknown(_))
    ));
    let decoded_base_note: PrBaseUpdateReservation =
        serde_json::from_str(loaded_base.note.as_deref().unwrap()).unwrap();
    assert_eq!(decoded_base_note, base_request);

    for reservation in &infra_cases {
        let note = serde_json::to_string(reservation).unwrap();
        let legacy: TaskHistoryEntry = serde_json::from_value(json!({
            "at": "2026-12-20T00:00:00Z",
            "by": "system",
            "event": PR_INFRASTRUCTURE_RESERVED_EVENT,
            "note": note,
        }))
        .unwrap();
        assert_eq!(
            pr_infrastructure_reservations(std::slice::from_ref(&legacy)).unwrap(),
            vec![reservation.clone()]
        );
        assert_eq!(
            decide_pr_infrastructure(
                std::slice::from_ref(&legacy),
                "resumed-run",
                &reservation.evidence
            ),
            PrInfrastructureAdmission::Observe(reservation.clone())
        );

        let typed = entry(
            PR_INFRASTRUCTURE_RESERVED_EVENT,
            note.clone(),
            Some(TaskDecision::PrInfrastructureReserved(Box::new(
                reservation.clone(),
            ))),
        );
        let persisted_infra = persisted(&typed, "pr_infrastructure_reserved");
        assert_eq!(persisted_infra["note"], note);
        let mut expected_infra_decision: Value = serde_json::from_str(&note).unwrap();
        expected_infra_decision["kind"] = json!("pr_infrastructure_reserved");
        assert_eq!(persisted_infra["decision"], expected_infra_decision);

        for beside in [Some(note.as_str()), Some("not-json"), None] {
            let row = TaskHistoryEntry::new(Utc::now(), "system", PR_INFRASTRUCTURE_RESERVED_EVENT)
                .with_note(beside.map(str::to_string))
                .with_decision(Some(TaskDecision::PrInfrastructureReserved(Box::new(
                    reservation.clone(),
                ))));
            assert_eq!(
                pr_infrastructure_reservations(std::slice::from_ref(&row)).unwrap(),
                vec![reservation.clone()],
                "typed decision wins over note {beside:?}"
            );
        }

        let mut unknown_infra_json = persisted_infra;
        unknown_infra_json["decision"]["kind"] = json!("pr_infrastructure_reserved_unknown");
        let loaded_infra: TaskHistoryEntry =
            serde_json::from_value(unknown_infra_json.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(&loaded_infra).unwrap(),
            unknown_infra_json
        );
        assert!(matches!(
            loaded_infra.decision,
            Some(TaskDecision::Unknown(_))
        ));
        let decoded_infra_note: PrInfrastructureReservation =
            serde_json::from_str(loaded_infra.note.as_deref().unwrap()).unwrap();
        assert_eq!(&decoded_infra_note, reservation);
    }

    let infra_note = serde_json::to_string(&infra_cases[0]).unwrap();
    for mismatched in [
        foreign,
        unknown,
        TaskDecision::PrBaseUpdateReserved(base_request),
    ] {
        let row = entry(
            PR_INFRASTRUCTURE_RESERVED_EVENT,
            infra_note.clone(),
            Some(mismatched),
        );
        assert!(pr_infrastructure_reservations(std::slice::from_ref(&row)).is_err());
        assert!(matches!(
            decide_pr_infrastructure(
                std::slice::from_ref(&row),
                "later-run",
                &infra_cases[0].evidence
            ),
            PrInfrastructureAdmission::Refused(_)
        ));
    }
}

/// No-edit auto-fix rerun entries persist `TaskDecision::PrAutoFixNoEditRerun`
/// beside the unchanged JSON note, prefer the typed decision over a differing
/// note, replay legacy decisionless notes, refuse foreign decisions and
/// unreadable legacy notes with `PrLedgerError`, and survive unknown-kind
/// round-tripping.
#[test]
fn pr_auto_fix_no_edit_rerun_prefers_typed_decision_and_replays_legacy_note() {
    let record = PrAutoFixNoEditRerun {
        pr_number: "42".into(),
        head_sha: "a".repeat(40),
        run_id: "jrun-no-edit".into(),
        attempt: 1,
    };
    let note = serde_json::to_string(&record).unwrap();
    let raw = system_row(
        "2026-12-20T00:00:00Z",
        PR_AUTO_FIX_NO_EDIT_RERUN_EVENT,
        &note,
    );
    let stored = read_both(
        &raw,
        TaskDecision::PrAutoFixNoEditRerun(record.clone()),
        &vec![record.clone()],
        |row| pr_auto_fix_no_edit_reruns(std::slice::from_ref(row), "42").unwrap(),
        "pr_auto_fix_no_edit_rerun",
    );
    let mut expected_decision: Value = serde_json::from_str(&note).unwrap();
    expected_decision["kind"] = json!("pr_auto_fix_no_edit_rerun");
    assert_eq!(stored, expected_decision);

    let disagreeing = serde_json::to_string(&PrAutoFixNoEditRerun {
        head_sha: "b".repeat(40),
        ..record.clone()
    })
    .unwrap();
    for beside in [
        Some(note.as_str()),
        Some(disagreeing.as_str()),
        Some("not-json"),
        None,
    ] {
        let row = entry(
            PR_AUTO_FIX_NO_EDIT_RERUN_EVENT,
            beside.map(str::to_string),
            Some(TaskDecision::PrAutoFixNoEditRerun(record.clone())),
        );
        assert_eq!(
            pr_auto_fix_no_edit_reruns(std::slice::from_ref(&row), "42").unwrap(),
            vec![record.clone()],
            "typed decision wins over note {beside:?}"
        );
    }

    let foreign = other_kind();
    let unknown: TaskDecision = serde_json::from_value(json!({"kind": "from_the_future"})).unwrap();
    for decision in [foreign, unknown] {
        let row = entry(
            PR_AUTO_FIX_NO_EDIT_RERUN_EVENT,
            note.clone(),
            Some(decision),
        );
        assert!(matches!(
            pr_auto_fix_no_edit_reruns(std::slice::from_ref(&row), "42"),
            Err(PrLedgerError::MismatchedDecision { ref event, at })
                if event == PR_AUTO_FIX_NO_EDIT_RERUN_EVENT && at == row.at
        ));
    }

    for bad_note in [None, Some("{".to_string()), Some("{}".to_string())] {
        let row = entry(PR_AUTO_FIX_NO_EDIT_RERUN_EVENT, bad_note, None);
        assert!(matches!(
            pr_auto_fix_no_edit_reruns(std::slice::from_ref(&row), "42"),
            Err(PrLedgerError::MissingNote { .. } | PrLedgerError::MalformedNote { .. })
        ));
    }
}

/// Both events that release a held review persist
/// `TaskDecision::HeldReviewEvidence` beside their unchanged note. The
/// decision wins over the note, and a decision the event contradicts, one of
/// another kind or one this build does not know is not read through it.
#[test]
fn held_review_evidence_is_read_from_its_decision_or_a_legacy_note() {
    use HeldReviewEvidenceOutcome::{Findings, Received};

    let received = ReviewGateHistoryNote::evidence_received_text("jrun-held", "queued");
    let findings = ReviewGateHistoryNote::evidence_findings_text("jrun-held", "aaa", 2);
    assert_eq!(
        findings,
        "run=jrun-held; candidate=aaa; owner evidence reported 2 finding(s) on the held \
         candidate; queued to repair it."
    );
    for (event, note, outcome, other, wire) in [
        (
            REVIEW_EVIDENCE_RECEIVED_EVENT,
            received,
            Received,
            Findings,
            "received",
        ),
        (
            REVIEW_EVIDENCE_FINDINGS_EVENT,
            findings,
            Findings,
            Received,
            "findings",
        ),
    ] {
        let record = HeldReviewEvidenceDecision {
            outcome,
            held_run_id: "jrun-held".into(),
        };
        let stored = read_both(
            &system_row("2026-12-20T00:00:00Z", event, &note),
            TaskDecision::HeldReviewEvidence(record.clone()),
            &Some(record.clone()),
            HeldReviewEvidenceDecision::from_entry,
            event,
        );
        assert_eq!(
            stored,
            json!({"kind": "held_review_evidence", "outcome": wire, "held_run_id": "jrun-held"})
        );

        let precedence = Precedence {
            case: event,
            event,
            decision: TaskDecision::HeldReviewEvidence(record.clone()),
            note,
            record,
            read: HeldReviewEvidenceDecision::from_entry,
        };
        precedence.wins_over([Some("run=jrun-other; released"), Some("no run"), None]);
        precedence.refuses([
            TaskDecision::HeldReviewEvidence(HeldReviewEvidenceDecision {
                outcome: other,
                held_run_id: "jrun-held".into(),
            }),
            other_kind(),
            serde_json::from_value(json!({"kind": "from_the_future"})).unwrap(),
        ]);
        precedence.refuses_another_event();
        for note in [None, Some("no run".to_string())] {
            assert_eq!(
                HeldReviewEvidenceDecision::from_entry(&entry(event, note, None)),
                None
            );
        }
    }

    // The hold itself names a run too, but releases nothing.
    let awaiting = ReviewGateHistoryNote::awaiting_evidence_text("jrun-held", "aaa", None);
    assert_eq!(
        HeldReviewEvidenceDecision::from_entry(&entry("review_awaiting_evidence", awaiting, None)),
        None
    );
}
