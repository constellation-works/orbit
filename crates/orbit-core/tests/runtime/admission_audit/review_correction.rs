//! [ORB-14616] A report whose only defect is its shape goes back to the
//! reviewer before settlement, and the corrected report settles in the same
//! attempt.

use chrono::Utc;
use orbit_core::app::task::{self, TaskUpdateParams};
use orbit_engine::{ReviewReportCorrectionRequest, RunLifecycle};
use orbit_types::task::TaskArtifact;
use orbit_types::workflow::{
    REVIEW_REPORT_ARTIFACT, ReviewAttemptState, ReviewValidation, ReviewVerdict, ValidationOutcome,
    ValidationRole,
};
use serde_json::{Value, json};

use super::review_support::{
    BEFORE_PR, Gated, counterfactual, gated_fixture, report, review_gate_admit, review_gate_settle,
    review_report_correction, write_report,
};

const GOLDENS: &str = "make goldens";

const LINT: &str = "make ci-lint";

/// `BEFORE_PR` with `make goldens` a baseline command and `make ci-lint` a
/// required one, as the owner captures them at admission.
fn owner_checks() -> String {
    format!(
        "{}baseline_commands = [\"{GOLDENS}\"]\n",
        BEFORE_PR.replace(
            "[workflow]\n",
            &format!("[workflow]\nrequired_validation_commands = [\"{LINT}\"]\n")
        )
    )
}

/// A check the reviewer left unrun, filed under `role`.
fn unrun(command: &str, role: ValidationRole) -> ReviewValidation {
    let mut record = report("attempt", ReviewVerdict::Accept, false)
        .validation
        .remove(0);
    record.id = None;
    record.command = command.to_string();
    record.outcome = ValidationOutcome::NotRun;
    record.role = role;
    record.note = Some("left unrun in this lane".to_string());
    record
}

/// A passing `make ci-lint`, which `owner_checks` requires of every candidate.
fn lint_passed() -> ReviewValidation {
    let mut record = unrun(LINT, ValidationRole::Required);
    record.id = Some("V2".to_string());
    record.outcome = ValidationOutcome::Passed;
    record.note = None;
    record
}

fn correction(gated: &Gated, admission: &Value) -> Option<String> {
    review_report_correction(
        &gated.fixture.runtime,
        &ReviewReportCorrectionRequest {
            run_id: gated.run_id.clone(),
            job_run_id: Some(gated.run_id.clone()),
            lineage_key: admission["lineage_key"].as_str().expect("lineage").into(),
            attempt_id: admission["attempt_id"].as_str().expect("attempt").into(),
            task_ids: gated.bundle.clone(),
            workspace_path: gated.fixture.repo.clone(),
        },
    )
    .expect("judge the report before settlement")
}

/// The old-shape counterfactual names the out-of-scope file it mutated as a
/// source. Before settlement the host returns that typed defect, nothing is
/// settled, and a report that moves the file to `mutation_target` settles
/// `accept` in the same attempt of the same lineage.
fn an_old_shape_counterfactual_is_corrected_and_settles_in_the_same_attempt() {
    let gated = gated_fixture(BEFORE_PR);
    let admission = gated.admit().expect("admit");
    let attempt_id = admission["attempt_id"].as_str().expect("attempt");
    let mut old_shape = report(attempt_id, ReviewVerdict::Accept, false);
    old_shape
        .validation
        .push(counterfactual(&["src.txt", "README.md"], &[]));
    write_report(&gated.fixture.runtime, &gated.task_id, &old_shape);

    let defect = correction(&gated, &admission).expect("a shape defect is returned");
    assert!(
        defect.contains("negative control `make test-guard` names `README.md`")
            && defect.contains("mutation_target"),
        "{defect}"
    );
    let ledger = gated.ledger(&admission);
    assert_eq!(
        ledger.attempts[0].state,
        ReviewAttemptState::Open,
        "asking for a correction settles nothing"
    );
    assert!(ledger.attempts[0].released_at.is_none());

    let mut corrected = report(attempt_id, ReviewVerdict::Accept, false);
    corrected
        .validation
        .push(counterfactual(&["src.txt"], &["README.md"]));
    write_report(&gated.fixture.runtime, &gated.task_id, &corrected);
    assert_eq!(correction(&gated, &admission), None);

    let settled = gated
        .settle(&admission)
        .expect("the corrected report settles");
    assert_eq!(settled["verdict"], "accept");
    assert_eq!(settled["attempt_id"], attempt_id);
    let ledger = gated.ledger(&admission);
    assert_eq!(ledger.attempts.len(), 1, "no second attempt or lineage");
    assert_eq!(
        ledger.attempts[0].state,
        ReviewAttemptState::Settled {
            verdict: ReviewVerdict::Accept
        }
    );
    assert_eq!(gated.certificate().attempt_id, attempt_id);
}

