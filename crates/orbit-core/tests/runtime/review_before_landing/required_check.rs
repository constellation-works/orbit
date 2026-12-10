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

const WINDOWS: &str = "ci (windows-latest)";

/// Where a required check stands on the pull request's head.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Check {
    Pending,
    Passed,
    /// Completed `SKIPPED` or `NEUTRAL`: branch protection accepts it, but it
    /// is no explicit success.
    Inconclusive,
    Failed,
}

/// The delivered PR: `ci (ubuntu-latest)` passed, and `ci (macos-latest)`
/// stands as the test moves it. It records the head Orbit merges.
struct QueuedCheckForge {
    pull: ForgePullRequest,
    head: String,
    macos: Mutex<Check>,
    /// A second required hosted job, when the forge reports one.
    windows: Option<Check>,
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
            inconclusive_required_checks: Vec::new(),
            unreported_required_checks: Vec::new(),
            requires_status_checks: Some(true),
        };
        match self.windows {
            Some(Check::Pending) => blockers.pending_required_checks.push(WINDOWS.into()),
            Some(Check::Passed) => blockers.passed_required_checks.push(WINDOWS.into()),
            Some(Check::Inconclusive) => {
                blockers.passed_required_checks.push(WINDOWS.into());
                blockers.inconclusive_required_checks.push(WINDOWS.into());
            }
            Some(Check::Failed) => blockers.failed_required_checks.push(WINDOWS.into()),
            None => {}
        }
        match *self.macos.lock().unwrap() {
            Check::Pending => blockers.pending_required_checks.push(MACOS.into()),
            Check::Passed => blockers.passed_required_checks.push(MACOS.into()),
            Check::Inconclusive => {
                blockers.passed_required_checks.push(MACOS.into());
                blockers.inconclusive_required_checks.push(MACOS.into());
            }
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
    reviewed_with_hosted_jobs(at_settle, None, &[named])
}

/// As [`reviewed_with_queued_macos`], with the reviewer naming every job in
/// `named`, each one running `make ci` and left `not_run`, and the forge
/// reporting a second required job `windows` when given.
fn reviewed_with_hosted_jobs(
    at_settle: Check,
    windows: Option<Check>,
    named: &[&str],
) -> (Fixture, Arc<QueuedCheckForge>) {
    reviewed_with_uncovered_gaps(at_settle, windows, named, &[])
}

