//! [ORB-14192] The evidence fields a reviewer attaches to its report.

use orbit_types::workflow::{
    NegativeControl, ReviewReport, ReviewReportError, ValidationRole, asks_owner_question,
};

/// A drifted `control` label and a single `sources` or `mutation_target`
/// string read as the contract; an unknown control is refused naming its
/// field.
#[test]
fn control_and_sources_tolerate_drift_and_name_an_unknown_kind() {
    let report = ReviewReport::parse(
        br#"{"schema_version":1,"attempt_id":"rvw-1","verdict":"accept","summary":"",
            "validation":[{"command":"cargo test fix","outcome":"fail",
              "role":"Expected-Failure","control":"Pre-Fix","sources":"src/fix.rs",
              "note":"pre-fix reproduction"},
              {"command":"cargo test guard","outcome":"failed","role":"expected_failure",
              "control":"counterfactual","sources":["tests/guard.rs"],
              "mutation_target":"src/guarded.rs","note":"mutated the guarded check"}]}"#,
    )
    .expect("drift that leaves the meaning unambiguous reads");
    let record = &report.validation[0];
    assert_eq!(record.role, ValidationRole::ExpectedFailure);
    assert_eq!(record.control, Some(NegativeControl::PreFix));
    assert_eq!(record.sources, vec!["src/fix.rs".to_string()]);
    assert!(record.mutation_target.is_empty());
    let counterfactual = &report.validation[1];
    assert_eq!(counterfactual.sources, vec!["tests/guard.rs".to_string()]);
    assert_eq!(
        counterfactual.mutation_target,
        vec!["src/guarded.rs".to_string()]
    );

    let error = ReviewReport::parse(
        br#"{"schema_version":1,"attempt_id":"rvw-1","verdict":"accept","summary":"",
            "validation":[{"command":"cargo test","outcome":"failed",
              "role":"expected_failure","control":"flaky","note":"n"}]}"#,
    )
    .expect_err("an unknown control kind is not guessed");
    assert!(
        matches!(
            &error,
            ReviewReportError::Contract { detail } if detail.starts_with("validation[0].control:")
        ),
        "{error}"
    );
}

fn attach(escalation: &str) -> Result<ReviewReport, ReviewReportError> {
    let report = serde_json::json!({
        "schema_version": 1, "attempt_id": "rvw-1", "verdict": "incomplete",
        "summary": "", "escalation": escalation,
    });
    ReviewReport::parse_attachment(report.to_string().as_bytes())
}

/// The question to the owner is admitted where it starts a line, and a
/// mention beside it stays admitted.
#[test]
fn an_owner_question_at_the_start_of_a_line_is_admitted() {
    for escalation in [
        "Owner decision: keep the old flag?",
        "Run the host check.\nOwner decision: keep the old flag?",
        "Run the host check.\r\n  Owner decision: keep the old flag?",
        "Owner decision: the text `owner decision:` in the runbook is stale; change it?",
        "The owner decision is already recorded on the task.",
    ] {
        assert!(attach(escalation).is_ok(), "{escalation:?}");
    }
}

/// Anywhere else it is refused with the place to put it, and a report already
/// stored is still read.
#[test]
fn an_owner_question_outside_its_place_is_refused_at_attach_only() {
    for escalation in [
        "Run the host check. Owner decision: keep the old flag?",
        "The skill page names the prefix `Owner decision:`.",
        "owner decision: keep the old flag?",
        "Run the host check.\nOWNER DECISION: keep the old flag?",
        "- Owner decision: keep the old flag?",
    ] {
        let error = attach(escalation).expect_err(escalation);
        assert!(
            matches!(
                &error,
                ReviewReportError::Contract { detail }
                    if detail.starts_with("escalation:")
                        && detail.contains("Start its own line with `Owner decision:`")
                        && detail.contains("for example `Owner decision: keep the old flag?`")
                        && detail.contains("attach the report again")
            ),
            "{escalation:?}: {error}"
        );
        let stored = serde_json::json!({
            "attempt_id": "rvw-1", "verdict": "incomplete", "escalation": escalation,
        });
        let report = ReviewReport::parse(stored.to_string().as_bytes()).expect(escalation);
        assert_eq!(report.escalation.as_deref(), Some(escalation));
    }
}

/// The host joins a bundle's escalations with `; `, and an earlier Orbit's
/// reviewer wrote the question mid-sentence. Both still ask it.
#[test]
fn a_stored_escalation_asks_the_owner_wherever_the_marker_stands() {
    for escalation in [
        "Owner decision: keep the old flag?",
        "The host check did not run.; Owner decision: keep the old flag?",
        "Run the host check. Owner decision: keep the old flag?",
    ] {
        assert!(asks_owner_question(Some(escalation)), "{escalation:?}");
    }
    assert!(!asks_owner_question(Some("The host check did not run.")));
    assert!(!asks_owner_question(None));
}