/// [ORB-14632] A mutation target spelled as an absolute path into the review
/// worktree cannot be compared against the repository. It is a shape defect
/// the reviewer corrects to the repository-relative path before settlement.
fn an_absolute_mutation_target_is_returned_for_correction() {
    let gated = gated_fixture(BEFORE_PR);
    let admission = gated.admit().expect("admit");
    let attempt_id = admission["attempt_id"].as_str().expect("attempt");
    let absolute = gated.fixture.repo.join("README.md").display().to_string();
    let mut absolute_target = report(attempt_id, ReviewVerdict::Accept, false);
    absolute_target
        .validation
        .push(counterfactual(&["src.txt"], &[absolute.as_str()]));
    write_report(&gated.fixture.runtime, &gated.task_id, &absolute_target);

    let defect = correction(&gated, &admission).expect("a shape defect is returned");
    assert!(
        defect.contains(&format!("mutation_target `{absolute}`"))
            && defect.contains("not a repository-relative path"),
        "{defect}"
    );

    let mut corrected = report(attempt_id, ReviewVerdict::Accept, false);
    corrected
        .validation
        .push(counterfactual(&["src.txt"], &["README.md"]));
    write_report(&gated.fixture.runtime, &gated.task_id, &corrected);
    assert_eq!(correction(&gated, &admission), None);
}

/// A failed required check is what the reviewer observed, not a shape it can
/// correct: the report goes to settlement as it stands.
fn a_defect_in_what_the_checks_observed_is_left_to_settlement() {
    let gated = gated_fixture(BEFORE_PR);
    let admission = gated.admit().expect("admit");
    let attempt_id = admission["attempt_id"].as_str().expect("attempt");
    let mut failed = report(attempt_id, ReviewVerdict::Accept, false);
    failed.validation[0].outcome = ValidationOutcome::Failed;
    failed
        .validation
        .push(counterfactual(&["src.txt", "README.md"], &[]));
    write_report(&gated.fixture.runtime, &gated.task_id, &failed);

    assert_eq!(correction(&gated, &admission), None);
}

