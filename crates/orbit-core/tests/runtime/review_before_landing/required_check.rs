//! A before-landing review whose only gap is a required hosted CI job still
//! queued on the reviewed head settles on its other records. Landing then
//! waits for that job on the same head, with no second review and no rebase
//! [ORB-34688].

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::runtime::task_pr_forge::{
    ForgePullRequest, LeasePullRequest, PullRequestBlockers, PullRequestMergeOutcome, TaskPrForge,
};
use orbit_engine::RunLifecycle;
use orbit_store::contract::JobRunStepParams;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{
    JobRunState, JobTargetType, REVIEW_CONTRACT_VERSION, REVIEW_GATE_ARTIFACT, ReviewCertificate,
    ValidationRole,
};
use serde_json::json;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::{Fixture, candidate_reviewed, git, published};

const MACOS: &str = "ci (macos-latest)";

const UBUNTU: &str = "ci (ubuntu-latest)";

/// Where a required check stands on the pull request's head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Check {
    Pending,
    Passed,
    Failed,
}

/// The delivered PR: `ci (ubuntu-latest)` passed, and `ci (macos-latest)`
/// stands as the test moves it. It records the head Orbit merges.
struct QueuedCheckForge {
    pull: ForgePullRequest,
    head: String,
    macos: Mutex<Check>,
    merged: AtomicBool,
}

impl QueuedCheckForge {
    fn set(&self, check: Check) {
        *self.macos.lock().unwrap() = check;
    }
}

impl TaskPrForge for QueuedCheckForge {
    fn open_pull_requests(&self, _: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(if self.merged.load(Ordering::Relaxed) {
            Vec::new()
        } else {
            vec![self.pull.clone()]
        })
    }

    fn pull_request_blockers(
        &self,
        _: &Path,
        _: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        let mut blockers = PullRequestBlockers {
            pull: self.pull.clone(),
            head_sha: self.head.clone(),
            conflicting: false,
            failed_required_checks: Vec::new(),
            pending_required_checks: Vec::new(),
            passed_required_checks: vec![UBUNTU.into()],
            unreported_required_checks: Vec::new(),
            requires_status_checks: Some(true),
        };
        match *self.macos.lock().unwrap() {
            Check::Pending => blockers.pending_required_checks.push(MACOS.into()),
            Check::Passed => blockers.passed_required_checks.push(MACOS.into()),
            Check::Failed => blockers.failed_required_checks.push(MACOS.into()),
        }
        Ok(Some(blockers))
    }

    fn lease_pull_request(
        &self,
        _: &Path,
        _: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        Ok(Some(LeasePullRequest {
            number: self.pull.number,
            base_branch: "main".into(),
            merged: self.merged.load(Ordering::Relaxed),
        }))
    }

    fn merge_pull_request(
        &self,
        _: &Path,
        number: u64,
        head: &str,
        _: &orbit_types::workflow::MergeMessage,
    ) -> Result<PullRequestMergeOutcome, OrbitError> {
        assert_eq!(number, self.pull.number);
        assert_eq!(head, self.head, "only the reviewed head merges");
        assert_eq!(*self.macos.lock().unwrap(), Check::Passed);
        assert!(!self.merged.swap(true, Ordering::Relaxed));
        Ok(PullRequestMergeOutcome::Merged {
            merge_commit: self.head.clone(),
        })
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, OrbitError> {
        Ok(self.pull.author.clone())
    }

    fn close_pull_request(&self, _: &Path, _: u64, _: &str) -> Result<(), OrbitError> {
        Ok(())
    }
}

/// A published, admitted before-landing review of PR #42 whose reviewer
/// passed everything it could run and named the queued macOS job, with the
/// forge reporting that job `at_settle`.
fn reviewed_with_queued_macos(at_settle: Check, named: &str) -> (Fixture, Arc<QueuedCheckForge>) {
    let mut fixture = Fixture::before_landing();
    published(&fixture);
    fixture.input["before_landing"] = json!(true);
    fixture.admit();
    let head = git(&fixture.repo, &["rev-parse", "HEAD"]);
    let forge = Arc::new(QueuedCheckForge {
        pull: ForgePullRequest {
            number: 42,
            head_branch: format!("orbit/{}-01234567", fixture.task_id),
            body: format!("Delivers {}.", fixture.task_id),
            author: "orbit-bot".into(),
        },
        head: head.clone(),
        macos: Mutex::new(at_settle),
        merged: AtomicBool::new(false),
    });
    fixture.runtime =
        orbit_core::runtime::with_task_pr_forge(fixture.runtime.clone(), forge.clone());
    fixture.put_report(&json!({
        "schema_version": REVIEW_CONTRACT_VERSION,
        "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "incomplete",
        "summary": "No defects; Linux checks passed. Native macOS CI is still queued.",
        "external_evidence": [{
            "kind": "hosted_ci",
            "name": format!("GitHub Actions {named} for candidate {head}"),
            "command": "make ci",
            "artifact": "validation/macos-make-ci.json",
        }],
        "findings": [],
        "validation": [
            {"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"},
            {"id": "V2", "command": "make ci", "outcome": "passed", "role": "required",
             "note": "Linux"},
            {"id": "V3", "command": "make ci", "outcome": "not_run", "role": "required",
             "note": "This Linux host cannot run native macOS CI; the job is queued."},
        ],
        "escalation": format!("Await the native macOS make ci result for {head}."),
    }));
    (fixture, forge)
}

/// The delivery run, authorised to complete, held when its merge wait ran
/// out with the macOS job still queued.
fn held_completion(fixture: &Fixture) {
    // The review's own run ended with the settle.
    let review_run = fixture.input["job_run_id"].as_str().unwrap();
    let host = orbit_core::test_support::EngineHost::new(&fixture.runtime);
    host.mark_job_run_running(review_run, Utc::now(), std::process::id())
        .unwrap();
    host.finalize_job_run(review_run, JobRunState::Success, Utc::now(), None)
        .unwrap();
    let jobs = orbit_core::runtime::JobRuns::shared(
        fixture.runtime.sqlite_store().unwrap(),
        fixture.runtime.workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run(
            "task_pr_pipeline",
            1,
            Utc::now(),
            Some(json!({ "task_ids": [fixture.task_id], "completion": "done" })),
            None,
        )
        .unwrap();
    jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .unwrap();
    jobs.complete_job_run_step(
        &run.run_id,
        &JobRunStepParams {
            step_index: 0,
            target_type: JobTargetType::Activity,
            target_id: "pr_complete".into(),
            started_at: Utc::now(),
            finished_at: Utc::now(),
            duration_ms: Some(1),
            exit_code: None,
            agent_response_json: None,
            state: JobRunState::Held,
            lock_wait_ms: None,
            error_code: Some("delivery_completion_budget_expired".into()),
            error_message: None,
        },
    )
    .unwrap();
    jobs.finalize_job_run(&run.run_id, JobRunState::Held, Utc::now(), Some(1))
        .unwrap();
}

fn certificate(fixture: &Fixture) -> ReviewCertificate {
    serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_GATE_ARTIFACT,
        )
        .unwrap()
        .unwrap()
        .content,
    )
    .unwrap()
}

