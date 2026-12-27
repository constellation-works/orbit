//! The reviewer's question to the owner has one place in the report. A report
//! is refused at attach when it asks elsewhere, and a question already stored
//! elsewhere in the text still keeps the review from being accepted.

use orbit_core::app::task;
use orbit_core::test_support::EngineHost;
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::TaskArtifact;
use orbit_types::workflow::{
    REVIEW_GATE_ARTIFACT, REVIEW_REPORT_ARTIFACT, ReviewCertificate, ReviewVerdict,
};
use serde_json::{Value, json};

use super::review_continuation::{attach_as_operator, interrupted_report};
use super::review_gate_audit::Fixture;

/// One report as a reviewer of this Orbit attaches it, or as an earlier one
/// stored it, unchecked.
#[derive(Clone, Copy)]
enum Stored {
    Attached,
    Earlier,
}

#[test]
fn a_question_outside_its_place_is_refused_at_attach() {
    if !super::dispatch_admission::isolated(
        "review_owner_question::a_question_outside_its_place_is_refused_at_attach",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    fixture.admit();
    let mut report = interrupted_report(&fixture);
    report["escalation"] = json!("Checks are owed. Owner decision: keep the old flag?");

    let refused = fixture.try_put_report(&report).unwrap_err().to_string();

    assert!(
        refused.contains("Start its own line with `Owner decision:`"),
        "{refused}"
    );
    assert!(
        task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_REPORT_ARTIFACT,
        )
        .unwrap()
        .is_none(),
        "a refused report is not stored"
    );
}

/// The result of the one check the review owes is already on the task, so
/// only the question keeps the review from being accepted. An earlier Orbit
/// could store it mid-sentence.
#[test]
fn a_question_an_earlier_report_stored_mid_sentence_still_holds() {
    if !super::dispatch_admission::isolated(
        "review_owner_question::a_question_an_earlier_report_stored_mid_sentence_still_holds",
    ) {
        return;
    }
    for (text, stored, held) in [
        ("The CodeQL run is owed.", Stored::Attached, false),
        (
            "The CodeQL run is owed. Owner decision: keep the old flag?",
            Stored::Earlier,
            true,
        ),
    ] {
        let mut fixture = Fixture::new();
        fixture.admit();
        let report = owing_report(&fixture, text);
        put(&fixture, stored, &report);
        attach_result(&fixture);

        let settled = fixture.settle();

        let certificate = certificate(&fixture);
        if held {
            let refused = settled.expect_err("the question blocks").to_string();
            assert!(refused.contains("review_gate_blocked"), "{refused}");
            assert_eq!(certificate.verdict, ReviewVerdict::Incomplete);
            let escalation = certificate.escalation.unwrap_or_default();
            assert!(escalation.contains("Owner decision:"), "{escalation}");
        } else {
            settled.expect("the same report without a question passes");
            assert_eq!(certificate.verdict, ReviewVerdict::Accept);
        }
    }
}

/// An incomplete report that owes one CodeQL run and escalates with `text`.
fn owing_report(fixture: &Fixture, text: &str) -> Value {
    let mut report = interrupted_report(fixture);
    report["validation"].as_array_mut().unwrap().push(json!({
        "id": "V2", "command": "external check", "outcome": "not_run", "role": "required",
    }));
    report["external_evidence"] = json!([{
        "kind": "codeql", "name": "External check", "command": "external check",
        "artifact": "evidence/check.json",
    }]);
    report["escalation"] = json!(text);
    report
}

fn put(fixture: &Fixture, stored: Stored, report: &Value) {
    match stored {
        Stored::Attached => fixture.put_report(report),
        // The system writer stands for a report no attach check has seen.
        Stored::Earlier => {
            EngineHost::new(&fixture.runtime)
                .apply_task_automation_update(
                    &fixture.task_id,
                    TaskAutomationUpdate {
                        upsert_artifacts: vec![TaskArtifact {
                            path: REVIEW_REPORT_ARTIFACT.into(),
                            media_type: "application/json".into(),
                            content: report.to_string().into_bytes(),
                            created_by: None,
                        }],
                        ..Default::default()
                    },
                )
                .unwrap();
        }
    }
}

/// Attach a passing result and its log for the candidate under review.
fn attach_result(fixture: &Fixture) {
    let revision = |spec: &str| {
        let output = crate::git_test_support::command()
            .args(["rev-parse", spec])
            .current_dir(&fixture.repo)
            .output()
            .unwrap();
        assert!(output.status.success(), "rev-parse {spec}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    attach_as_operator(fixture, "evidence/check.log.json", &json!({"exit_code": 0}));
    attach_as_operator(
        fixture,
        "evidence/check.json",
        &json!({
            "schema_version": 1, "attempt_id": fixture.input["admission"]["attempt_id"],
            "candidate": {"commit": revision("HEAD"), "tree": revision("HEAD^{tree}")},
            "kind": "codeql", "name": "External check", "command": "external check",
            "outcome": "passed", "log_artifact": "evidence/check.log.json",
        }),
    );
}

fn certificate(fixture: &Fixture) -> ReviewCertificate {
    let artifact = task::get_task_artifact(
        fixture.runtime.stored(),
        &fixture.task_id,
        REVIEW_GATE_ARTIFACT,
    )
    .unwrap()
    .expect("certificate");
    serde_json::from_slice(&artifact.content).unwrap()
}
