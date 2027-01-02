//! An incomplete review that asks an owner question still records its Linux
//! host-sandbox requirements. The owner runs them while the decision is open,
//! and the task returns to the backlog only after both have happened.

use chrono::Utc;
use orbit_core::app::review::REVIEW_EVIDENCE_FULFILMENT_JOB;
use orbit_core::app::task;
use orbit_core::test_support::EngineHost;
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{
    DecisionAction, DecisionBinding, DecisionGate, DecisionOptionInput, DecisionRequest,
    TaskStatus, decision_option_answers,
};
use orbit_types::workflow::{
    EvidenceHostOs, HeldReviewEvidenceOutcome, REVIEW_EVIDENCE_HOLD_ARTIFACT, REVIEW_GATE_ARTIFACT,
    ReviewCertificate, ReviewEvidenceHold, ReviewEvidenceKind, ReviewVerdict,
};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

use super::{
    HOST_EVIDENCE, HOST_TEST, LANE_DEFERRAL, PASSING_PROBE, artifact, configure_job, execute,
    fulfil_once, git, install_substitute_worker,
};
use crate::review_continuation::attach_as_operator;
use crate::review_gate_audit::Fixture;

const OWNER_QUESTION: &str = "Host runs are needed at this tree before a verdict.\n\
    Owner decision: criterion 3 asks that git diff -M show the files as moves. \
    Confirm that -M20% is the intended measure, or amend the criterion.";

/// A broader pass whose deferral the named requirement does not cover, so the
/// report is not evidence-only even before the owner question is considered.
const UNCOVERED: &str =
    "cargo test --locked -p orbit-core -p orbit-cli --test runtime distributed_drain::";

const UNCOVERED_DEFERRAL: &str =
    "DEFERRED: bubblewrap unavailable: not_a_covered_test: nested namespace refused";

fn option(summary: &str, action: DecisionAction) -> DecisionOptionInput {
    DecisionOptionInput {
        summary: summary.into(),
        consequence: format!("{summary} lands."),
        rewrite: None,
        action: Some(action),
    }
}