pub(super) fn a_required_check_queued_past_the_review_lands_its_reviewed_head_once_it_passes() {
    for later in [Check::Passed, Check::Failed] {
        let (fixture, forge) = reviewed_with_queued_macos(Check::Pending, MACOS);
        let head = forge.head.clone();
        let settled = fixture.settle().unwrap();
        assert_eq!(settled["gate"], "passed", "{settled}");
        assert_eq!(settled["reviewed_head_sha"], head);
        let certificate = certificate(&fixture);
        assert_eq!(certificate.owner_owed_evidence.len(), 1);
        assert_eq!(
            certificate.owner_owed_evidence[0].hosted_check.as_deref(),
            Some(MACOS)
        );
        let deferred = certificate
            .validation
            .iter()
            .find(|record| record.id.as_deref() == Some("V3"))
            .unwrap();
        assert_eq!(deferred.role, ValidationRole::Excluded, "{deferred:?}");
        assert!(
            deferred.note.as_deref().unwrap().contains(MACOS),
            "{deferred:?}"
        );

        // The review is over; the macOS job is still queued when the run's
        // merge wait runs out, and the owner's pass waits instead of merging
        // or stopping.
        held_completion(&fixture);
        assert!(
            task::land_completion_authorized_tasks(&fixture.runtime)
                .unwrap()
                .is_empty()
        );
        assert!(!forge.merged.load(Ordering::Relaxed));
        assert_eq!(status(&fixture), TaskStatus::Review);

        // The job finishes on the same head.
        forge.set(later);
        let landed = task::land_completion_authorized_tasks(&fixture.runtime).unwrap();
        let (ledger, _) = candidate_reviewed(&fixture);
        assert_eq!(
            ledger.attempts.len(),
            1,
            "landing never admits a second review"
        );
        match later {
            Check::Passed => {
                assert_eq!(landed.len(), 1, "{landed:?}");
                assert_eq!(landed[0].merge_commit, head, "the reviewed head lands");
                assert!(forge.merged.load(Ordering::Relaxed));
            }
            _ => {
                assert!(landed.is_empty(), "{landed:?}");
                assert!(!forge.merged.load(Ordering::Relaxed));
                assert_eq!(status(&fixture), TaskStatus::Review);
                let history =
                    task::get_task_history(fixture.runtime.stored(), &fixture.task_id).unwrap();
                assert!(
                    history
                        .iter()
                        .any(|entry| entry.event == task::LANDING_FOLLOW_UP_EVENT
                            && entry
                                .note
                                .as_deref()
                                .is_some_and(|note| note.contains("required_checks_failed"))),
                    "a failed required check stops landing: {history:?}"
                );
            }
        }
    }
}

pub(super) fn a_hosted_ci_gap_no_pending_required_check_answers_still_stops_the_review() {
    for (at_settle, named) in [
        (Check::Failed, MACOS),
        (Check::Pending, "ci (windows-latest)"),
    ] {
        let (fixture, forge) = reviewed_with_queued_macos(at_settle, named);
        let refused = fixture
            .settle()
            .expect_err("the review stays incomplete")
            .to_string();
        assert!(refused.contains("review_gate_blocked"), "{refused}");
        let certificate = certificate(&fixture);
        assert!(certificate.owner_owed_evidence.is_empty());
        assert!(!forge.merged.load(Ordering::Relaxed));
    }
}

fn status(fixture: &Fixture) -> TaskStatus {
    task::get_task(fixture.runtime.stored(), &fixture.task_id)
        .unwrap()
        .status
}
