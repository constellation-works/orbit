//! Review-required settlement of a requeued owner publication.
//!
//! The certificate is recorded on the published meaning. A later no-drain
//! hold or release of an unused recovery selector still settles. A
//! substantive change, or a missing, rejected or mismatched certificate,
//! stays in the backlog.

use orbit_core::app::task;
use orbit_engine::RunLifecycle;
use orbit_store::contract::TaskArtifactUpdateParams;
use orbit_types::task::{ArtifactWriter, TaskArtifact, TaskStatus};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::{
    REVIEW_CONTRACT_VERSION, REVIEW_GATE_ARTIFACT, ReviewAttempt, ReviewAttemptState, ReviewBudget,
    ReviewCertificate, ReviewConsumption, ReviewLedger, ReviewVerdict, ReviewerIdentity,
};
use serde_json::json;

use super::Fixture;

/// A previously certified publication settles through its matching merge when
/// only a no-drain hold or an unused recovery selector changed, and refuses
/// every other case.
pub(super) fn a_certified_requeued_publication_keeps_review_across_a_hold_or_released_selector() {
    for case in [
        "hold",
        "released",
        "both",
        "tag",
        "description",
        "missing",
        "rejected",
        "mismatched",
    ] {
        let released = matches!(case, "released" | "both");
        let mut f = super::requeued_publisher_after(|f| {
            if released {
                super::record_one_pushed_branch(f);
                std::fs::write(f.repo.join("stale.txt"), "not in the candidate\n").unwrap();
                orbit_core::test_support::EngineHost::new(&f.runtime)
                    .widen_task_context_files(
                        &f.task,
                        &f.source.run_id,
                        orbit_types::task::ContextWideningStep::Recovery,
                        "step_failure_recovery",
                        &["stale.txt".into()],
                    )
                    .unwrap();
            }
        });
        if case != "missing" {
            record_certificate(&f, |cert, _| match case {
                "rejected" => cert.verdict = ReviewVerdict::Reject,
                "mismatched" => {
                    cert.task_meaning_digest = "not-the-certified-meaning".into();
                }
                _ => {}
            });
        }
        if released {
            super::release_recovery_context(&f);
        }
        match case {
            "hold" | "both" | "description" => super::hold_from_drains(&f),
            "tag" => super::hold_from_drains_with(&f, Some("security")),
            _ => {}
        }
        if case == "description" {
            orbit_core::adapter::tool_execution::run_tool(
                &f.runtime,
                "orbit.task.update",
                json!({"id": f.task, "description": "Deliver something else."}),
            )
            .unwrap();
        }
        f.require_review_before_pr();
        assert!(
            f.runtime.base().operation_policy().review_before_pr.value,
            "{case}: review before the pull request is off"
        );
        let runtime = super::runtime_with_merge(&f, Some(super::external_merge(&f)), None);
        let settled = task::settle_externally_merged_task(&runtime, &f.task);
        match case {
            "hold" | "released" | "both" => {
                let settled = settled.unwrap_or_else(|error| panic!("{case}: {error}"));
                assert_eq!(settled.previous_status, TaskStatus::Backlog, "{case}");
                assert_eq!(
                    task::get_task(runtime.stored(), &f.task).unwrap().status,
                    TaskStatus::Done,
                    "{case}"
                );
            }
            "tag" | "description" => {
                let error = settled.expect_err(case).to_string();
                assert!(
                    error.contains("no delivery pull request recorded"),
                    "{case}: {error}"
                );
                assert_backlog(&runtime, &f, case);
            }
            "missing" | "rejected" | "mismatched" => {
                let error = settled.expect_err(case).to_string();
                assert!(
                    error.contains("the required review does not cover the merged head"),
                    "{case}: {error}"
                );
                assert_backlog(&runtime, &f, case);
            }
            _ => unreachable!("{case}"),
        }
    }
}

