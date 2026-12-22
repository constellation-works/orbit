//! The typed records automation reads from task history: each is a
//! [`TaskDecision`] on its event, persisted under the decision's `kind`, and
//! an entry written before typed decisions still yields it from its note
//! alone. A decision of another kind is never read through the note.

use chrono::Utc;
use orbit_types::task::{
    CONTEXT_FILES_WIDENED_EVENT, ContextFilesWidening, ContextWideningStep, HostOs, TaskDecision,
    TaskHistoryEntry,
};
use orbit_types::workflow::{
    AgentBlocker, BaselineRedFailures, CANDIDATE_HELD_EVENT, FLAKY_VALIDATION_EVENT,
    FlakyValidation, HeldCandidate, KNOWN_RED_VALIDATION_EVENT, KnownRedValidation, OwedCriterion,
    POST_DEPLOY_OWED_EVENT, POST_DEPLOY_RECORDED_EVENT, PostDeployOutcome, PostDeployOwed,
    PostDeployResult, TASK_BLOCKED_BY_AGENT_EVENT, TASK_BLOCKED_BY_AGENT_MARKER,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// One record's history shapes, read through its `from_entry`.
struct Shapes<T> {
    event: &'static str,
    kind: &'static str,
    record: T,
    note: String,
    decision: TaskDecision,
    read: fn(&TaskHistoryEntry) -> Option<T>,
}

impl<T: PartialEq + std::fmt::Debug> Shapes<T> {
    fn check(self) {
        let kind = self.kind;
        let typed = entry(self.event, self.note.clone(), Some(self.decision.clone()));
        assert_eq!((self.read)(&typed).as_ref(), Some(&self.record), "{kind}");

        // The persisted shape: the decision under its `kind`, beside the
        // unchanged note, read back whole.
        let stored = serde_json::to_value(&typed).unwrap();
        assert_eq!(stored["decision"]["kind"], kind, "{stored}");
        assert_eq!(stored["note"], Value::String(self.note.clone()), "{kind}");
        let restored: TaskHistoryEntry = serde_json::from_value(stored).unwrap();
        assert_eq!(restored, typed, "{kind}");

        let legacy = entry(self.event, self.note.clone(), None);
        assert_eq!(
            (self.read)(&legacy).as_ref(),
            Some(&self.record),
            "{kind}: an entry written before typed decisions is read from its note"
        );

        let other = entry(
            self.event,
            self.note,
            Some(TaskDecision::DrainApprovalHeld {
                classification: "other".into(),
            }),
        );
        assert_eq!(
            (self.read)(&other),
            None,
            "{kind}: a decision of another kind is not read through the note"
        );
    }
}

fn entry(event: &str, note: String, decision: Option<TaskDecision>) -> TaskHistoryEntry {
    TaskHistoryEntry {
        actor: None,
        at: Utc::now(),
        by: "system".into(),
        event: event.into(),
        note: Some(note),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision,
        surface: None,
        caller: None,
    }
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
    use orbit_types::task::{RecordedScheduleOverride, schedule_overridden};

    let legacy = json!({
        "at": "2026-12-01T00:00:00Z", "by": "operator", "event": "schedule_overridden",
        "note": "scheduled for 2099-01-01T09:00:00.900Z; operator `operator` started it \
                 early with an explicit ship"
    });
    let mut row: TaskHistoryEntry = serde_json::from_value(legacy.clone()).unwrap();
    let original = "2099-01-01T09:00:00.900Z".parse().unwrap();
    let later = original + chrono::Duration::nanoseconds(1);
    let matches = |entry: &TaskHistoryEntry, instant| {
        schedule_overridden(std::slice::from_ref(entry), instant)
    };
    assert!(matches(&row, original));
    assert!(!matches(&row, later));
    assert_eq!(serde_json::to_value(&row).unwrap(), legacy);

    row.decision = Some(TaskDecision::ScheduleOverride(RecordedScheduleOverride {
        not_before: later,
    }));
    let mut stored = serde_json::to_value(&row).unwrap();
    let restored = serde_json::from_value(stored.clone()).unwrap();
    assert!(matches(&restored, later));
    assert!(!matches(&restored, original));
    assert_eq!(
        stored.as_object_mut().unwrap().remove("decision"),
        Some(json!({
            "kind": "schedule_override", "not_before": "2099-01-01T09:00:00.900000001Z"
        }))
    );
    assert_eq!(stored, legacy);
    row.decision = Some(TaskDecision::DrainApprovalHeld {
        classification: "other".into(),
    });
    assert!(!matches(&row, original));
}

fn check_finding_verification_history() {
    use orbit_types::task::{
        FINDING_VERIFICATION_ACTOR, FINDING_VERIFICATION_SCHEMA_VERSION, FINDING_VERIFIED_EVENT,
        FindingEvidence, FindingRejection, FindingVerdict, FindingVerification, RejectionReason,
        TaskComplexity, VerdictConfidence, VerdictSource, VerifierVerdict,
    };

    let verified_at = chrono::DateTime::parse_from_rfc3339("2026-12-17T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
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
    let legacy: TaskHistoryEntry = serde_json::from_value(legacy_json.clone()).unwrap();
    assert_eq!(serde_json::to_value(&legacy).unwrap(), legacy_json);
    assert_eq!(
        FindingVerification::from_entry(&legacy),
        Some(record.clone())
    );
    assert_eq!(
        FindingVerification::latest(std::slice::from_ref(&legacy)),
        Some(record.clone())
    );

    let mut typed = legacy.clone();
    typed.decision = Some(TaskDecision::FindingVerification(record.clone()));
    let mut stored = serde_json::to_value(&typed).unwrap();
    let restored: TaskHistoryEntry = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(restored, typed);
    assert_eq!(
        FindingVerification::from_entry(&restored),
        Some(record.clone())
    );
    assert_eq!(
        FindingVerification::latest(std::slice::from_ref(&restored)),
        Some(record.clone())
    );
    let decision_json = stored
        .as_object_mut()
        .unwrap()
        .remove("decision")
        .expect("typed entry stores decision");
    assert_eq!(decision_json["kind"], "finding_verification");
    assert_eq!(decision_json["verdict"], "REJECTED");
    assert_eq!(decision_json["source"], "task_pilot");
    assert_eq!(
        stored, legacy_json,
        "only the new decision field changes on disk and on the wire"
    );

    // A conflicting note cannot override a typed decision.
    let mut conflicting = record.clone();
    conflicting.verdict = FindingVerdict::Confirmed;
    conflicting.rejection = None;
    let mut typed_with_conflict = typed.clone();
    typed_with_conflict.note = Some(serde_json::to_string(&conflicting).unwrap());
    assert_eq!(
        FindingVerification::from_entry(&typed_with_conflict),
        Some(record.clone())
    );
    assert_eq!(
        FindingVerification::latest(std::slice::from_ref(&typed_with_conflict)),
        Some(record.clone())
    );

    // A foreign writer is ignored and does not shadow an earlier trusted verdict.
    let mut foreign = typed.clone();
    foreign.by = "human:daniel".into();
    assert_eq!(FindingVerification::from_entry(&foreign), None);
    assert_eq!(
        FindingVerification::latest(&[typed.clone(), foreign]),
        Some(record.clone())
    );

    // A different event is ignored even with the trusted actor and typed decision.
    let mut wrong_event = typed.clone();
    wrong_event.event = "status_changed".into();
    assert_eq!(FindingVerification::from_entry(&wrong_event), None);

    // A mismatched decision beside a valid legacy note never recovers from the
    // note and never revives an older trusted verdict.
    let mut mismatched = legacy.clone();
    mismatched.decision = Some(TaskDecision::DrainApprovalHeld {
        classification: "other".into(),
    });
    assert_eq!(FindingVerification::from_entry(&mismatched), None);
    assert_eq!(
        FindingVerification::latest(&[typed.clone(), mismatched]),
        None
    );

    // An unsupported schema version (typed or legacy) never revives an older verdict.
    let mut unsupported_record = record;
    unsupported_record.schema_version = 99;
    let mut unsupported_typed = legacy.clone();
    unsupported_typed.decision = Some(TaskDecision::FindingVerification(
        unsupported_record.clone(),
    ));
    assert_eq!(FindingVerification::from_entry(&unsupported_typed), None);
    assert_eq!(
        FindingVerification::latest(&[typed.clone(), unsupported_typed]),
        None
    );

    let mut unsupported_legacy = legacy;
    unsupported_legacy.note = Some(serde_json::to_string(&unsupported_record).unwrap());
    assert_eq!(FindingVerification::from_entry(&unsupported_legacy), None);
    assert_eq!(
        FindingVerification::latest(&[typed, unsupported_legacy]),
        None
    );
}

fn check_transient_infra_history() {
    use orbit_types::workflow::{
        TRANSIENT_INFRA_BLOCKED_EVENT, TRANSIENT_INFRA_REQUEUED_EVENT, TransientInfraBlock,
        TransientInfraRequeue, TransientInfrastructure,
    };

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
        let mut row: TaskHistoryEntry = serde_json::from_value(raw.clone()).unwrap();
        let read = |row: &TaskHistoryEntry| {
            TransientInfraBlock::from_entry(row)
                .map(TaskDecision::TransientInfraBlock)
                .or_else(|| {
                    TransientInfraRequeue::from_entry(row).map(TaskDecision::TransientInfraRequeue)
                })
        };
        assert_eq!(read(&row).as_ref(), Some(&decision));
        row.decision = Some(decision.clone());
        let mut stored = serde_json::to_value(&row).unwrap();
        assert_eq!(
            serde_json::from_value::<TaskHistoryEntry>(stored.clone()).unwrap(),
            row
        );
        assert_eq!(
            stored.as_object_mut().unwrap().remove("decision").unwrap()["kind"],
            kind
        );
        assert_eq!(stored, raw);
        row.note = Some(note.replace(r#""run""#, r#""other""#));
        assert_eq!(read(&row), Some(decision));
        row.decision = Some(TaskDecision::RunTransition {
            run_id: "other".into(),
        });
        assert_eq!(read(&row), None);
    }
}

#[test]
fn each_history_record_is_read_from_its_decision_or_a_legacy_note() {
    check_schedule_override_history();
    check_finding_verification_history();
    check_transient_infra_history();

    let record = held();
    let note = record.text();
    let decision = TaskDecision::CandidateHeld(record.clone());
    Shapes {
        event: CANDIDATE_HELD_EVENT,
        kind: "candidate_held",
        record,
        note,
        decision,
        read: HeldCandidate::from_entry,
    }
    .check();

    let record = widening();
    let note = serde_json::to_string(&record).unwrap();
    let decision = TaskDecision::ContextFilesWidened(record.clone());
    Shapes {
        event: CONTEXT_FILES_WIDENED_EVENT,
        kind: "context_files_widened",
        record,
        note,
        decision,
        read: ContextFilesWidening::from_entry,
    }
    .check();

    let record = known_red();
    let note = record.text("Required validation fails only with tests the base fails too.");
    let decision = TaskDecision::KnownRedValidation(record.clone());
    Shapes {
        event: KNOWN_RED_VALIDATION_EVENT,
        kind: "known_red_validation",
        record,
        note,
        decision,
        read: KnownRedValidation::from_entry,
    }
    .check();

    let record = flaky();
    let note = record.text();
    let decision = TaskDecision::FlakyValidation(record.clone());
    Shapes {
        event: FLAKY_VALIDATION_EVENT,
        kind: "flaky_validation",
        record,
        note,
        decision,
        read: FlakyValidation::from_entry,
    }
    .check();

    let record = PostDeployOwed {
        run_id: "jrun-post-deploy".into(),
        criteria: vec![OwedCriterion {
            criterion: 2,
            host: "deploy-host".into(),
            command: "measure-p95".into(),
            target: "p95 <= 150 ms".into(),
            candidate_evidence: "local unit check passed".into(),
        }],
    };
    let note = serde_json::to_string(&record).unwrap();
    let decision = TaskDecision::PostDeployOwed(record.clone());
    Shapes {
        event: POST_DEPLOY_OWED_EVENT,
        kind: "post_deploy_owed",
        record,
        note,
        decision,
        read: PostDeployOwed::from_entry,
    }
    .check();

    let record = PostDeployResult {
        criterion: 2,
        outcome: PostDeployOutcome::Met,
        evidence: "p95 was 121 ms on deploy-host".into(),
    };
    let note = serde_json::to_string(&record).unwrap();
    let decision = TaskDecision::PostDeployResult(record.clone());
    Shapes {
        event: POST_DEPLOY_RECORDED_EVENT,
        kind: "post_deploy_result",
        record,
        note,
        decision,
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

    let typed: TaskHistoryEntry = serde_json::from_value(
        serde_json::to_value(entry(
            TASK_BLOCKED_BY_AGENT_EVENT,
            "operator note without a marker".into(),
            Some(decision.clone()),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(typed.decision, Some(decision));
    assert_eq!(
        typed.agent_blocker_kind(),
        Some("missing_acceptance_criteria"),
        "the decision, not the note, names the kind"
    );

    let mut legacy =
        serde_json::to_value(entry(TASK_BLOCKED_BY_AGENT_EVENT, note.clone(), None)).unwrap();
    legacy.as_object_mut().unwrap().remove("decision");
    let legacy: TaskHistoryEntry = serde_json::from_value(legacy).unwrap();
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
    use orbit_types::task::{
        DECISION_ANSWERED_EVENT, DecisionBinding, DecisionGate, DecisionRequest,
        DecisionRequestState, DecisionResolution, decision_requests_from_history,
    };
    let now = chrono::DateTime::parse_from_rfc3339("2026-10-25T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let task: orbit_types::task::Task = serde_json::from_value(json!({
        "id": "ORB-1", "title": "Held task", "description": "Fixture.",
        "context_files": [], "status": "backlog", "priority": "medium",
        "task_type": "chore", "created_at": now, "updated_at": now,
    }))
    .unwrap();
    let request = DecisionRequest::new(
        "ORB-1".into(),
        DecisionGate::PilotAdmission,
        vec![],
        DecisionBinding::PilotOperation {
            operation_id: "held-assessment".into(),
        },
        "task_pilot".into(),
        now,
    );
    let mut history = vec![request.history_entry("task-pilot")];
    assert_eq!(
        decision_requests_from_history(&task, &history, Some("held-assessment"), now)[0].state,
        DecisionRequestState::Open
    );
    assert_eq!(
        decision_requests_from_history(
            &task,
            &history,
            Some("held-assessment"),
            request.expires_at
        )[0]
        .state,
        DecisionRequestState::Expired
    );
    assert_eq!(
        decision_requests_from_history(&task, &history, None, now)[0].state,
        DecisionRequestState::Superseded
    );
    let resolution = DecisionResolution {
        actor: None,
        request_id: request.id.clone(),
        answer_id: "clear".into(),
        answered_by: "human:fixture".into(),
        provenance: None,
        consensus_source: None,
        note: None,
        answered_at: now,
        precedent: None,
        model: None,
        confirmation: None,
        apply: None,
        act_apply: None,
        allowed: None,
    };
    history.push(entry(
        DECISION_ANSWERED_EVENT,
        serde_json::to_string(&resolution).unwrap(),
        None,
    ));
    let answered = decision_requests_from_history(&task, &history, None, request.expires_at);
    assert_eq!(answered[0].state, DecisionRequestState::Answered);
    assert_eq!(answered[0].resolution.as_ref(), Some(&resolution));
}

/// A task-revision approval request stays superseded once an edit, status
/// move or candidate change follows its raise, even if the task is restored.
#[test]
fn a_task_revision_request_stays_superseded_after_the_task_is_restored() {
    use orbit_types::task::{
        DecisionBinding, DecisionGate, DecisionRequest, DecisionRequestState,
        TASK_FIELDS_UPDATED_EVENT, TaskDocumentKind, TaskStatus, decision_requests_from_history,
        task_fields_updated_note,
    };
    let raised_at = chrono::DateTime::parse_from_rfc3339("2026-10-25T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let task: orbit_types::task::Task = serde_json::from_value(json!({
        "id": "ORB-1", "title": "Proposal", "description": "Fixture.",
        "context_files": [], "status": "proposed", "priority": "medium",
        "task_type": "chore", "created_at": raised_at, "updated_at": raised_at,
    }))
    .unwrap();
    let request = DecisionRequest::new(
        "ORB-1".into(),
        DecisionGate::ProposedApproval,
        vec![],
        DecisionBinding::for_task(&task, None),
        "digest".into(),
        raised_at,
    );
    let state = |history: &[TaskHistoryEntry]| {
        decision_requests_from_history(&task, history, None, raised_at)[0].state
    };
    let later = |event: &str,
                 note: Option<String>,
                 decision: Option<TaskDecision>,
                 from: Option<TaskStatus>,
                 to: Option<TaskStatus>| {
        let mut entry = entry(event, String::new(), decision);
        entry.at = raised_at + chrono::Duration::seconds(1);
        entry.note = note;
        entry.from_status = from;
        entry.to_status = to;
        entry
    };
    let raise = request.history_entry("digest");
    assert_eq!(
        state(std::slice::from_ref(&raise)),
        DecisionRequestState::Open
    );

    // Bookkeeping that does not change what the request rendered is harmless,
    // both on typed decisions and on pre-change note-only entries.
    for (case, bookkeeping) in [
        (
            "typed plan-only",
            later(
                TASK_FIELDS_UPDATED_EVENT,
                Some(TaskDocumentKind::updated_note(&[TaskDocumentKind::Plan])),
                Some(TaskDecision::FieldsUpdated {
                    documents: vec![TaskDocumentKind::Plan],
                }),
                None,
                None,
            ),
        ),
        (
            "typed execution_summary-only",
            later(
                TASK_FIELDS_UPDATED_EVENT,
                Some(TaskDocumentKind::updated_note(&[
                    TaskDocumentKind::ExecutionSummary,
                ])),
                Some(TaskDecision::FieldsUpdated {
                    documents: vec![TaskDocumentKind::ExecutionSummary],
                }),
                None,
                None,
            ),
        ),
        (
            "typed envelope-only",
            later(
                TASK_FIELDS_UPDATED_EVENT,
                Some(TaskDocumentKind::updated_note(&[])),
                Some(TaskDecision::FieldsUpdated {
                    documents: Vec::new(),
                }),
                None,
                None,
            ),
        ),
        (
            "legacy plan-only",
            later(
                TASK_FIELDS_UPDATED_EVENT,
                Some(task_fields_updated_note(&["plan"])),
                None,
                None,
                None,
            ),
        ),
        (
            "legacy envelope-only",
            later(
                TASK_FIELDS_UPDATED_EVENT,
                Some(task_fields_updated_note(&[])),
                None,
                None,
                None,
            ),
        ),
    ] {
        assert_eq!(
            state(&[raise.clone(), bookkeeping]),
            DecisionRequestState::Open,
            "{case}"
        );
    }

    // A description or acceptance_criteria edit supersedes it permanently
    // although the task now reads as it did when raised, both typed and legacy.
    for (case, edit) in [
        (
            "typed description",
            later(
                TASK_FIELDS_UPDATED_EVENT,
                Some(TaskDocumentKind::updated_note(&[
                    TaskDocumentKind::Description,
                ])),
                Some(TaskDecision::FieldsUpdated {
                    documents: vec![TaskDocumentKind::Description],
                }),
                None,
                None,
            ),
        ),
        (
            "typed acceptance_criteria without note",
            later(
                TASK_FIELDS_UPDATED_EVENT,
                None,
                Some(TaskDecision::FieldsUpdated {
                    documents: vec![TaskDocumentKind::AcceptanceCriteria],
                }),
                None,
                None,
            ),
        ),
        (
            "legacy description",
            later(
                TASK_FIELDS_UPDATED_EVENT,
                Some(task_fields_updated_note(&["description"])),
                None,
                None,
                None,
            ),
        ),
        (
            "legacy acceptance_criteria",
            later(
                TASK_FIELDS_UPDATED_EVENT,
                Some(task_fields_updated_note(&["acceptance_criteria"])),
                None,
                None,
                None,
            ),
        ),
    ] {
        assert_eq!(
            state(&[raise.clone(), edit]),
            DecisionRequestState::Superseded,
            "{case}"
        );
    }

    // So does leaving the status and coming back.
    let moves = [
        later(
            "status_changed",
            None,
            None,
            Some(TaskStatus::Proposed),
            Some(TaskStatus::Backlog),
        ),
        later(
            "status_changed",
            None,
            None,
            Some(TaskStatus::Backlog),
            Some(TaskStatus::Proposed),
        ),
    ];
    assert_eq!(
        state(&[raise, moves[0].clone(), moves[1].clone()]),
        DecisionRequestState::Superseded
    );
}

/// Pre-change `TaskHistoryEntry` and `TaskEventRowV2` JSON without `surface`
/// or `caller` still deserialize and validate, and human provenance stamps
/// only human-attributed non-auto-drain events.
#[test]
fn legacy_history_and_event_rows_without_surface_or_caller_load_and_omit_unset_fields() {
    use orbit_types::task::{
        TASK_ARTIFACT_SCHEMA_VERSION, TaskEventRowV2, TaskStatus, TaskWriteProvenance,
        TaskWriteSurface,
    };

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
    use orbit_types::task::{
        DECISION_ANSWERED_EVENT, DECISION_APPLIED_EVENT, DecisionApplied, DecisionApplyOutcome,
        DecisionApplyRecord, DecisionApplyState, DecisionBinding, DecisionGate, DecisionRequest,
        DecisionRequestState, DecisionResolution, decision_requests_from_history,
    };
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-28T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let task: orbit_types::task::Task = serde_json::from_value(json!({
        "id": "ORB-1", "title": "Holds a plugin decision", "description": "Fixture.",
        "context_files": [], "status": "backlog", "priority": "medium",
        "task_type": "chore", "created_at": now, "updated_at": now,
    }))
    .unwrap();
    let request = DecisionRequest::new(
        "ORB-1".into(),
        DecisionGate::PluginRequest,
        vec![],
        DecisionBinding::PluginObject {
            plugin: "demo".into(),
            subject: "result-1".into(),
            revision: "r1".into(),
            manifest_digest: "sha256:abc".into(),
        },
        "plugin".into(),
        now,
    );
    let resolution = DecisionResolution {
        actor: None,
        request_id: request.id.clone(),
        answer_id: "accept".into(),
        answered_by: "daniel".into(),
        provenance: Some("dashboard".into()),
        consensus_source: None,
        note: None,
        answered_at: now,
        precedent: None,
        model: None,
        confirmation: None,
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
        act_apply: None,
        allowed: None,
    };
    let answered_history = vec![
        request.history_entry("plugin:demo"),
        entry(
            DECISION_ANSWERED_EVENT,
            serde_json::to_string(&resolution).unwrap(),
            None,
        ),
    ];
    let apply_at = |history: &[TaskHistoryEntry], at| {
        let read = decision_requests_from_history(&task, history, None, at);
        assert_eq!(read[0].state, DecisionRequestState::Answered);
        read[0].apply().cloned().unwrap()
    };
    assert_eq!(
        apply_at(&answered_history, now).state,
        DecisionApplyState::Pending
    );
    assert_eq!(
        apply_at(&answered_history, now + chrono::Duration::seconds(60)).state,
        DecisionApplyState::Pending,
        "within timeout plus the grace"
    );
    assert_eq!(
        apply_at(&answered_history, now + chrono::Duration::seconds(62)).state,
        DecisionApplyState::Unknown
    );

    let outcome = |outcome, code: Option<&str>| {
        entry(
            DECISION_APPLIED_EVENT,
            serde_json::to_string(&DecisionApplied {
                request_id: request.id.clone(),
                outcome,
                code: code.map(str::to_string),
                summary: Some("stale revision".into()),
                finished_at: now,
                acts: Vec::new(),
            })
            .unwrap(),
            None,
        )
    };
    let mut failed = answered_history.clone();
    failed.push(outcome(
        DecisionApplyOutcome::Failed,
        Some("stale_revision"),
    ));
    failed.push(outcome(DecisionApplyOutcome::Applied, None));
    let later = now + chrono::Duration::hours(1);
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
    use orbit_types::task::TaskStatus;
    use orbit_types::workflow::handoff::{
        EXTERNAL_MERGE_SETTLED_EVENT, ExternalMergeSettlementEvidence, LANDING_COMPLETED_EVENT,
    };

    let merge_sha = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";
    let head_sha = "1234567890abcdef1234567890abcdef12345678";
    let verified_head_note = format!(
        "settled from pull request #4938, merged into release-landing at 2026-11-27T00:33:03Z as {merge_sha} outside Orbit; verified accepted candidate plus base merges at head {head_sha}"
    );
    let expected = ExternalMergeSettlementEvidence {
        pr_number: 4938,
        base_branch: "release-landing".into(),
        merge_commit: merge_sha.into(),
    };

    // Typed decision round-trips under its kind tag and is read without depending on note prose.
    let typed = TaskHistoryEntry {
        to_status: Some(TaskStatus::Done),
        ..entry(
            EXTERNAL_MERGE_SETTLED_EVENT,
            verified_head_note.clone(),
            Some(TaskDecision::ExternalMergeSettled(expected.clone())),
        )
    };
    assert_eq!(
        ExternalMergeSettlementEvidence::from_history_entry(&typed),
        Some(expected.clone())
    );
    let stored = serde_json::to_value(&typed).unwrap();
    assert_eq!(stored["decision"]["kind"], "external_merge_settled");
    assert_eq!(stored["decision"]["pr_number"], 4938);
    assert_eq!(stored["decision"]["base_branch"], "release-landing");
    assert_eq!(stored["decision"]["merge_commit"], merge_sha);
    assert_eq!(stored["note"], verified_head_note);
    let restored: TaskHistoryEntry = serde_json::from_value(stored).unwrap();
    assert_eq!(restored, typed);

    let typed_without_note = TaskHistoryEntry {
        actor: None,
        note: None,
        ..typed.clone()
    };
    assert_eq!(
        ExternalMergeSettlementEvidence::from_history_entry(&typed_without_note),
        Some(expected.clone())
    );

    // Malformed or unrelated typed decisions never fall through to a valid legacy note.
    for (case, bad_decision) in [
        (
            "zero pr number",
            TaskDecision::ExternalMergeSettled(ExternalMergeSettlementEvidence {
                pr_number: 0,
                base_branch: "release-landing".into(),
                merge_commit: merge_sha.into(),
            }),
        ),
        (
            "blank branch",
            TaskDecision::ExternalMergeSettled(ExternalMergeSettlementEvidence {
                pr_number: 4938,
                base_branch: " ".into(),
                merge_commit: merge_sha.into(),
            }),
        ),
        (
            "abbreviated sha",
            TaskDecision::ExternalMergeSettled(ExternalMergeSettlementEvidence {
                pr_number: 4938,
                base_branch: "release-landing".into(),
                merge_commit: merge_sha[..12].into(),
            }),
        ),
        (
            "unrelated decision",
            TaskDecision::DrainApprovalHeld {
                classification: "other".into(),
            },
        ),
    ] {
        let malformed = TaskHistoryEntry {
            decision: Some(bad_decision),
            ..typed.clone()
        };
        assert_eq!(
            ExternalMergeSettlementEvidence::from_history_entry(&malformed),
            None,
            "{case}: must not fall through to legacy note"
        );
    }

    // Wrong event or non-Done status grants no evidence even with typed decision or valid note.
    for (case, event, to_status) in [
        ("unrelated event", "status_changed", Some(TaskStatus::Done)),
        (
            "landing completed event",
            LANDING_COMPLETED_EVENT,
            Some(TaskStatus::Done),
        ),
        ("missing to_status", EXTERNAL_MERGE_SETTLED_EVENT, None),
        (
            "non-done to_status",
            EXTERNAL_MERGE_SETTLED_EVENT,
            Some(TaskStatus::Review),
        ),
    ] {
        let wrong_typed = TaskHistoryEntry {
            actor: None,
            event: event.into(),
            to_status,
            ..typed.clone()
        };
        assert_eq!(
            ExternalMergeSettlementEvidence::from_history_entry(&wrong_typed),
            None,
            "{case} (typed)"
        );
        let wrong_legacy = TaskHistoryEntry {
            decision: None,
            ..wrong_typed
        };
        assert_eq!(
            ExternalMergeSettlementEvidence::from_history_entry(&wrong_legacy),
            None,
            "{case} (legacy)"
        );
    }

    // Legacy notes without a decision resolve all historical forms.
    let legacy = |note: String| TaskHistoryEntry {
        to_status: Some(TaskStatus::Done),
        ..entry(EXTERNAL_MERGE_SETTLED_EVENT, note, None)
    };
    for (case, note, want) in [
        (
            "plain outside Orbit",
            format!(
                "settled from pull request #42, merged into agent-main at 2026-11-27T00:33:03Z as {merge_sha} outside Orbit"
            ),
            ExternalMergeSettlementEvidence {
                pr_number: 42,
                base_branch: "agent-main".into(),
                merge_commit: merge_sha.into(),
            },
        ),
        (
            "base-refreshed outside Orbit",
            format!(
                "settled from pull request #42 (verified head {head_sha}; delivered head {head_sha} adds only base merges), merged into agent-main at 2026-11-27T00:33:03Z as {merge_sha} outside Orbit"
            ),
            ExternalMergeSettlementEvidence {
                pr_number: 42,
                base_branch: "agent-main".into(),
                merge_commit: merge_sha.into(),
            },
        ),
        (
            "outside Orbit without timestamp",
            format!(
                "settled from pull request #42, merged into agent-main as {merge_sha} outside Orbit"
            ),
            ExternalMergeSettlementEvidence {
                pr_number: 42,
                base_branch: "agent-main".into(),
                merge_commit: merge_sha.into(),
            },
        ),
        (
            "owner decision",
            format!(
                "settled from pull request #41, merged into main as {merge_sha} by owner decision"
            ),
            ExternalMergeSettlementEvidence {
                pr_number: 41,
                base_branch: "main".into(),
                merge_commit: merge_sha.into(),
            },
        ),
        ("verified-head suffix", verified_head_note, expected),
    ] {
        assert_eq!(
            ExternalMergeSettlementEvidence::from_history_entry(&legacy(note)),
            Some(want),
            "{case}"
        );
    }

    // Abbreviated SHAs and malformed suffixes grant no evidence.
    let short_sha = &merge_sha[..12];
    for (case, bad_note) in [
        (
            "abbreviated outside Orbit",
            format!(
                "settled from pull request #42, merged into main at 2026-11-27T00:33:03Z as {short_sha} outside Orbit"
            ),
        ),
        (
            "abbreviated owner decision",
            format!(
                "settled from pull request #41, merged into main as {short_sha} by owner decision"
            ),
        ),
        (
            "abbreviated merge sha with verified-head suffix",
            format!(
                "settled from pull request #42, merged into main at 2026-11-27T00:33:03Z as {short_sha} outside Orbit; verified accepted candidate plus base merges at head {head_sha}"
            ),
        ),
        (
            "abbreviated verified-head sha",
            format!(
                "settled from pull request #42, merged into main at 2026-11-27T00:33:03Z as {merge_sha} outside Orbit; verified accepted candidate plus base merges at head {}",
                &head_sha[..12]
            ),
        ),
        (
            "trailing text after verified-head suffix",
            format!(
                "settled from pull request #42, merged into main at 2026-11-27T00:33:03Z as {merge_sha} outside Orbit; verified accepted candidate plus base merges at head {head_sha} extra"
            ),
        ),
        (
            "unknown suffix after outside Orbit",
            format!(
                "settled from pull request #42, merged into main at 2026-11-27T00:33:03Z as {merge_sha} outside Orbit; unexpected"
            ),
        ),
        (
            "verified-head suffix on owner decision",
            format!(
                "settled from pull request #41, merged into main as {merge_sha} by owner decision; verified accepted candidate plus base merges at head {head_sha}"
            ),
        ),
        (
            "empty timestamp after at",
            format!(
                "settled from pull request #42, merged into main at  as {merge_sha} outside Orbit"
            ),
        ),
        (
            "zero pr number",
            format!(
                "settled from pull request #0, merged into main as {merge_sha} by owner decision"
            ),
        ),
    ] {
        assert_eq!(
            ExternalMergeSettlementEvidence::from_history_entry(&legacy(bad_note)),
            None,
            "{case}"
        );
    }
}

/// `TaskDecision::FieldsUpdated` roundtrips with snake_case `TaskDocumentKind`
/// values (including empty `documents` for envelope-only updates), and
/// `TaskHistoryEntry::updated_documents` prefers the typed decision while
/// falling back to legacy notes only when `decision.is_none()`, ignoring
/// unknown legacy tokens without error.
#[test]
fn fields_updated_decision_roundtrip_and_legacy_fallback() {
    use orbit_types::task::{
        TASK_FIELDS_UPDATED_EVENT, TaskDocumentKind, task_fields_updated_note,
    };

    let all_docs = vec![
        TaskDocumentKind::Description,
        TaskDocumentKind::AcceptanceCriteria,
        TaskDocumentKind::Plan,
        TaskDocumentKind::ExecutionSummary,
    ];
    let expected_note =
        "task fields updated: description, acceptance_criteria, plan, execution_summary";
    assert_eq!(TaskDocumentKind::updated_note(&all_docs), expected_note);
    assert_eq!(TaskDocumentKind::updated_note(&[]), "task fields updated");

    let typed = entry(
        TASK_FIELDS_UPDATED_EVENT,
        expected_note.into(),
        Some(TaskDecision::FieldsUpdated {
            documents: all_docs.clone(),
        }),
    );
    let stored = serde_json::to_value(&typed).unwrap();
    assert_eq!(stored["decision"]["kind"], "fields_updated");
    assert_eq!(
        stored["decision"]["documents"],
        json!([
            "description",
            "acceptance_criteria",
            "plan",
            "execution_summary"
        ])
    );
    assert_eq!(stored["note"], expected_note);
    let restored: TaskHistoryEntry = serde_json::from_value(stored).unwrap();
    assert_eq!(restored, typed);
    assert_eq!(
        restored.updated_documents().as_deref(),
        Some(all_docs.as_slice())
    );

    // Envelope-only typed update carries empty documents and overrides any note text.
    let envelope_only = entry(
        TASK_FIELDS_UPDATED_EVENT,
        "task fields updated: description".into(),
        Some(TaskDecision::FieldsUpdated {
            documents: Vec::new(),
        }),
    );
    let stored_empty = serde_json::to_value(&envelope_only).unwrap();
    assert_eq!(stored_empty["decision"]["kind"], "fields_updated");
    assert_eq!(stored_empty["decision"]["documents"], json!([]));
    assert_eq!(envelope_only.updated_documents().as_deref(), Some(&[][..]));

    // Unrelated decision never falls back to parsing the note.
    let unrelated = entry(
        TASK_FIELDS_UPDATED_EVENT,
        task_fields_updated_note(&["description"]),
        Some(TaskDecision::DrainApprovalHeld {
            classification: "other".into(),
        }),
    );
    assert_eq!(unrelated.updated_documents(), None);

    // Non-updated events return None even with a matching decision or note.
    let wrong_event = entry(
        "status_changed",
        task_fields_updated_note(&["description"]),
        Some(TaskDecision::FieldsUpdated {
            documents: vec![TaskDocumentKind::Description],
        }),
    );
    assert_eq!(wrong_event.updated_documents(), None);

    // Pre-change note-only entries fall back to parsing note and ignore unknown tokens.
    let legacy_known = entry(
        TASK_FIELDS_UPDATED_EVENT,
        task_fields_updated_note(&["description", "acceptance_criteria"]),
        None,
    );
    assert_eq!(
        legacy_known.updated_documents().as_deref(),
        Some(
            &[
                TaskDocumentKind::Description,
                TaskDocumentKind::AcceptanceCriteria,
            ][..]
        )
    );
    let legacy_with_unknown = entry(
        TASK_FIELDS_UPDATED_EVENT,
        "task fields updated: description, future_doc, plan, bogus".into(),
        None,
    );
    assert_eq!(
        legacy_with_unknown.updated_documents().as_deref(),
        Some(&[TaskDocumentKind::Description, TaskDocumentKind::Plan][..])
    );
    let legacy_envelope = entry(
        TASK_FIELDS_UPDATED_EVENT,
        "task fields updated".into(),
        None,
    );
    assert_eq!(
        legacy_envelope.updated_documents().as_deref(),
        Some(&[][..])
    );
    let legacy_no_note = TaskHistoryEntry {
        note: None,
        ..legacy_envelope
    };
    assert_eq!(legacy_no_note.updated_documents().as_deref(), Some(&[][..]));
}

/// `ConsensusResolutionSource` serializes with a tagged `kind` discriminator,
/// is omitted when `None`, takes precedence over legacy `provenance` text,
/// and falls back to parsing legacy `provenance` only on pre-change records
/// where `consensus_source` is absent.
#[test]
fn consensus_resolution_source_reads_typed_field_or_legacy_provenance() {
    use orbit_types::task::{
        ConsensusResolutionSource, CouncilPanel, DecisionAnswer, DecisionBinding, DecisionGate,
        DecisionRequest, DecisionRequestState, DecisionResolution, decision_requests_from_history,
    };
    use orbit_types::workflow::{
        CONSENSUS_ELECTION_TAG, CONSENSUS_PEER_ACTOR, ConsensusCallRoute, ConsensusDecision,
        ConsensusElection, ConsensusList, ConsensusReaderRoute, ELECTION_KEPT_PROVENANCE,
    };

    let now = chrono::DateTime::parse_from_rfc3339("2026-12-08T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    // Tagged serde round-trip for every variant.
    for (source, expected) in [
        (
            ConsensusResolutionSource::Seat {
                seat: "alpha".into(),
            },
            json!({"kind": "seat", "seat": "alpha"}),
        ),
        (
            ConsensusResolutionSource::QuorumPanel,
            json!({"kind": "quorum_panel"}),
        ),
        (
            ConsensusResolutionSource::ElectionIncumbentKept,
            json!({"kind": "election_incumbent_kept"}),
        ),
    ] {
        let encoded = serde_json::to_value(&source).unwrap();
        assert_eq!(encoded, expected);
        let decoded: ConsensusResolutionSource = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, source);
    }

    // Non-consensus resolution omits `consensus_source` on serialization.
    let operator = DecisionResolution {
        actor: None,
        request_id: "dr-op".into(),
        answer_id: "approve".into(),
        answered_by: "human:daniel".into(),
        provenance: Some("dashboard".into()),
        consensus_source: None,
        note: None,
        answered_at: now,
        precedent: None,
        model: None,
        confirmation: None,
        apply: None,
        act_apply: None,
        allowed: None,
    };
    let encoded_op = serde_json::to_value(&operator).unwrap();
    assert!(encoded_op.get("consensus_source").is_none());
    assert_eq!(operator.consensus_resolution_source(), None);

    // Pre-change persisted fixtures without `consensus_source` deserialize
    // via `#[serde(default)]` and resolve through legacy `provenance`.
    for (provenance, expected) in [
        (
            Some("seat alpha"),
            Some(ConsensusResolutionSource::Seat {
                seat: "alpha".into(),
            }),
        ),
        (
            Some("quorum panel"),
            Some(ConsensusResolutionSource::QuorumPanel),
        ),
        (
            Some(ELECTION_KEPT_PROVENANCE),
            Some(ConsensusResolutionSource::ElectionIncumbentKept),
        ),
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
        assert_eq!(legacy.consensus_source, None);
        assert_eq!(legacy.consensus_resolution_source(), expected);
    }

    // Typed `consensus_source` takes precedence over `provenance` text.
    let typed_override = DecisionResolution {
        provenance: Some("seat stale".into()),
        consensus_source: Some(ConsensusResolutionSource::QuorumPanel),
        act_apply: None,
        allowed: None,
        ..operator
    };
    assert_eq!(
        typed_override.consensus_resolution_source(),
        Some(ConsensusResolutionSource::QuorumPanel)
    );

    // Derived election incumbent-kept settlement sets both typed `consensus_source`
    // and legacy `provenance`.
    let task: orbit_types::task::Task = serde_json::from_value(json!({
        "id": "ORB-1", "title": "Mandate", "description": "Fixture.",
        "context_files": [], "status": "in-progress", "priority": "medium",
        "task_type": "chore", "created_at": now, "updated_at": now,
    }))
    .unwrap();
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
        now + chrono::Duration::hours(3),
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
    use orbit_types::task::{
        DECISION_ANSWERED_EVENT, DECISION_APPLIED_EVENT, DecisionActApply, DecisionActRow,
        DecisionActState, DecisionApplied, DecisionApplyOutcome, DecisionBinding, DecisionGate,
        DecisionRequest, DecisionResolution, decision_requests_from_history,
    };
    let now = Utc::now();
    let task: orbit_types::task::Task = serde_json::from_value(json!({
        "id": "ORB-1", "title": "Holds an act request", "description": "Fixture.",
        "context_files": [], "status": "backlog", "priority": "medium",
        "task_type": "chore", "created_at": now, "updated_at": now,
    }))
    .unwrap();
    let request = DecisionRequest::new(
        "ORB-1".into(),
        DecisionGate::ActRequest,
        vec![],
        DecisionBinding::BlockEpisode {
            episode: "fixture".into(),
        },
        "agent".into(),
        now,
    );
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
        actor: None,
        request_id: request.id.clone(),
        answer_id: "1".into(),
        answered_by: "human:operator".into(),
        provenance: Some("cli".into()),
        consensus_source: None,
        note: None,
        answered_at: now,
        precedent: None,
        model: None,
        confirmation: None,
        apply: None,
        act_apply: Some(DecisionActApply {
            writer_pid: None,
            rows: pending.clone(),
        }),
        allowed: None,
    };
    let applied = |rows: Vec<DecisionActRow>| {
        entry(
            DECISION_APPLIED_EVENT,
            serde_json::to_string(&DecisionApplied::of_act_rows(request.id.clone(), now, rows))
                .unwrap(),
            None,
        )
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
        let mut history = vec![
            request.history_entry("agent"),
            entry(
                DECISION_ANSWERED_EVENT,
                serde_json::to_string(&resolution).unwrap(),
                None,
            ),
        ];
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
    use orbit_types::task::{TASK_ARTIFACT_SCHEMA_VERSION, TaskEventRowV2, TaskStatus};

    let at = chrono::DateTime::parse_from_rfc3339("2026-12-17T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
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
            let typed = TaskHistoryEntry {
                at,
                from_status: Some(TaskStatus::Blocked),
                to_status: Some(to_status),
                ..entry(event, note.clone(), Some(decision.clone()))
            };
            let legacy = TaskHistoryEntry {
                decision: None,
                ..typed.clone()
            };

            let mut typed_json = serde_json::to_value(&typed).unwrap();
            let legacy_json = serde_json::to_value(&legacy).unwrap();
            assert_eq!(typed_json["decision"], expected_decision, "{event}{suffix}");
            assert_eq!(typed_json["note"], json!(note), "{event}{suffix}");
            let restored: TaskHistoryEntry = serde_json::from_value(typed_json.clone()).unwrap();
            assert_eq!(restored, typed, "{event}{suffix}");

            // Only the new `decision` field differs from the pre-change history shape.
            typed_json.as_object_mut().unwrap().remove("decision");
            assert_eq!(typed_json, legacy_json, "{event}{suffix}");

            // Actual pre-change raw JSON without a `decision` key loads cleanly.
            let old_history_raw = json!({
                "at": "2026-12-17T00:00:00Z",
                "by": "system",
                "event": event,
                "note": note,
                "from_status": "blocked",
                "to_status": to_status,
            });
            let loaded_legacy: TaskHistoryEntry = serde_json::from_value(old_history_raw).unwrap();
            assert_eq!(loaded_legacy, legacy, "{event}{suffix}");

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
            let mut row_json = serde_json::to_value(&event_row).unwrap();
            assert_eq!(row_json["decision"], expected_decision, "{event}{suffix}");
            let restored_row: TaskEventRowV2 = serde_json::from_value(row_json.clone()).unwrap();
            assert_eq!(restored_row, event_row, "{event}{suffix}");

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
    use orbit_types::workflow::{PUBLISHED_OWNER_REQUEUED_EVENT, PreservedPublication};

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
        let raw_legacy = json!({
            "at": "2026-12-19T00:00:00Z",
            "by": "system",
            "event": PUBLISHED_OWNER_REQUEUED_EVENT,
            "note": raw_note,
        });
        let legacy: TaskHistoryEntry = serde_json::from_value(raw_legacy.clone()).unwrap();
        assert_eq!(legacy.decision, None);
        assert_eq!(
            PreservedPublication::from_history_entry(&legacy).unwrap(),
            *expected
        );

        let mut typed = legacy.clone();
        typed.decision = Some(TaskDecision::PreservedPublication(expected.clone()));
        let mut stored = serde_json::to_value(&typed).unwrap();
        let restored: TaskHistoryEntry = serde_json::from_value(stored.clone()).unwrap();
        assert_eq!(restored, typed);
        assert_eq!(
            PreservedPublication::from_history_entry(&restored).unwrap(),
            *expected
        );
        let decision_json = stored
            .as_object_mut()
            .unwrap()
            .remove("decision")
            .expect("typed entry persists decision");
        assert_eq!(decision_json["kind"], "preserved_publication");
        assert_eq!(
            decision_json.get("failure_handoff").is_some(),
            expected.failure_handoff
        );
        assert_eq!(stored, raw_legacy);
    }

    // (2) Matching typed decision wins even when note disagrees or is non-JSON.
    let disagreeing_note = serde_json::to_string(&handoff_record).unwrap();
    for note in [disagreeing_note.as_str(), "not-json-at-all"] {
        let typed = entry(
            PUBLISHED_OWNER_REQUEUED_EVENT,
            note.into(),
            Some(TaskDecision::PreservedPublication(pipeline_record.clone())),
        );
        assert_eq!(
            PreservedPublication::from_history_entry(&typed).unwrap(),
            pipeline_record
        );
    }

    // (3) Mismatched decision beside a valid JSON note is refused.
    let valid_note = serde_json::to_string(&pipeline_record).unwrap();
    let mismatched = entry(
        PUBLISHED_OWNER_REQUEUED_EVENT,
        valid_note.clone(),
        Some(TaskDecision::DrainApprovalHeld {
            classification: "other".into(),
        }),
    );
    assert!(PreservedPublication::from_history_entry(&mismatched).is_err());

    // Wrong event is refused even with a matching decision.
    let wrong_event = entry(
        "other_event",
        valid_note,
        Some(TaskDecision::PreservedPublication(pipeline_record)),
    );
    assert!(PreservedPublication::from_history_entry(&wrong_event).is_err());

    // Unknown fields in legacy note are still rejected by deny_unknown_fields.
    let unknown_field = entry(
        PUBLISHED_OWNER_REQUEUED_EVENT,
        r#"{"schema_version":1,"source_run_id":"jrun-x","task_digest":"d","extra":true}"#.into(),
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
    use orbit_types::workflow::{
        ReviewAdmission, ReviewBudget, ReviewTiming, SOURCE_REPAIR_RECONCILED,
        SOURCE_REPAIR_RESERVED, SourceRepairAdmission, SourceRepairBinding,
        SourceRepairReconciliation, source_repair_authorizations, source_repair_reservations,
    };

    let reserved_at = chrono::DateTime::parse_from_rfc3339("2026-12-19T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let reconciled_at = chrono::DateTime::parse_from_rfc3339("2026-12-19T10:05:00Z")
        .unwrap()
        .with_timezone(&Utc);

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

    let raw_legacy_reserved = json!({
        "at": "2026-12-19T10:00:00Z",
        "by": "system",
        "event": SOURCE_REPAIR_RESERVED,
        "note": legacy_reserved_note,
    });
    let raw_legacy_reconciled = json!({
        "at": "2026-12-19T10:05:00Z",
        "by": "system",
        "event": SOURCE_REPAIR_RECONCILED,
        "note": legacy_reconciled_note,
    });

    let legacy_reserved: TaskHistoryEntry =
        serde_json::from_value(raw_legacy_reserved.clone()).unwrap();
    let legacy_reconciled: TaskHistoryEntry =
        serde_json::from_value(raw_legacy_reconciled.clone()).unwrap();
    assert_eq!(legacy_reserved.decision, None);
    assert_eq!(legacy_reconciled.decision, None);
    assert_eq!(
        source_repair_reservations(std::slice::from_ref(&legacy_reserved)).unwrap(),
        vec![reservation.clone()]
    );
    assert_eq!(
        source_repair_authorizations(&[legacy_reserved.clone(), legacy_reconciled.clone()])
            .unwrap(),
        vec![authorization.clone()]
    );

    // Typed entries persist their decision tag beside the legacy note and
    // round-trip cleanly.
    let mut typed_reserved = legacy_reserved.clone();
    typed_reserved.decision = Some(TaskDecision::SourceRepairReserved(Box::new(
        reservation.clone(),
    )));
    let mut stored_reserved = serde_json::to_value(&typed_reserved).unwrap();
    let restored_reserved: TaskHistoryEntry =
        serde_json::from_value(stored_reserved.clone()).unwrap();
    assert_eq!(restored_reserved, typed_reserved);
    let reserved_decision_json = stored_reserved
        .as_object_mut()
        .unwrap()
        .remove("decision")
        .expect("typed reservation persists decision");
    assert_eq!(reserved_decision_json["kind"], "source_repair_reserved");
    assert_eq!(stored_reserved, raw_legacy_reserved);

    let mut typed_reconciled = legacy_reconciled.clone();
    typed_reconciled.decision = Some(TaskDecision::SourceRepairReconciled(Box::new(
        reconciliation.clone(),
    )));
    let mut stored_reconciled = serde_json::to_value(&typed_reconciled).unwrap();
    let restored_reconciled: TaskHistoryEntry =
        serde_json::from_value(stored_reconciled.clone()).unwrap();
    assert_eq!(restored_reconciled, typed_reconciled);
    let reconciled_decision_json = stored_reconciled
        .as_object_mut()
        .unwrap()
        .remove("decision")
        .expect("typed reconciliation persists decision");
    assert_eq!(reconciled_decision_json["kind"], "source_repair_reconciled");
    assert_eq!(stored_reconciled, raw_legacy_reconciled);

    assert_eq!(
        source_repair_reservations(std::slice::from_ref(&restored_reserved)).unwrap(),
        vec![reservation.clone()]
    );
    assert_eq!(
        source_repair_authorizations(&[restored_reserved.clone(), restored_reconciled.clone()])
            .unwrap(),
        vec![authorization.clone()]
    );

    // (2) Matching typed TaskDecision wins even when entry.note disagrees or is non-JSON.
    let mut different_admission = reservation.clone();
    different_admission.diagnosis = "disagreeing note diagnosis".into();
    let disagreeing_reserved_note = serde_json::to_string(&different_admission).unwrap();
    let disagreeing_reconciled_note = serde_json::to_string(&SourceRepairReconciliation {
        reservation: different_admission.clone(),
        authorization: different_admission,
    })
    .unwrap();

    for note in [disagreeing_reserved_note.as_str(), "not-json-at-all"] {
        let reserved = entry(
            SOURCE_REPAIR_RESERVED,
            note.into(),
            Some(TaskDecision::SourceRepairReserved(Box::new(
                reservation.clone(),
            ))),
        );
        assert_eq!(
            source_repair_reservations(std::slice::from_ref(&reserved)).unwrap(),
            vec![reservation.clone()]
        );
        assert_eq!(
            source_repair_authorizations(std::slice::from_ref(&reserved)).unwrap(),
            vec![reservation.clone()]
        );
    }

    for note in [disagreeing_reconciled_note.as_str(), "not-json-at-all"] {
        let reconciled = entry(
            SOURCE_REPAIR_RECONCILED,
            note.into(),
            Some(TaskDecision::SourceRepairReconciled(Box::new(
                reconciliation.clone(),
            ))),
        );
        assert_eq!(
            source_repair_authorizations(&[typed_reserved.clone(), reconciled]).unwrap(),
            vec![authorization.clone()]
        );
    }

    // (3) Mismatched TaskDecision beside a valid JSON note is refused for both events.
    for wrong_decision in [
        TaskDecision::DrainApprovalHeld {
            classification: "other".into(),
        },
        TaskDecision::SourceRepairReconciled(Box::new(reconciliation.clone())),
    ] {
        let mismatched_reserved = entry(
            SOURCE_REPAIR_RESERVED,
            legacy_reserved_note.into(),
            Some(wrong_decision),
        );
        assert!(source_repair_reservations(std::slice::from_ref(&mismatched_reserved)).is_err());
        assert!(source_repair_authorizations(std::slice::from_ref(&mismatched_reserved)).is_err());
    }

    for wrong_decision in [
        TaskDecision::DrainApprovalHeld {
            classification: "other".into(),
        },
        TaskDecision::SourceRepairReserved(Box::new(reservation.clone())),
    ] {
        let mismatched_reconciled = entry(
            SOURCE_REPAIR_RECONCILED,
            legacy_reconciled_note.clone(),
            Some(wrong_decision),
        );
        assert!(
            source_repair_authorizations(&[typed_reserved.clone(), mismatched_reconciled]).is_err()
        );
    }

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
    use orbit_types::task::{
        TASK_ARTIFACT_SCHEMA_VERSION, TaskDocumentKind, TaskEventRowV2, schedule_overridden,
    };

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
        | TaskDecision::CodeScanningAlert(_)
        | TaskDecision::CodeScanningGroup(_)
        | TaskDecision::CiFailureIdentity(_)
        | TaskDecision::TagsChanged(_)
        | TaskDecision::JobStepInvocation(_)
        | TaskDecision::AgentBlocked { .. }
        | TaskDecision::CompletionHeld(_)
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
        | TaskDecision::MergeQuotaRecovery(_) => true,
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
    use orbit_types::workflow::{SOURCE_REPAIR_LINKED, SourceRepairLink};

    let record = SourceRepairLink {
        request_key: "repair-1".into(),
        run_id: "jrun-repair-1".into(),
    };

    // (1) Actual legacy decisionless JSON-note fixture decodes cleanly.
    let raw_note = r#"{"request_key":"repair-1","run_id":"jrun-repair-1"}"#;
    let raw_legacy = json!({
        "at": "2026-12-19T10:01:00Z",
        "by": "system",
        "event": SOURCE_REPAIR_LINKED,
        "note": raw_note,
    });
    let legacy: TaskHistoryEntry = serde_json::from_value(raw_legacy.clone()).unwrap();
    assert_eq!(legacy.decision, None);
    assert_eq!(
        SourceRepairLink::from_history_entry(&legacy).unwrap(),
        record
    );

    // Typed entry persists `kind = "source_repair_linked"` beside the retained
    // JSON note and round-trips cleanly.
    let mut typed = legacy.clone();
    typed.decision = Some(TaskDecision::SourceRepairLinked(record.clone()));
    let mut stored = serde_json::to_value(&typed).unwrap();
    let restored: TaskHistoryEntry = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(restored, typed);
    assert_eq!(
        SourceRepairLink::from_history_entry(&restored).unwrap(),
        record
    );
    let decision_json = stored
        .as_object_mut()
        .unwrap()
        .remove("decision")
        .expect("typed entry persists decision");
    assert_eq!(
        decision_json,
        json!({
            "kind": "source_repair_linked",
            "request_key": "repair-1",
            "run_id": "jrun-repair-1",
        })
    );
    assert_eq!(stored, raw_legacy);

    // (2) Matching typed decision wins even when note disagrees, is non-JSON, or is absent.
    let disagreeing_note = serde_json::to_string(&SourceRepairLink {
        request_key: "other-key".into(),
        run_id: "jrun-other".into(),
    })
    .unwrap();
    for note in [Some(disagreeing_note), Some("not-json-at-all".into()), None] {
        let mut entry = entry(
            SOURCE_REPAIR_LINKED,
            String::new(),
            Some(TaskDecision::SourceRepairLinked(record.clone())),
        );
        entry.note = note;
        assert_eq!(
            SourceRepairLink::from_history_entry(&entry).unwrap(),
            record
        );
    }

    // (3) Mismatched decision beside a valid JSON note is refused.
    for wrong_decision in [
        TaskDecision::DrainApprovalHeld {
            classification: "other".into(),
        },
        TaskDecision::RunTransition {
            run_id: "jrun-repair-1".into(),
        },
    ] {
        let mismatched = entry(SOURCE_REPAIR_LINKED, raw_note.into(), Some(wrong_decision));
        assert!(SourceRepairLink::from_history_entry(&mismatched).is_err());
    }

    // Wrong event is refused even with a matching decision.
    let wrong_event = entry(
        "other_event",
        raw_note.into(),
        Some(TaskDecision::SourceRepairLinked(record)),
    );
    assert!(SourceRepairLink::from_history_entry(&wrong_event).is_err());

    // Unknown fields in legacy note are rejected by deny_unknown_fields.
    let unknown_field = entry(
        SOURCE_REPAIR_LINKED,
        r#"{"request_key":"repair-1","run_id":"jrun-repair-1","extra":true}"#.into(),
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
    use orbit_types::workflow::{MERGE_QUOTA_RECOVERY_EVENT, MergeQuotaRecoveryRecord};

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
    let raw_legacy = json!({
        "at": "2026-12-23T07:10:00Z",
        "by": "system",
        "event": MERGE_QUOTA_RECOVERY_EVENT,
        "note": raw_note,
    });
    let legacy: TaskHistoryEntry = serde_json::from_value(raw_legacy.clone()).unwrap();
    assert_eq!(legacy.decision, None);
    assert_eq!(
        MergeQuotaRecoveryRecord::from_history_entry(&legacy),
        Some(record.clone())
    );

    // The typed entry keeps the legacy note byte for byte and adds the
    // decision under its `kind`.
    assert_eq!(serde_json::to_string(&record).unwrap(), raw_note);
    let mut typed = legacy.clone();
    typed.decision = Some(TaskDecision::MergeQuotaRecovery(record.clone()));
    let mut stored = serde_json::to_value(&typed).unwrap();
    let restored: TaskHistoryEntry = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(restored, typed);
    let decision = stored
        .as_object_mut()
        .unwrap()
        .remove("decision")
        .expect("the typed entry persists its decision");
    let mut expected: Value = serde_json::from_str(raw_note).unwrap();
    expected
        .as_object_mut()
        .unwrap()
        .shift_insert(0, "kind".into(), json!("merge_quota_recovery"));
    assert_eq!(decision, expected);
    assert_eq!(stored, raw_legacy);

    // (2) A matching decision wins over a disagreeing, non-JSON or absent note.
    let disagreeing = serde_json::to_string(&MergeQuotaRecoveryRecord {
        pr_number: "999".into(),
        resumed_run_id: "jrun-other".into(),
        ..record.clone()
    })
    .unwrap();
    for note in [Some(disagreeing), Some("not json".into()), None] {
        let mut entry = entry(
            MERGE_QUOTA_RECOVERY_EVENT,
            String::new(),
            Some(TaskDecision::MergeQuotaRecovery(record.clone())),
        );
        entry.note = note;
        assert_eq!(
            MergeQuotaRecoveryRecord::from_history_entry(&entry),
            Some(record.clone())
        );
    }

    // (3) A decision of another kind beside a valid note yields nothing.
    for other in [
        TaskDecision::DrainApprovalHeld {
            classification: "other".into(),
        },
        TaskDecision::RunTransition {
            run_id: "jrun-resumed".into(),
        },
    ] {
        let mismatched = entry(MERGE_QUOTA_RECOVERY_EVENT, raw_note.into(), Some(other));
        assert_eq!(
            MergeQuotaRecoveryRecord::from_history_entry(&mismatched),
            None
        );
    }

    // Another event yields nothing, even with a matching decision.
    let wrong_event = entry(
        "other_event",
        raw_note.into(),
        Some(TaskDecision::MergeQuotaRecovery(record)),
    );
    assert_eq!(
        MergeQuotaRecoveryRecord::from_history_entry(&wrong_event),
        None
    );
}