/// [ORB-15083] A skipped command filed as a `not_run` diagnostic is returned
/// to the reviewer once, with the correction its class takes: a baseline
/// command is recorded `excluded`, and the corrected report
/// settles in the same attempt.
fn a_skipped_baseline_command_filed_as_diagnostic_is_returned_and_settles_excluded() {
    let gated = gated_fixture(&owner_checks());
    let admission = gated.admit().expect("admit");
    let attempt_id = admission["attempt_id"].as_str().expect("attempt");
    let mut mislabelled = report(attempt_id, ReviewVerdict::Accept, false);
    mislabelled.validation.push(lint_passed());
    mislabelled
        .validation
        .push(unrun(GOLDENS, ValidationRole::Diagnostic));
    write_report(&gated.fixture.runtime, &gated.task_id, &mislabelled);

    let defect = correction(&gated, &admission).expect("a not_run diagnostic is returned");
    assert!(
        defect.starts_with("validation_contradicted:")
            && defect.contains("`make goldens` was recorded as diagnostic but is not_run")
            && defect.contains("record it `excluded` or omit it"),
        "{defect}"
    );
    assert_eq!(
        gated.ledger(&admission).attempts[0].state,
        ReviewAttemptState::Open,
        "asking for a correction settles nothing"
    );

    let mut corrected = report(attempt_id, ReviewVerdict::Accept, false);
    corrected.validation.push(lint_passed());
    corrected
        .validation
        .push(unrun(GOLDENS, ValidationRole::Excluded));
    write_report(&gated.fixture.runtime, &gated.task_id, &corrected);
    assert_eq!(correction(&gated, &admission), None);
    let settled = gated
        .settle(&admission)
        .expect("the corrected report settles");
    assert_eq!(settled["verdict"], "accept");
    assert_eq!(settled["attempt_id"], attempt_id);
}

/// [ORB-15083] A host-required command cannot be excused by relabelling:
/// the correction says to run it, and a corrected report that records it
/// `excluded` is refused at settlement.
fn a_host_required_command_recorded_excluded_after_correction_is_refused() {
    let gated = gated_fixture(&owner_checks());
    let admission = gated.admit().expect("admit");
    let attempt_id = admission["attempt_id"].as_str().expect("attempt");
    let mut mislabelled = report(attempt_id, ReviewVerdict::Accept, false);
    mislabelled
        .validation
        .push(unrun(LINT, ValidationRole::Diagnostic));
    write_report(&gated.fixture.runtime, &gated.task_id, &mislabelled);

    let defect = correction(&gated, &admission).expect("a not_run diagnostic is returned");
    assert!(
        defect.contains("it is a host-required check, so run it and record it `required`"),
        "{defect}"
    );

    let mut excluded = report(attempt_id, ReviewVerdict::Accept, false);
    excluded
        .validation
        .push(unrun(LINT, ValidationRole::Excluded));
    write_report(&gated.fixture.runtime, &gated.task_id, &excluded);
    assert_eq!(
        correction(&gated, &admission),
        None,
        "the refusal is an observation for settlement, not a second correction"
    );
    let error = gated.settle(&admission).expect_err("excluded is refused");
    assert!(error.to_string().contains("review_gate_blocked"), "{error}");
    let escalation = gated.certificate().escalation.unwrap_or_default();
    assert!(
        escalation.contains("host-required check `make ci-lint` is not established"),
        "{escalation}"
    );
}

/// [ORB-15083] The correction is offered once: a report that still carries
/// the `not_run` diagnostic settles `incomplete` with `validation_contradicted`.
fn a_not_run_diagnostic_that_survives_the_correction_is_refused_at_settlement() {
    let gated = gated_fixture(&owner_checks());
    let admission = gated.admit().expect("admit");
    let attempt_id = admission["attempt_id"].as_str().expect("attempt");
    let mut mislabelled = report(attempt_id, ReviewVerdict::Accept, false);
    mislabelled.validation.push(lint_passed());
    mislabelled
        .validation
        .push(unrun(GOLDENS, ValidationRole::Diagnostic));
    write_report(&gated.fixture.runtime, &gated.task_id, &mislabelled);
    assert!(correction(&gated, &admission).is_some());

    let error = gated.settle(&admission).expect_err("still contradicted");
    assert!(error.to_string().contains("review_gate_blocked"), "{error}");
    let certificate = gated.certificate();
    assert_eq!(certificate.verdict, ReviewVerdict::Incomplete);
    let escalation = certificate.escalation.unwrap_or_default();
    assert!(
        escalation.contains("validation_contradicted: `make goldens` was recorded as diagnostic"),
        "{escalation}"
    );
}

