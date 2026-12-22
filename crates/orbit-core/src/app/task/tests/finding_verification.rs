//! The newest verification entry decides: an unparseable or unsupported
//! newest verdict never revives an older one.

use chrono::Utc;
use orbit_types::task::{
    FINDING_VERIFIED_EVENT, FindingVerdict, FindingVerification, TaskDecision, TaskHistoryEntry,
    TaskStatus, TaskType, VerdictConfidence, VerdictSource,
};

use super::task::{enter_isolated_child, test_runtime};
use crate::app::task;
use crate::app::task::TaskAddParams;
use crate::app::task::finding_verification::{
    FINDING_VERIFICATION_ACTOR, FINDING_VERIFICATION_SCHEMA_VERSION, verified_since,
};
use crate::app::task::params::TaskRecordUpdateParams;
use crate::app::task::records::TaskRecords;

fn verdict_record(schema_version: u32, verdict: FindingVerdict) -> FindingVerification {
    FindingVerification {
        schema_version,
        source: VerdictSource::Verification,
        verdict,
        confidence: VerdictConfidence::High,
        verified_sha: "a".repeat(40),
        finding_fingerprint: None,
        base_branch: "main".into(),
        severity: None,
        evidence: Vec::new(),
        reasoning: "The defect is present.".into(),
        reproduction: None,
        rejection: None,
        crews: Vec::new(),
        escalated: false,
        run_id: None,
        verified_at: Utc::now(),
    }
}

fn verdict_note(schema_version: u32) -> String {
    serde_json::to_string(&verdict_record(schema_version, FindingVerdict::Confirmed))
        .expect("serialize verdict note")
}

fn append_verdict_entry(
    runtime: &crate::runtime::Run,
    task_id: &str,
    by: &str,
    note: Option<String>,
    decision: Option<TaskDecision>,
) {
    runtime
        .stored()
        .stores()
        .task_records()
        .update(
            task_id,
            TaskRecordUpdateParams {
                actor: "test".into(),
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at: Utc::now(),
                    by: by.into(),
                    event: FINDING_VERIFIED_EVENT.into(),
                    note,
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision,
                    surface: None,
                    caller: None,
                }],
                ..Default::default()
            },
        )
        .expect("append verdict");
}

fn append_verdict(runtime: &crate::runtime::Run, task_id: &str, note: String) {
    append_verdict_entry(
        runtime,
        task_id,
        FINDING_VERIFICATION_ACTOR,
        Some(note),
        None,
    );
}

#[test]
fn unparseable_or_unsupported_newest_verdict_revives_no_older_verdict() {
    if !enter_isolated_child(
        module_path!(),
        "unparseable_or_unsupported_newest_verdict_revives_no_older_verdict",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "A review finding".into(),
            description: "The review claims a defect.".into(),
            acceptance_criteria: vec!["The defect is gone.".into()],
            tags: vec!["code-review".into()],
            task_type: Some(TaskType::Bug),
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .expect("add task");

    append_verdict(
        &runtime,
        &task.id,
        verdict_note(FINDING_VERIFICATION_SCHEMA_VERSION),
    );
    assert!(
        task::finding_verification(runtime.stored(), &task.id)
            .expect("read verdict")
            .is_some(),
        "the valid verdict is the latest"
    );

    append_verdict(&runtime, &task.id, "not a verdict record".into());
    assert!(
        task::finding_verification(runtime.stored(), &task.id)
            .expect("read verdict")
            .is_none(),
        "an unparseable newest verdict revives no older verdict"
    );

    append_verdict(&runtime, &task.id, verdict_note(99));
    assert!(
        task::finding_verification(runtime.stored(), &task.id)
            .expect("read verdict")
            .is_none(),
        "an unsupported schema version revives no older verdict"
    );

    // Typed v1 verdict wins even when its note disagrees; foreign writers are
    // ignored by both the reader and the concurrent verification guard.
    let typed = verdict_record(
        FINDING_VERIFICATION_SCHEMA_VERSION,
        FindingVerdict::Rejected,
    );
    let boundary_before_typed = task::get_task_history(runtime.stored(), &task.id)
        .expect("history")
        .len();
    append_verdict_entry(
        &runtime,
        &task.id,
        FINDING_VERIFICATION_ACTOR,
        Some(verdict_note(FINDING_VERIFICATION_SCHEMA_VERSION)),
        Some(TaskDecision::FindingVerification(typed.clone())),
    );
    let read = task::finding_verification(runtime.stored(), &task.id)
        .expect("read typed verdict")
        .expect("typed verdict is present");
    assert_eq!(read, typed, "typed decision wins over conflicting note");
    let history_after_typed =
        task::get_task_history(runtime.stored(), &task.id).expect("history after typed");
    assert!(
        verified_since(&history_after_typed, boundary_before_typed),
        "concurrent guard sees typed verdict past boundary"
    );
    assert!(
        !verified_since(&history_after_typed, history_after_typed.len()),
        "concurrent guard ignores verdicts before boundary"
    );

    let boundary_before_foreign = history_after_typed.len();
    let foreign_record = verdict_record(
        FINDING_VERIFICATION_SCHEMA_VERSION,
        FindingVerdict::Confirmed,
    );
    append_verdict_entry(
        &runtime,
        &task.id,
        "human:daniel",
        Some(serde_json::to_string(&foreign_record).expect("serialize foreign")),
        Some(TaskDecision::FindingVerification(foreign_record)),
    );
    assert_eq!(
        task::finding_verification(runtime.stored(), &task.id).expect("read after foreign"),
        Some(typed),
        "foreign writer is ignored and does not shadow the trusted verdict"
    );
    let history_after_foreign =
        task::get_task_history(runtime.stored(), &task.id).expect("history after foreign");
    assert!(
        !verified_since(&history_after_foreign, boundary_before_foreign),
        "concurrent guard ignores foreign writers"
    );

    // A mismatched decision variant beside a valid note never falls back to the
    // note and never revives the older verdict.
    append_verdict_entry(
        &runtime,
        &task.id,
        FINDING_VERIFICATION_ACTOR,
        Some(verdict_note(FINDING_VERIFICATION_SCHEMA_VERSION)),
        Some(TaskDecision::DrainApprovalHeld {
            classification: "other".into(),
        }),
    );
    assert!(
        task::finding_verification(runtime.stored(), &task.id)
            .expect("read after mismatched")
            .is_none(),
        "a mismatched decision revives no older verdict"
    );

    // A typed unsupported schema version never revives an older verdict.
    append_verdict_entry(
        &runtime,
        &task.id,
        FINDING_VERIFICATION_ACTOR,
        Some(verdict_note(FINDING_VERIFICATION_SCHEMA_VERSION)),
        Some(TaskDecision::FindingVerification(verdict_record(
            99,
            FindingVerdict::Confirmed,
        ))),
    );
    assert!(
        task::finding_verification(runtime.stored(), &task.id)
            .expect("read after typed v99")
            .is_none(),
        "a typed unsupported schema version revives no older verdict"
    );
}