fn assert_backlog(runtime: &orbit_core::runtime::Run, f: &Fixture, case: &str) {
    assert_eq!(
        task::get_task(runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Backlog,
        "{case}"
    );
}

/// Write one system review certificate for `f.head`, then apply `change` to
/// the ledger and the artifact together.
fn record_certificate(f: &Fixture, change: impl FnOnce(&mut ReviewCertificate, &mut ReviewLedger)) {
    let task_record = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let ws = f.runtime.base().workspace_id().unwrap();
    let digest = orbit_automation::review::combined_task_meaning_digest(&[(
        f.task.clone(),
        orbit_automation::review::task_meaning_digest(&task_record).unwrap(),
    )])
    .unwrap();
    let base_tree = super::git(&f.repo, &["rev-parse", &format!("{}^{{tree}}", f.base)]);
    let head_tree = super::git(&f.repo, &["rev-parse", &format!("{}^{{tree}}", f.head)]);
    let mut cert = ReviewCertificate {
        schema_version: REVIEW_CONTRACT_VERSION,
        attempt_id: format!("rev-attempt-{}-{}", f.task, f.head),
        lineage_key: format!("{ws}/{}/main/{}", f.task, f.source.run_id),
        task_ids: vec![f.task.clone()],
        task_meaning_digest: digest,
        repository: "owner/repository".to_string(),
        base: SourceRevision {
            commit: f.base.clone(),
            tree: base_tree,
        },
        reviewed_candidate: SourceRevision {
            commit: f.head.clone(),
            tree: head_tree.clone(),
        },
        final_candidate: SourceRevision {
            commit: f.head.clone(),
            tree: head_tree,
        },
        implementation_commits: Vec::new(),
        repair_commits: Vec::new(),
        verdict: ReviewVerdict::Accept,
        assurance: None,
        findings: Vec::new(),
        validation: Vec::new(),
        required_validation_commands: None,
        baseline_commands: Vec::new(),
        validation_complete: true,
        retained_obligations: Vec::new(),
        retired_validation: Vec::new(),
        validation_scope: Vec::new(),
        reviewer: ReviewerIdentity {
            crew: "sol".to_string(),
            provider: "codex".to_string(),
            model: "test".to_string(),
            reasoning_effort: None,
            implementer_model: None,
            same_model_as_implementer: false,
        },
        consumed: ReviewConsumption { seconds: 1 },
        budget: ReviewBudget { minutes: 10 },
        escalation: None,
        selectors_widened: Vec::new(),
        evidence_carried: None,
        baseline_red: Vec::new(),
        host_overrides: Vec::new(),
        known_red: Vec::new(),
        host_evidence: Vec::new(),
        owed_evidence: Vec::new(),
        owner_owed_evidence: Vec::new(),
        host_validation: Vec::new(),
        resumed_hold_attempt: None,
        issued_at: chrono::Utc::now(),
    };
    let mut ledger = ReviewLedger::new(
        &cert.lineage_key,
        cert.task_ids.clone(),
        cert.budget,
        chrono::Utc::now(),
    );
    ledger.attempts.push(ReviewAttempt {
        attempt_id: cert.attempt_id.clone(),
        index: 1,
        run_id: f.source.run_id.clone(),
        task_meaning_digest: cert.task_meaning_digest.clone(),
        candidate: cert.reviewed_candidate.clone(),
        started_at: chrono::Utc::now(),
        state: ReviewAttemptState::Settled {
            verdict: cert.verdict,
        },
        elapsed_seconds: Some(1),
        released_at: None,
        reviewer_seconds: 1,
        reviewer_running: None,
    });
    change(&mut cert, &mut ledger);
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.review()
                .put_ledger(&ws, None, &mut ledger, chrono::Utc::now())?;
            orbit_core::test_support::review_ledger::record_certificate(tx, &ws, &cert)
        })
        .unwrap();
    let artifact =
        TaskArtifact::from_text(REVIEW_GATE_ARTIFACT, serde_json::to_string(&cert).unwrap());
    f.runtime
        .stored()
        .stores()
        .task_artifacts()
        .upsert_task_artifacts(
            &f.task,
            TaskArtifactUpdateParams {
                actor: "system".into(),
                writer: Some(ArtifactWriter::System),
                upsert_artifacts: vec![artifact],
                ..Default::default()
            },
        )
        .unwrap();
}