/// A report naming another attempt than the one the gate issued is refused
/// when the reviewer attaches it, with the issued id in the error, so the
/// reviewer corrects it inside its window. The refused write stores nothing,
/// and the corrected report settles the same attempt.
fn a_report_naming_another_attempt_is_refused_at_attach_and_the_correction_settles() {
    let gated = gated_fixture(BEFORE_PR);
    let admission = gated.admit().expect("admit");
    let attempt_id = admission["attempt_id"].as_str().expect("attempt");
    let attach = |attempt: &str| {
        task::force_update_task_with_identity(
            &gated.fixture.runtime,
            &gated.task_id,
            TaskUpdateParams {
                upsert_artifacts: vec![TaskArtifact {
                    path: REVIEW_REPORT_ARTIFACT.to_string(),
                    content: serde_json::to_vec(&report(attempt, ReviewVerdict::Accept, false))
                        .expect("serialize report"),
                    media_type: "application/json".to_string(),
                    created_by: None,
                }],
                ..TaskUpdateParams::default()
            },
            None,
            None,
        )
    };

    let transposed = format!("{attempt_id}x");
    let refused = attach(&transposed)
        .expect_err("a transposed attempt id is refused")
        .to_string();
    assert!(
        refused.contains("report_attempt_mismatch")
            && refused.contains(&format!("names attempt `{transposed}`"))
            && refused.contains(&format!("set `attempt_id` to `{attempt_id}`")),
        "{refused}"
    );
    assert!(
        task::get_task_artifact(
            gated.fixture.runtime.stored(),
            &gated.task_id,
            REVIEW_REPORT_ARTIFACT
        )
        .expect("read artifact")
        .is_none(),
        "a refused report leaves nothing for settlement to void"
    );
    assert_eq!(
        gated.ledger(&admission).attempts[0].state,
        ReviewAttemptState::Open,
        "the attempt stays open for the corrected report"
    );

    attach(attempt_id).expect("the issued attempt id is admitted");
    let settled = gated
        .settle(&admission)
        .expect("the corrected report settles");
    assert_eq!(settled["verdict"], "accept");
    assert_eq!(settled["attempt_id"], attempt_id);
}