/// As [`reviewed_with_hosted_jobs`], with one more unrun `make ci` record for
/// each of `uncovered`, a host no named hosted job answers.
fn reviewed_with_uncovered_gaps(
    at_settle: Check,
    windows: Option<Check>,
    named: &[&str],
    uncovered: &[&str],
) -> (Fixture, Arc<QueuedCheckForge>) {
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
        windows,
        merged: AtomicBool::new(false),
    });
    fixture.runtime =
        orbit_core::runtime::with_task_pr_forge(fixture.runtime.clone(), forge.clone());
    let external_evidence = named
        .iter()
        .map(|job| {
            json!({
                "kind": "hosted_ci",
                "name": format!("GitHub Actions {job} for candidate {head}"),
                "command": "make ci",
                "artifact": "validation/macos-make-ci.json",
            })
        })
        .collect::<Vec<_>>();
    let mut validation = vec![
        json!({"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"}),
        json!({"id": "V2", "command": "make ci", "outcome": "passed", "role": "required",
               "note": "Linux"}),
    ];
    for (index, job) in named.iter().enumerate() {
        validation.push(json!({
            "id": format!("V{}", index + 3), "command": "make ci", "outcome": "not_run",
            "role": "required",
            "note": format!("This Linux host cannot run {job}; the job is queued."),
        }));
    }
    for (index, host) in uncovered.iter().enumerate() {
        validation.push(json!({
            "id": format!("V{}", named.len() + index + 3), "command": "make ci",
            "outcome": "not_run", "role": "required",
            "note": format!("This Linux host cannot run {host}; no hosted job covers it."),
        }));
    }
    fixture.put_report(&json!({
        "schema_version": REVIEW_CONTRACT_VERSION,
        "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "incomplete",
        "summary": "No defects; Linux checks passed. Native hosted CI is still queued.",
        "external_evidence": external_evidence,
        "findings": [],
        "validation": validation,
        "escalation": format!("Await the hosted make ci results for {head}."),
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

pub(super) fn two_required_hosted_checks_running_one_command_are_both_deferred() {
    let (fixture, forge) =
        reviewed_with_hosted_jobs(Check::Pending, Some(Check::Pending), &[MACOS, WINDOWS]);
    let head = forge.head.clone();
    let settled = fixture.settle().unwrap();
    assert_eq!(settled["gate"], "passed", "{settled}");
    let certificate = certificate(&fixture);
    assert_eq!(certificate.owner_owed_evidence.len(), 2);
    let checks = certificate
        .owner_owed_evidence
        .iter()
        .map(|owed| owed.hosted_check.as_deref().unwrap())
        .collect::<Vec<_>>();
    assert!(
        checks.contains(&MACOS) && checks.contains(&WINDOWS),
        "{checks:?}"
    );
    for (id, check) in [("V3", MACOS), ("V4", WINDOWS)] {
        let record = certificate
            .validation
            .iter()
            .find(|record| record.id.as_deref() == Some(id))
            .unwrap();
        assert_eq!(record.role, ValidationRole::Excluded, "{record:?}");
        assert!(
            record.note.as_deref().unwrap().contains(check),
            "{record:?}"
        );
    }
    assert_eq!(settled["reviewed_head_sha"], head);
}

pub(super) fn a_second_hosted_check_that_is_unmatched_or_failed_still_stops_the_review() {
    // The reviewer names two jobs; the forge answers only one, or fails one.
    for (windows, named) in [
        (None, [MACOS, WINDOWS]),
        (Some(Check::Failed), [MACOS, WINDOWS]),
    ] {
        let (fixture, forge) = reviewed_with_hosted_jobs(Check::Pending, windows, &named);
        let refused = fixture
            .settle()
            .expect_err("the review stays incomplete")
            .to_string();
        assert!(refused.contains("review_gate_blocked"), "{refused}");
        assert!(certificate(&fixture).owner_owed_evidence.is_empty());
        assert!(!forge.merged.load(Ordering::Relaxed));
    }
}

pub(super) fn an_unrun_record_no_hosted_job_covers_keeps_the_review_incomplete() {
    // The macOS job is queued and answers one unrun `make ci`; an unrun
    // Windows `make ci` shares the command but no required check covers it.
    let (fixture, forge) =
        reviewed_with_uncovered_gaps(Check::Pending, None, &[MACOS], &["windows-latest"]);
    let refused = fixture
        .settle()
        .expect_err("the uncovered record keeps the review incomplete")
        .to_string();
    assert!(refused.contains("review_gate_blocked"), "{refused}");
    let certificate = certificate(&fixture);
    assert!(certificate.owner_owed_evidence.is_empty());
    assert!(
        certificate
            .validation
            .iter()
            .all(|record| record.role != ValidationRole::Excluded),
        "{:?}",
        certificate.validation
    );
    assert!(!forge.merged.load(Ordering::Relaxed));
}

pub(super) fn a_skipped_or_neutral_owed_check_keeps_the_reviewed_head_unmerged_until_it_succeeds() {
    // Skipped and neutral both reach the forge's passed bucket, so the one
    // `Inconclusive` state stands for either conclusion.
    let (fixture, forge) = reviewed_with_queued_macos(Check::Pending, MACOS);
    let head = forge.head.clone();
    let settled = fixture.settle().unwrap();
    assert_eq!(settled["gate"], "passed", "{settled}");
    assert_eq!(settled["owed_hosted_checks"], json!([MACOS]), "{settled}");
    held_completion(&fixture);

    // The job finishes without running: the owner's pass keeps waiting even
    // though the forge reports the pull request mergeable.
    forge.set(Check::Inconclusive);
    for _ in 0..2 {
        let landed = task::land_completion_authorized_tasks(&fixture.runtime).unwrap();
        assert!(landed.is_empty(), "{landed:?}");
        assert!(!forge.merged.load(Ordering::Relaxed));
        assert_eq!(status(&fixture), TaskStatus::Review);
    }

    // A rerun reports an explicit success on the same head: it lands.
    forge.set(Check::Passed);
    let landed = task::land_completion_authorized_tasks(&fixture.runtime).unwrap();
    assert_eq!(landed.len(), 1, "{landed:?}");
    assert_eq!(landed[0].merge_commit, head, "the reviewed head lands");
    assert!(forge.merged.load(Ordering::Relaxed));
}