/// Settle an incomplete report that defers one Linux host test and also asks
/// an owner question, then block the task the way the review-gate failure
/// handoff does. The workspace branch moves past the held commit.
fn blocked_owner_question() -> (Fixture, ReviewEvidenceHold, tempfile::TempDir) {
    let bin = tempfile::TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let mut fixture = Fixture::new_with_config(
        &[],
        &format!(
            "[workflow.validation_env]\npath = [\"{}\"]\n",
            bin.path().display()
        ),
    );
    for (name, script) in [
        (
            "cargo",
            r#"#!/bin/sh
printf '%s\n' "$PWD" >> "${0%/*}/host-invocations"
exec sh "tests/host/$5.sh"
"#,
        ),
        (
            "make",
            r#"#!/bin/sh
printf '%s\n' "$PWD" >> "${0%/*}/host-invocations"
exit 0
"#,
        ),
    ] {
        let command = bin.path().join(name);
        std::fs::write(&command, script).unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    install_substitute_worker(&mut fixture);
    let script = fixture.repo.join("tests/host/probe.sh");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, PASSING_PROBE).unwrap();
    git(&fixture, &["add", "tests"]);
    git(&fixture, &["commit", "-q", "-m", "sandbox probe"]);
    fixture.admit();
    fixture.put_report(&json!({
        "schema_version": 1,
        "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "incomplete",
        "summary": "The sandbox probe deferred, and criterion 3 needs an owner decision.",
        "findings": [],
        "validation": [
            {"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"},
            {"id": "V2", "command": HOST_TEST, "outcome": "passed", "role": "required",
             "deferred": [LANE_DEFERRAL]},
            {"id": "V3", "command": UNCOVERED, "outcome": "passed", "role": "required",
             "deferred": [UNCOVERED_DEFERRAL]},
        ],
        "external_evidence": [{
            "kind": "host_sandbox_test", "name": "Sandbox probe", "command": HOST_TEST,
            "artifact": HOST_EVIDENCE, "os": "linux",
        }],
        "escalation": OWNER_QUESTION,
    }));
    let refused = fixture.settle().unwrap_err().to_string();
    assert!(
        refused.contains("review_gate_blocked"),
        "an owner question blocks rather than awaiting evidence: {refused}"
    );
    let hold: ReviewEvidenceHold = serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_EVIDENCE_HOLD_ARTIFACT,
        )
        .unwrap()
        .expect("the Linux host requirement is recorded")
        .content,
    )
    .unwrap();
    assert_eq!(hold.requirements.len(), 1, "{:?}", hold.requirements);
    assert_eq!(hold.requirements[0].command, HOST_TEST);
    assert_eq!(
        hold.requirements[0].kind,
        ReviewEvidenceKind::HostSandboxTest
    );
    assert_eq!(hold.requirements[0].os, Some(EvidenceHostOs::Linux));
    let certificate: ReviewCertificate =
        serde_json::from_value(artifact(&fixture, REVIEW_GATE_ARTIFACT).expect("certificate"))
            .unwrap();
    assert_eq!(certificate.verdict, ReviewVerdict::Incomplete);
    assert!(
        certificate
            .escalation
            .as_deref()
            .is_some_and(|text| text.contains("Owner decision:")),
        "the owner question stays on the certificate: {:?}",
        certificate.escalation
    );
    assert!(
        task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .iter()
            .all(|entry| entry.event != "review_awaiting_evidence"),
        "the question does not become an evidence hold"
    );
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .status,
        TaskStatus::InProgress
    );
    std::fs::write(fixture.repo.join("candidate.txt"), "later\n").unwrap();
    git(&fixture, &["commit", "-q", "-am", "moved on"]);
    EngineHost::new(&fixture.runtime)
        .apply_task_automation_update(
            &fixture.task_id,
            TaskAutomationUpdate {
                expected_status: Some(TaskStatus::InProgress),
                status: Some(TaskStatus::Blocked),
                status_event: Some("review_gate_escalation".into()),
                status_note: Some("review blocked for an owner decision".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .status,
        TaskStatus::Blocked
    );
    (fixture, hold, bin)
}

fn raise_requeue(fixture: &Fixture) -> DecisionRequest {
    let blocked_at = task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
        .unwrap()
        .iter()
        .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
        .expect("the review blocked the task")
        .at;
    let answers = decision_option_answers(
        &[
            option("Resume the candidate as it is", DecisionAction::Requeue),
            option("Reject the task", DecisionAction::Reject),
        ],
        1,
    )
    .unwrap();
    let request = DecisionRequest::new(
        fixture.task_id.clone(),
        DecisionGate::BlockTriage,
        answers,
        DecisionBinding::BlockEpisode {
            episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        },
        "block_triage".to_string(),
        Utc::now().max(blocked_at),
    );
    EngineHost::new(&fixture.runtime)
        .apply_task_automation_update(
            &fixture.task_id,
            TaskAutomationUpdate {
                append_history: vec![request.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    request
}

fn answer_requeue(fixture: &Fixture, request: &DecisionRequest) {
    task::answer_decision_request_as_human(
        &fixture.runtime,
        &request.id,
        "1",
        None,
        "human:operator".to_string(),
        Some("cli".to_string()),
    )
    .unwrap();
}

fn status(fixture: &Fixture) -> TaskStatus {
    task::get_task(fixture.runtime.stored(), &fixture.task_id)
        .unwrap()
        .status
}

/// Settlement records the Linux host requirement and blocks. While the
/// block-triage decision is open, a Linux owner runs that requirement and
/// the task stays blocked. Answering the decision then resumes it.
#[test]
fn linux_host_requirements_are_recorded_and_fulfilled_while_the_question_is_open() {
    if !crate::dispatch_admission::isolated(concat!(
        "review_evidence_fulfilment::owner_question::",
        "linux_host_requirements_are_recorded_and_fulfilled_while_the_question_is_open",
    )) {
        return;
    }
    let (fixture, hold, _bin) = blocked_owner_question();
    let request = raise_requeue(&fixture);
    configure_job(&fixture, 1, None);
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "linux_host_requirements_are_recorded_and_fulfilled_while_the_question_is_open",
            &probe.detail,
        );
        let deferred = orbit_core::app::review::run_review_evidence_fulfilment_tick(
            &fixture.runtime,
            Utc::now(),
        )
        .unwrap();
        assert!(deferred.dispatched.is_empty(), "{deferred:?}");
        let run = orbit_core::app::run::submit_pipeline_run(
            &fixture.runtime,
            REVIEW_EVIDENCE_FULFILMENT_JOB,
            json!({
                "task_id": fixture.task_id,
                "hold_key": format!("{}:{}", hold.attempt_id, hold.candidate.commit),
            }),
            None,
            Some("system"),
        )
        .unwrap();
        execute(&fixture, &run.run_id);
        let output = orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run.run_id)
            .unwrap()
            .unwrap()
            .pipeline["fulfil"]
            .clone();
        assert_eq!(output["reason"], "sandbox_unavailable", "{output}");
        assert!(artifact(&fixture, HOST_EVIDENCE).is_none());
        assert_eq!(status(&fixture), TaskStatus::Blocked);
        answer_requeue(&fixture, &request);
        assert_eq!(
            status(&fixture),
            TaskStatus::Blocked,
            "an answer without the host evidence leaves the task blocked"
        );
        // An operator's own host run stands in for the one this lane cannot
        // make, so the receipt is still checked here.
        let log = "evidence/operator-host-log.json";
        attach_as_operator(&fixture, log, &json!({"output": "passed"}));
        attach_as_operator(
            &fixture,
            HOST_EVIDENCE,
            &json!({
                "schema_version": 1, "attempt_id": hold.attempt_id, "candidate": hold.candidate,
                "kind": "host_sandbox_test", "name": "Sandbox probe", "command": HOST_TEST,
                "os": "linux", "outcome": "passed", "log_artifact": log,
            }),
        );
        assert_eq!(status(&fixture), TaskStatus::Backlog);
        assert_eq!(super::latest_decision(&fixture), "review_evidence_received");
        super::assert_releases_held_run(&fixture, &hold, HeldReviewEvidenceOutcome::Received);
        return;
    }

    let (_run_id, output) = fulfil_once(&fixture);
    assert_eq!(output["fulfilled"], true, "{output}");
    assert_eq!(output["requeued"], false, "{output}");
    assert!(artifact(&fixture, HOST_EVIDENCE).is_some());
    assert_eq!(
        status(&fixture),
        TaskStatus::Blocked,
        "evidence recorded while the decision is open does not resume the task"
    );
    answer_requeue(&fixture, &request);
    assert_eq!(status(&fixture), TaskStatus::Backlog);
    assert_eq!(super::latest_decision(&fixture), "review_evidence_received");
    super::assert_releases_held_run(&fixture, &hold, HeldReviewEvidenceOutcome::Received);
}

/// Answering the owner question before the host evidence arrives leaves the
/// task blocked. The evidence then resumes it.
#[test]
fn an_answered_question_stays_blocked_until_the_host_evidence_is_recorded() {
    if !crate::dispatch_admission::isolated(concat!(
        "review_evidence_fulfilment::owner_question::",
        "an_answered_question_stays_blocked_until_the_host_evidence_is_recorded",
    )) {
        return;
    }
    let (fixture, hold, _bin) = blocked_owner_question();
    let request = raise_requeue(&fixture);
    answer_requeue(&fixture, &request);
    assert_eq!(
        status(&fixture),
        TaskStatus::Blocked,
        "the decision alone does not resume the task"
    );
    configure_job(&fixture, 1, None);
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "an_answered_question_stays_blocked_until_the_host_evidence_is_recorded",
            &probe.detail,
        );
        let run = orbit_core::app::run::submit_pipeline_run(
            &fixture.runtime,
            REVIEW_EVIDENCE_FULFILMENT_JOB,
            json!({
                "task_id": fixture.task_id,
                "hold_key": format!("{}:{}", hold.attempt_id, hold.candidate.commit),
            }),
            None,
            Some("system"),
        )
        .unwrap();
        execute(&fixture, &run.run_id);
        let output = orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run.run_id)
            .unwrap()
            .unwrap()
            .pipeline["fulfil"]
            .clone();
        assert_eq!(output["reason"], "sandbox_unavailable", "{output}");
        assert_eq!(status(&fixture), TaskStatus::Blocked);
        return;
    }

    let (_run_id, output) = fulfil_once(&fixture);
    assert_eq!(output["fulfilled"], true, "{output}");
    assert_eq!(output["requeued"], true, "{output}");
    assert_eq!(status(&fixture), TaskStatus::Backlog);
    assert_eq!(super::latest_decision(&fixture), "review_evidence_received");
    super::assert_releases_held_run(&fixture, &hold, HeldReviewEvidenceOutcome::Received);
}