/// On an authenticated generic same-job resume whose task stays bound to the
/// original checkpoint owner, `review_report_correction` recognizes the
/// original `job_run_id` and returns the shape defect; an unrelated run or a
/// request omitting the checkpoint owner is refused.
fn a_generic_same_job_resume_retains_the_checkpoint_owner_during_correction() {
    let gated = gated_fixture(BEFORE_PR);
    let owner = gated.run_id.clone();
    let host = orbit_core::test_support::EngineHost::new(&gated.fixture.runtime);
    let input = host
        .get_job_run(&owner)
        .expect("read owner run")
        .and_then(|run| run.input);
    let resumed = RunLifecycle::insert_job_run(
        &host,
        "task_pr_pipeline",
        2,
        Utc::now(),
        input.clone(),
        Some(owner.clone()),
    )
    .expect("insert resumed run")
    .run_id;
    gated.start(&resumed, Utc::now());
    let unrelated =
        RunLifecycle::insert_job_run(&host, "task_pr_pipeline", 1, Utc::now(), input, None)
            .expect("insert unrelated run")
            .run_id;
    gated.start(&unrelated, Utc::now());

    // The task stays bound to `owner`; the resumed run admits and settles with
    // `run_id = resumed` and `job_run_id = owner`.
    let admission = review_gate_admit(
        &gated.fixture.runtime,
        "review_gate_admit",
        &json!({
            "run_id": resumed,
            "job_run_id": owner,
            "completed_task_ids": gated.bundle,
            "workspace_path": gated.fixture.repo,
            "base": "main",
            "base_sync": "local",
            "mode": "pr",
            "skipped_no_diff_expected": false,
            "allowed_crews": [],
        }),
    )
    .expect("admit on resumed run");
    let attempt_id = admission["attempt_id"].as_str().expect("attempt");
    let lineage_key = admission["lineage_key"].as_str().expect("lineage");
    let mut old_shape = report(attempt_id, ReviewVerdict::Accept, false);
    old_shape
        .validation
        .push(counterfactual(&["src.txt", "README.md"], &[]));
    write_report(&gated.fixture.runtime, &gated.task_id, &old_shape);

    let defect = review_report_correction(
        &gated.fixture.runtime,
        &ReviewReportCorrectionRequest {
            run_id: resumed.clone(),
            job_run_id: Some(owner.clone()),
            lineage_key: lineage_key.into(),
            attempt_id: attempt_id.into(),
            task_ids: gated.bundle.clone(),
            workspace_path: gated.fixture.repo.clone(),
        },
    )
    .expect("authenticated resume judges the report")
    .expect("shape defect returned on resumed run");
    assert!(defect.contains("mutation_target"), "{defect}");

    let missing_owner = review_report_correction(
        &gated.fixture.runtime,
        &ReviewReportCorrectionRequest {
            run_id: resumed.clone(),
            job_run_id: None,
            lineage_key: lineage_key.into(),
            attempt_id: attempt_id.into(),
            task_ids: gated.bundle.clone(),
            workspace_path: gated.fixture.repo.clone(),
        },
    )
    .expect_err("without the original checkpoint owner, the resumed run cannot bind the task");
    assert!(
        missing_owner
            .to_string()
            .contains("no longer belongs to run"),
        "{missing_owner}"
    );

    let foreign = review_report_correction(
        &gated.fixture.runtime,
        &ReviewReportCorrectionRequest {
            run_id: unrelated,
            job_run_id: Some(owner.clone()),
            lineage_key: lineage_key.into(),
            attempt_id: attempt_id.into(),
            task_ids: gated.bundle.clone(),
            workspace_path: gated.fixture.repo.clone(),
        },
    )
    .expect_err("an unrelated run cannot borrow the checkpoint owner");
    assert!(
        foreign.to_string().contains("no longer belongs to run"),
        "{foreign}"
    );

    let mut corrected = report(attempt_id, ReviewVerdict::Accept, false);
    corrected
        .validation
        .push(counterfactual(&["src.txt"], &["README.md"]));
    write_report(&gated.fixture.runtime, &gated.task_id, &corrected);
    assert_eq!(
        review_report_correction(
            &gated.fixture.runtime,
            &ReviewReportCorrectionRequest {
                run_id: resumed.clone(),
                job_run_id: Some(owner.clone()),
                lineage_key: lineage_key.into(),
                attempt_id: attempt_id.into(),
                task_ids: gated.bundle.clone(),
                workspace_path: gated.fixture.repo.clone(),
            },
        )
        .expect("corrected report checks cleanly"),
        None
    );

    let settled = review_gate_settle(
        &gated.fixture.runtime,
        "review_gate_settle",
        &json!({
            "run_id": resumed,
            "job_run_id": owner,
            "completed_task_ids": gated.bundle,
            "workspace_path": gated.fixture.repo,
            "base": "main",
            "base_sync": "local",
            "admission": admission,
        }),
    )
    .expect("resumed settlement accepts corrected report");
    assert_eq!(settled["verdict"], "accept");
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    an_old_shape_counterfactual_is_corrected_and_settles_in_the_same_attempt_scenarios,
    an_old_shape_counterfactual_is_corrected_and_settles_in_the_same_attempt,
    a_generic_same_job_resume_retains_the_checkpoint_owner_during_correction,
    an_absolute_mutation_target_is_returned_for_correction,
    a_defect_in_what_the_checks_observed_is_left_to_settlement,
    a_skipped_baseline_command_filed_as_diagnostic_is_returned_and_settles_excluded,
    a_host_required_command_recorded_excluded_after_correction_is_refused,
    a_not_run_diagnostic_that_survives_the_correction_is_refused_at_settlement,
    a_report_naming_another_attempt_is_refused_at_attach_and_the_correction_settles
);
