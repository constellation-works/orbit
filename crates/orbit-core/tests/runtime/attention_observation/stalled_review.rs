use chrono::DateTime;
use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::runtime::task_pr_forge::{
    ForgePullRequest, ReviewDelivery, ReviewDeliveryHead, TaskPrForge,
};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{ExternalRef, TaskHistoryEntry};
use orbit_types::workflow::handoff::HandoffDelivery;
use orbit_types::workflow::{
    CI_BASE_SUSPECT_EVENT, PR_AUTO_FIX_ADMITTED_EVENT, PR_AUTO_FIX_BASE_RED_EVENT, PrAutoFixBaseRed,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use super::*;

const PR: u64 = 42;

const HEAD: &str = "c6165c18daee7bd3b401965daa2a49f445283e37";

const STOP: &str = "Required check failed and was classified base-suspect";

struct ReviewForge(Mutex<ReviewDelivery>);

impl TaskPrForge for ReviewForge {
    fn review_delivery(
        &self,
        _repo_root: &Path,
        number: u64,
        _deadline: Instant,
    ) -> Result<Option<ReviewDelivery>, OrbitError> {
        assert_eq!(number, PR);
        Ok(Some(self.0.lock().unwrap().clone()))
    }

    fn open_pull_requests(&self, _repo_root: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(Vec::new())
    }

    fn authenticated_login(&self, _repo_root: &Path) -> Result<String, OrbitError> {
        Ok("orbit-fixture".into())
    }

    fn close_pull_request(
        &self,
        _repo_root: &Path,
        _number: u64,
        _comment: &str,
    ) -> Result<(), OrbitError> {
        panic!("attention must never write to the forge");
    }
}

/// How the fake forge paces its answers. The test decides which reads finish
/// within a round, not the clock: the first `answers_per_round` reads of each
/// round answer after `latency`, and the reads after them run out the budget.
#[derive(Clone, Copy)]
struct Pace {
    /// Delay before each read answers, as if its worker started late.
    start_delay: StdDuration,
    answers_per_round: usize,
}

impl Pace {
    /// Every read answers and no round is limited.
    const UNLIMITED: Self = Self {
        start_delay: StdDuration::ZERO,
        answers_per_round: usize::MAX,
    };
}

struct SlowReviewForge {
    latency: StdDuration,
    pace: Pace,
    head: ReviewDeliveryHead,
    /// Pull requests that never answer before the read's deadline.
    stuck: BTreeSet<u64>,
    /// Reads made in the current round, see [`SlowReviewForge::begin_round`].
    round_reads: AtomicUsize,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    max_budget_seen: Mutex<StdDuration>,
}

impl SlowReviewForge {
    fn new(latency: StdDuration, head: ReviewDeliveryHead) -> Self {
        Self {
            latency,
            pace: Pace::UNLIMITED,
            head,
            stuck: BTreeSet::new(),
            round_reads: AtomicUsize::new(0),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            max_budget_seen: Mutex::new(StdDuration::ZERO),
        }
    }

    fn with_stuck(mut self, numbers: &[u64]) -> Self {
        self.stuck = numbers.iter().copied().collect();
        self
    }

    fn with_pace(mut self, pace: Pace) -> Self {
        self.pace = pace;
        self
    }

    /// Start a new round, so the next `answers_per_round` reads answer. Call
    /// it between reads, never while one is running.
    fn begin_round(&self) {
        self.round_reads.store(0, Ordering::SeqCst);
    }
}

impl TaskPrForge for SlowReviewForge {
    fn review_delivery(
        &self,
        _repo_root: &Path,
        number: u64,
        deadline: Instant,
    ) -> Result<Option<ReviewDelivery>, OrbitError> {
        struct ActiveGuard<'a>(&'a AtomicUsize);
        impl Drop for ActiveGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }

        let active = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(active, Ordering::SeqCst);
        let _guard = ActiveGuard(&self.in_flight);

        std::thread::sleep(self.pace.start_delay);
        let remaining = deadline.saturating_duration_since(Instant::now());
        let mut max_budget = self.max_budget_seen.lock().unwrap();
        if remaining > *max_budget {
            *max_budget = remaining;
        }
        drop(max_budget);

        let slot = self.round_reads.fetch_add(1, Ordering::SeqCst);
        if self.stuck.contains(&number) || slot >= self.pace.answers_per_round {
            std::thread::sleep(remaining);
            return Err(OrbitError::Execution(
                "Review delivery read budget exhausted".into(),
            ));
        }
        std::thread::sleep(self.latency);
        Ok(Some(ReviewDelivery::Open(self.head.clone())))
    }

    fn open_pull_requests(&self, _repo_root: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(Vec::new())
    }

    fn authenticated_login(&self, _repo_root: &Path) -> Result<String, OrbitError> {
        Ok("orbit-fixture".into())
    }

    fn close_pull_request(
        &self,
        _repo_root: &Path,
        _number: u64,
        _comment: &str,
    ) -> Result<(), OrbitError> {
        panic!("attention must never write to the forge");
    }
}

fn fixture(head: ReviewDeliveryHead) -> (tempfile::TempDir, Run, String, Arc<ReviewForge>) {
    crate::scenarios::require_isolated_mutable_fixture("review delivery fixture");
    let (root, runtime) = attention_runtime();
    let repo = git2::Repository::init(root.path().join("repo")).unwrap();
    repo.remote("origin", "https://github.com/example/review-fixture.git")
        .unwrap();
    let forge = Arc::new(ReviewForge(Mutex::new(ReviewDelivery::Open(head))));
    let runtime = orbit_core::runtime::with_task_pr_forge(runtime, forge.clone());
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Review delivery fixture".into(),
            description: "Observe the state of a delivered pull request.".into(),
            acceptance_criteria: vec!["Report a stalled delivery.".into()],
            status: Some(TaskStatus::Review),
            external_refs: vec![ExternalRef::github_pr(PR.to_string()).unwrap()],
            ..Default::default()
        },
    )
    .unwrap();
    (root, runtime, task.id, forge)
}

fn open_head(at: DateTime<Utc>, minutes_idle: i64) -> ReviewDeliveryHead {
    ReviewDeliveryHead {
        head_sha: HEAD.into(),
        is_draft: Some(false),
        mergeable: Some(true),
        failed_required_checks: vec!["Required check".into()],
        pending_required_checks: Some(false),
        inconclusive_required_checks: false,
        base_green: false,
        observed_at: at,
        pushed_at: Some(at - Duration::minutes(minutes_idle)),
        activity_at: Some(at - Duration::minutes(minutes_idle)),
    }
}

fn green_head(at: DateTime<Utc>) -> ReviewDeliveryHead {
    ReviewDeliveryHead {
        failed_required_checks: Vec::new(),
        base_green: true,
        ..open_head(at, 0)
    }
}

fn finish_delivery_run(
    runtime: &Run,
    job_id: &str,
    task_id: &str,
    state: JobRunState,
    finished_at: DateTime<Utc>,
) -> String {
    let jobs = runtime.stored().stores().jobs();
    let run = jobs
        .insert_job_run(
            job_id,
            1,
            finished_at - Duration::minutes(5),
            Some(json!({"task_id": task_id})),
            None,
        )
        .unwrap();
    jobs.mark_job_run_running(
        &run.run_id,
        finished_at - Duration::minutes(4),
        std::process::id(),
    )
    .unwrap();
    jobs.finalize_job_run(&run.run_id, state, finished_at, None)
        .unwrap();
    run.run_id
}

fn cancelled_delivery_before_review_is_listed_with_manual_next_step() {
    let now = Utc::now();

    // Too recent: must wait 30 minutes after the run ended.
    let (_root_young, runtime_young, id_young, _forge_young) = fixture(green_head(now));
    finish_delivery_run(
        &runtime_young,
        orbit_types::workflow::TASK_PR_PIPELINE_JOB,
        &id_young,
        JobRunState::Cancelled,
        now - Duration::minutes(29),
    );
    assert_eq!(attention(&runtime_young, &id_young), json!([]));
    assert_eq!(projection(&runtime_young, &id_young), None);

    // Past the 30-minute wait: listed as delivery_cancelled awaiting operator.
    let (_root, runtime, id, forge) = fixture(green_head(now));
    let run_id = finish_delivery_run(
        &runtime,
        orbit_types::workflow::TASK_PR_PIPELINE_JOB,
        &id,
        JobRunState::Cancelled,
        now - Duration::minutes(31),
    );
    let items = attention(&runtime, &id);
    assert_eq!(items.as_array().unwrap().len(), 1, "{items}");
    let item = &items[0];
    assert_eq!(item["detail"]["blocker"], "delivery_cancelled", "{item}");
    assert_eq!(item["detail"]["run_id"], run_id, "{item}");
    assert_eq!(item["detail"]["run_state"], "cancelled", "{item}");
    assert_eq!(item["refs"]["run_id"], run_id, "{item}");
    assert_eq!(item["refs"]["pr_number"], PR.to_string(), "{item}");
    assert_eq!(item["awaits"], "operator", "{item}");
    assert_eq!(item["severity"], "medium", "{item}");
    assert_eq!(
        item["reason"], "Delivery was cancelled before its review finished",
        "{item}"
    );
    let next = &item["next"];
    assert_eq!(next["tool"], Value::Null, "{next}");
    assert_eq!(
        next["command"],
        format!("gh pr view {PR} --json url,state,headRefOid,mergeStateStatus,statusCheckRollup"),
        "{next}"
    );
    let summary = next["summary"].as_str().unwrap();
    assert!(summary.contains("No Orbit step"), "{summary}");
    assert!(summary.contains("by hand"), "{summary}");
    assert!(!summary.contains("resume_delivery"), "{summary}");
    let board = projection(&runtime, &id).unwrap();
    assert_eq!(board["stalled_kind"], "delivery_cancelled", "{board}");
    assert_eq!(board["run_id"], run_id, "{board}");
    assert_eq!(board["run_state"], "cancelled", "{board}");

    // A hand merge is advised only once checks, mergeability and draft state
    // are all confirmed; until then the item names what is missing.
    let ready = green_head(now);
    let pending = ReviewDeliveryHead {
        pending_required_checks: Some(true),
        ..ready.clone()
    };
    let unknown_requirements = ReviewDeliveryHead {
        pending_required_checks: None,
        ..ready.clone()
    };
    let unknown_mergeability = ReviewDeliveryHead {
        mergeable: None,
        ..ready.clone()
    };
    let unknown_draft = ReviewDeliveryHead {
        is_draft: None,
        ..ready.clone()
    };
    let inconclusive = ReviewDeliveryHead {
        inconclusive_required_checks: true,
        ..ready.clone()
    };
    for (head, blocker) in [
        (pending, "required checks are not green"),
        (
            inconclusive,
            "required checks are inconclusive (skipped or neutral)",
        ),
        (
            unknown_requirements,
            "GitHub has not said whether a required check is missing",
        ),
        (unknown_mergeability, "GitHub has not reported it mergeable"),
        (unknown_draft, "GitHub has not confirmed it is not a draft"),
    ] {
        *forge.0.lock().unwrap() = ReviewDelivery::Open(head);
        let waiting = attention(&runtime, &id);
        assert_eq!(waiting.as_array().unwrap().len(), 1, "{waiting}");
        let summary = waiting[0]["next"]["summary"].as_str().unwrap();
        assert!(!summary.contains("and merge"), "{summary}");
        assert!(summary.contains("do not merge it yet"), "{summary}");
        assert_eq!(waiting[0]["detail"]["merge_blockers"], json!([blocker]));
        assert_ne!(waiting[0]["fingerprint"], item["fingerprint"]);
    }
    assert_eq!(item["detail"]["merge_blockers"], Value::Null, "{item}");

    // Closed PR clears it.
    *forge.0.lock().unwrap() = ReviewDelivery::Closed;
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);

    // The interrupted run state is also reported with its own wording.
    let (_root_int, runtime_int, id_int, _forge_int) = fixture(green_head(now));
    let interrupted_id = finish_delivery_run(
        &runtime_int,
        orbit_types::workflow::TASK_CLAIMED_PR_PIPELINE_JOB,
        &id_int,
        JobRunState::Interrupted,
        now - Duration::minutes(30) - Duration::seconds(1),
    );
    let items = attention(&runtime_int, &id_int);
    assert_eq!(items.as_array().unwrap().len(), 1, "{items}");
    assert_eq!(items[0]["detail"]["blocker"], "delivery_cancelled");
    assert_eq!(items[0]["detail"]["run_id"], interrupted_id);
    assert_eq!(items[0]["detail"]["run_state"], "interrupted");
    assert_eq!(
        items[0]["reason"],
        "Delivery was interrupted before its review finished"
    );
    assert_eq!(
        items[0]["next"]["summary"],
        format!("Review and merge PR #{PR} by hand")
    );
}

fn cancelled_delivery_is_suppressed_by_active_work_review_draft_or_hold() {
    use orbit_types::workflow::automation::SourceRevision;
    use orbit_types::workflow::{
        COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField, REVIEW_CONTRACT_VERSION,
        REVIEW_GATE_ARTIFACT, ReviewBudget, ReviewCertificate, ReviewConsumption, ReviewVerdict,
        ReviewerIdentity,
    };

    let now = Utc::now();
    let head = green_head(now);
    let (_root, runtime, id, forge) = fixture(head.clone());
    let run_id = finish_delivery_run(
        &runtime,
        orbit_types::workflow::TASK_PR_PIPELINE_JOB,
        &id,
        JobRunState::Cancelled,
        now - Duration::minutes(31),
    );
    assert_eq!(attention(&runtime, &id).as_array().unwrap().len(), 1);

    // Draft PR stays silent.
    *forge.0.lock().unwrap() = ReviewDelivery::Open(ReviewDeliveryHead {
        is_draft: Some(true),
        ..head.clone()
    });
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);
    *forge.0.lock().unwrap() = ReviewDelivery::Open(head.clone());
    assert_eq!(attention(&runtime, &id).as_array().unwrap().len(), 1);

    // Active delivery/repair run and active review reconciliation run suppress it.
    let jobs = runtime.stored().stores().jobs();
    for job_id in [
        orbit_types::workflow::TASK_PR_PIPELINE_JOB,
        orbit_types::workflow::REVIEW_RECONCILIATION_JOB,
    ] {
        let active = jobs
            .insert_job_run(
                job_id,
                1,
                now - Duration::minutes(40),
                Some(json!({"task_id": id})),
                None,
            )
            .unwrap();
        assert_eq!(attention(&runtime, &id), json!([]));
        assert_eq!(projection(&runtime, &id), None);
        jobs.mark_job_run_running(
            &active.run_id,
            now - Duration::minutes(39),
            std::process::id(),
        )
        .unwrap();
        jobs.finalize_job_run(
            &active.run_id,
            JobRunState::Success,
            now - Duration::minutes(35),
            None,
        )
        .unwrap();
    }
    assert_eq!(attention(&runtime, &id).as_array().unwrap().len(), 1);

    // Open review ledger attempt held by the cancelled run suppresses it.
    let ws = runtime.base().workspace_id().unwrap();
    let lineage_key = format!("lineage-{id}");
    let candidate = SourceRevision {
        commit: HEAD.into(),
        tree: "0000000000000000000000000000000000000003".into(),
    };
    let (reservation, _) = runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            orbit_core::test_support::review_ledger::reserve(
                tx,
                &ws,
                &orbit_store::contract::ReviewReserveRequest {
                    lineage_key: &lineage_key,
                    task_ids: std::slice::from_ref(&id),
                    run_id: &run_id,
                    task_meaning_digest: "digest",
                    candidate: &candidate,
                    budget: ReviewBudget { minutes: 10 },
                    now,
                },
            )
        })
        .unwrap();
    let attempt_id = match reservation {
        orbit_types::workflow::ReviewReservation::Reserved { attempt }
        | orbit_types::workflow::ReviewReservation::Resumed { attempt } => attempt.attempt_id,
        other => panic!("expected reserved attempt, got {other:?}"),
    };
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);

    // Settling the ledger attempt without a matching certificate re-exposes it.
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            orbit_core::test_support::review_ledger::settle(
                tx,
                &ws,
                &orbit_store::contract::ReviewSettlement {
                    lineage_key: &lineage_key,
                    attempt_id: &attempt_id,
                    verdict: ReviewVerdict::Accept,
                    now,
                },
            )
        })
        .unwrap();
    assert_eq!(attention(&runtime, &id).as_array().unwrap().len(), 1);

    // Review certificate covering the current head suppresses it.
    let cert = ReviewCertificate {
        schema_version: REVIEW_CONTRACT_VERSION,
        attempt_id,
        lineage_key: lineage_key.clone(),
        task_ids: vec![id.clone()],
        task_meaning_digest: "digest".into(),
        repository: "example/review-fixture".into(),
        base: SourceRevision {
            commit: "0000000000000000000000000000000000000001".into(),
            tree: "0000000000000000000000000000000000000002".into(),
        },
        reviewed_candidate: candidate.clone(),
        final_candidate: candidate,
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
            crew: "sol".into(),
            provider: "codex".into(),
            model: "test".into(),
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
        issued_at: now,
    };
    let artifact = orbit_types::task::TaskArtifact::from_text(
        REVIEW_GATE_ARTIFACT,
        serde_json::to_string(&cert).unwrap(),
    );
    runtime
        .stored()
        .stores()
        .task_artifacts()
        .upsert_task_artifacts(
            &id,
            orbit_store::contract::TaskArtifactUpdateParams {
                actor: "system".into(),
                writer: Some(orbit_types::task::ArtifactWriter::System),
                upsert_artifacts: vec![artifact],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);

    // A certificate for an older head does not suppress it.
    *forge.0.lock().unwrap() = ReviewDelivery::Open(ReviewDeliveryHead {
        head_sha: "a507dfa418a79bf69ec840499e87e1f3a05b8e5d".into(),
        ..head.clone()
    });
    assert_eq!(attention(&runtime, &id).as_array().unwrap().len(), 1);

    // Explicit task hold suppresses it.
    task::force_update_task_with_identity(
        &runtime,
        &id,
        TaskUpdateParams {
            hold: Some(orbit_types::task::TaskHoldInput::Set(
                orbit_types::task::TaskHoldText {
                    reason: "Waiting on operator".into(),
                    until: "Release after check".into(),
                },
            )),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);

    // Release explicit hold, then verify completion hold also suppresses it.
    task::force_update_task_with_identity(
        &runtime,
        &id,
        TaskUpdateParams {
            hold: Some(orbit_types::task::TaskHoldInput::Release),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    assert_eq!(attention(&runtime, &id).as_array().unwrap().len(), 1);
    let hold = CompletionHold {
        rule: "guarded".into(),
        field: CompletionHoldField::Paths,
        pattern: "delivery.txt".into(),
        matched: "delivery.txt".into(),
        matched_task_id: None,
        run_id: run_id.clone(),
    };
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&runtime),
        &id,
        TaskAutomationUpdate {
            append_history: vec![
                TaskHistoryEntry::new(now, "system", COMPLETION_HELD_EVENT)
                    .with_note(Some(hold.summary()))
                    .with_decision(Some(orbit_types::task::TaskDecision::CompletionHeld(hold))),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);
}

fn attention(runtime: &Run, id: &str) -> Value {
    let response = call(
        runtime,
        json!({"kind": "review_delivery_stalled", "task": id}),
        &session(McpCapability::Operator),
    );
    assert_eq!(response["degraded"], json!([]), "{response}");
    response["items"].clone()
}

fn projection(runtime: &Run, id: &str) -> Option<Value> {
    let row = task::observe_task_row(runtime.stored(), id).unwrap();
    let read = orbit_core::app::run::delivery_attention(runtime.host(), &row).unwrap();
    assert!(read.unavailable.is_empty(), "{:?}", read.unavailable);
    let page = orbit_core::app::run::delivery_attention_map(runtime.host(), [&row]).unwrap();
    assert_eq!(page.attention.get(id), read.attention.get(id));
    read.attention.get(id).cloned()
}

fn record(runtime: &Run, id: &str, event: &str, note: String) {
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(runtime),
        id,
        TaskAutomationUpdate {
            append_history: vec![
                TaskHistoryEntry::new(Utc::now(), "owner-landing", event).with_note(Some(note)),
            ],
            ..Default::default()
        },
    )
    .unwrap();
}

fn stop_is_immediate_and_repair_or_a_merge_clears_it() {
    let now = Utc::now();
    let head = open_head(now, 3);
    let (_root, runtime, id, forge) = fixture(head.clone());
    fail_run(&runtime, Some(&id));
    record(&runtime, &id, "landing_stopped", STOP.into());
    let items = attention(&runtime, &id);
    assert_eq!(items.as_array().unwrap().len(), 1, "{items}");
    assert_eq!(items[0]["refs"]["pr_number"], PR.to_string());
    assert_eq!(items[0]["reason"], STOP);
    assert_eq!(items[0]["severity"], "medium");
    assert!(
        items[0]["next"]["summary"]
            .as_str()
            .unwrap()
            .contains("repair"),
        "{items}"
    );
    let board = projection(&runtime, &id).unwrap();
    assert_eq!(board["blocker"], STOP);
    assert_eq!(board["head_sha"], HEAD);
    assert_eq!(board["as_of"], now.to_rfc3339());

    *forge.0.lock().unwrap() = ReviewDelivery::Open(ReviewDeliveryHead {
        base_green: true,
        ..head
    });
    let items = attention(&runtime, &id);
    assert!(
        items[0]["next"]["summary"]
            .as_str()
            .unwrap()
            .contains("Re-dispatch landing"),
        "{items}"
    );
    assert_eq!(items[0]["next"]["input"]["action"], "retry_handoff");
    // No handoff can be read for this stop, so nothing is filled in.
    let next = &items[0]["next"];
    assert_eq!(next["input"]["handoff_id"], Value::Null, "{next}");
    assert!(
        next["command"]
            .as_str()
            .unwrap()
            .starts_with("orbit task retry-handoff '<handoff-id>' "),
        "{next}"
    );
    assert_eq!(
        next["needs"],
        json!([
            "handoff_id",
            "expected_candidate_commit",
            "expected_base_commit",
            "expected_latest_attempt",
            "reason",
            "request_key",
        ])
    );

    let jobs = runtime.stored().stores().jobs();
    let repair = jobs
        .insert_job_run(
            "task_landing_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_id": id})),
            None,
        )
        .unwrap();
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);
    jobs.mark_job_run_running(&repair.run_id, Utc::now(), std::process::id())
        .unwrap();
    jobs.finalize_job_run(&repair.run_id, JobRunState::Success, Utc::now(), None)
        .unwrap();

    *forge.0.lock().unwrap() = ReviewDelivery::Closed;
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);
}

fn standing_completion_hold_suppresses_automatic_handoff_retry() {
    for (authority, held, retryable) in [
        (Authority::Stopped, true, false),
        (Authority::Stopped, false, true),
        (Authority::ApprovedStopped, true, true),
    ] {
        let fx = Fixture::with_config("[workflow]\ndistributed_completion = \"done\"\n");
        let handoff = fx.handed_off_with_stop_hold(
            PR,
            authority,
            HandoffDelivery::PullRequest { number: PR },
            held.then(|| CompletionHold {
                rule: "guarded".into(),
                field: CompletionHoldField::Paths,
                pattern: "delivery.txt".into(),
                matched: "delivery.txt".into(),
                matched_task_id: None,
                run_id: "jrun-hold".into(),
            }),
        );
        let accepted = fx.boundary().accepted_handoff(&handoff.claim_id).unwrap();
        let repo = git2::Repository::open(&fx.runtime.base().paths().repo_root).unwrap();
        repo.remote("origin", "https://github.com/example/review-fixture.git")
            .unwrap();
        let now = Utc::now();
        let head = ReviewDeliveryHead {
            head_sha: accepted.handoff.candidate.candidate.commit,
            failed_required_checks: Vec::new(),
            base_green: true,
            ..open_head(now, 31)
        };
        let forge = Arc::new(ReviewForge(Mutex::new(ReviewDelivery::Open(head.clone()))));
        let runtime = orbit_core::runtime::with_task_pr_forge(fx.runtime.clone(), forge.clone());
        let id = &handoff.task;
        let items = attention(&runtime, id);
        if retryable {
            assert_eq!(items.as_array().unwrap().len(), 1, "{authority:?}: {items}");
            let next = &items[0]["next"];
            assert_eq!(next["tool"], "orbit.task.recover", "{next}");
            assert_eq!(next["input"]["action"], "retry_handoff", "{next}");
            assert_eq!(next["input"]["handoff_id"], handoff.handoff_id, "{next}");
            assert!(
                next["command"]
                    .as_str()
                    .unwrap()
                    .starts_with("orbit task retry-handoff "),
                "{next}"
            );
            assert_eq!(
                projection(&runtime, id).unwrap()["stalled_kind"],
                "landing_stopped"
            );
        } else {
            assert_eq!(items, json!([]));
            assert_eq!(projection(&runtime, id), None);
            let waiting = op_kind(&runtime, "review_waiting");
            assert_eq!(
                one_item(&waiting, "standing completion hold")["detail"]["waiting_on"],
                "completion_hold"
            );

            *forge.0.lock().unwrap() = ReviewDelivery::Open(ReviewDeliveryHead {
                failed_required_checks: vec!["Required check".into()],
                ..head
            });
            let items = attention(&runtime, id);
            assert_eq!(items[0]["detail"]["blocker"], "failed_checks", "{items}");
            assert_eq!(items[0]["next"]["tool"], Value::Null, "{items}");
            assert_eq!(
                projection(&runtime, id).unwrap()["stalled_kind"],
                "failed_checks"
            );
        }
    }
}

fn approved_completion_hold_surfaces_a_stopped_successor_until_a_later_hold() {
    use orbit_store::contract::{
        ClaimInvocation, ClaimMutation, HandoffObservation, LandingStopDisposition,
    };
    use orbit_types::task::{TaskDecision, TaskHistoryEntry};
    use orbit_types::workflow::handoff::{HandoffAuthorizationSource, HeldPullRequest};
    use orbit_types::workflow::{COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField};

    let fx = Fixture::with_config("[workflow]\ndistributed_completion = \"done\"\n");
    let handoff = fx.handed_off(PR, Authority::Stopped);
    let accepted =
        orbit_core::app::review::accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id)
            .unwrap();
    let candidate = accepted.handoff.candidate.clone();
    let operator = ClaimInvocation::trusted_operator(
        handoff.task.clone(),
        handoff.claim_id.clone(),
        "operator".into(),
    );
    let observing = operator
        .clone()
        .with_handoff_observation(HandoffObservation {
            candidate: candidate.clone(),
            footprint_widening: vec![],
            required_commands: vec![],
            owner_completion_authority: Some(
                orbit_core::unit::distributed::OWNER_COMPLETION_POLICY.into(),
            ),
            review: None,
            known_red: vec![],
            light_delivery: vec![],
        });
    let mutate = |id: &str, inv: &ClaimInvocation, mutation: ClaimMutation| {
        task::mutate_execution_claim(fx.runtime.host(), Some(inv), id, &mutation)
            .unwrap_or_else(|error| panic!("{id}: {error}"));
    };
    let hold = CompletionHold {
        rule: "guarded".into(),
        field: CompletionHoldField::Paths,
        pattern: "delivery.txt".into(),
        matched: "delivery.txt".into(),
        matched_task_id: None,
        run_id: "jrun-hold".into(),
    };
    mutate(
        "redispatch",
        &operator,
        ClaimMutation::DispatchLanding {
            handoff_id: handoff.handoff_id.clone(),
            job_run_id: None,
        },
    );
    mutate(
        "attach-held-run",
        &operator,
        ClaimMutation::DispatchLanding {
            handoff_id: handoff.handoff_id.clone(),
            job_run_id: Some(hold.run_id.clone()),
        },
    );
    let reason = hold.summary();
    mutate(
        "record-hold",
        &operator,
        ClaimMutation::RecordLandingCompletionHold {
            handoff_id: handoff.handoff_id.clone(),
            history: TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                .with_note(Some(reason.clone()))
                .with_decision(Some(TaskDecision::CompletionHeld(hold.clone()))),
            comment: reason,
        },
    );
    mutate(
        "stop-held",
        &operator,
        ClaimMutation::StopLanding {
            handoff_id: handoff.handoff_id.clone(),
            reason: "held by completion.hold".into(),
            disposition: LandingStopDisposition::Hold,
        },
    );

    let repo = git2::Repository::open(&fx.runtime.base().paths().repo_root).unwrap();
    repo.remote("origin", "https://github.com/example/review-fixture.git")
        .unwrap();
    let now = Utc::now();
    let head = ReviewDeliveryHead {
        head_sha: candidate.candidate.commit.clone(),
        failed_required_checks: Vec::new(),
        base_green: true,
        ..open_head(now, 31)
    };
    let forge = Arc::new(ReviewForge(Mutex::new(ReviewDelivery::Open(head))));
    let runtime = orbit_core::runtime::with_task_pr_forge(fx.runtime.clone(), forge);
    let id = &handoff.task;
    assert_eq!(
        attention(&runtime, id),
        json!([]),
        "an unapproved hold suppresses the stopped landing"
    );
    assert_eq!(projection(&runtime, id), None);

    let attempt = orbit_core::unit::landing::landing_attempts(fx.runtime.stored())
        .unwrap()
        .into_iter()
        .find(|attempt| attempt.handoff_id == handoff.handoff_id)
        .expect("the stopped attempt");
    mutate(
        "approve-held",
        &observing,
        ClaimMutation::ApproveHeldPullRequest {
            handoff_id: handoff.handoff_id.clone(),
            candidate: candidate.clone(),
            shown: Box::new(HeldPullRequest {
                number: PR,
                attempt: attempt.attempt,
                hold: hold.clone(),
            }),
        },
    );
    let coordination = fx.boundary();
    let authorization = coordination
        .current_landing_authorization(&accepted)
        .unwrap();
    assert!(
        matches!(
            authorization.source,
            HandoffAuthorizationSource::OwnerPolicy { .. }
        ),
        "the dashboard approval leaves the policy source in place"
    );
    assert_eq!(
        coordination
            .observe_approved_completion_hold(&authorization)
            .unwrap()
            .as_ref(),
        Some(&hold)
    );
    mutate(
        "stop-successor",
        &operator,
        ClaimMutation::StopLanding {
            handoff_id: handoff.handoff_id.clone(),
            reason: "waiting for checks".into(),
            disposition: LandingStopDisposition::Hold,
        },
    );
    let items = attention(&runtime, id);
    assert_eq!(items.as_array().unwrap().len(), 1, "{items}");
    assert_eq!(items[0]["reason"], "waiting for checks", "{items}");
    let next = &items[0]["next"];
    assert_eq!(next["tool"], "orbit.task.recover", "{next}");
    assert_eq!(next["input"]["action"], "retry_handoff", "{next}");
    assert_eq!(next["input"]["handoff_id"], handoff.handoff_id, "{next}");
    assert_eq!(
        projection(&runtime, id).unwrap()["stalled_kind"],
        "landing_stopped"
    );

    mutate(
        "redispatch-later",
        &operator,
        ClaimMutation::DispatchLanding {
            handoff_id: handoff.handoff_id.clone(),
            job_run_id: None,
        },
    );
    let later = CompletionHold {
        run_id: "jrun-later".into(),
        ..hold.clone()
    };
    let later_reason = later.summary();
    mutate(
        "record-later-hold",
        &operator,
        ClaimMutation::RecordLandingCompletionHold {
            handoff_id: handoff.handoff_id.clone(),
            history: TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                .with_note(Some(later_reason.clone()))
                .with_decision(Some(TaskDecision::CompletionHeld(later.clone()))),
            comment: later_reason,
        },
    );
    mutate(
        "stop-later-hold",
        &operator,
        ClaimMutation::StopLanding {
            handoff_id: handoff.handoff_id.clone(),
            reason: "held again".into(),
            disposition: LandingStopDisposition::Hold,
        },
    );
    assert_eq!(
        coordination
            .observe_approved_completion_hold(&authorization)
            .unwrap()
            .as_ref(),
        Some(&hold),
        "the recorded approval still names the first hold"
    );
    assert_eq!(
        attention(&runtime, id),
        json!([]),
        "a later hold suppresses the stopped landing"
    );
    assert_eq!(projection(&runtime, id), None);
}

fn current_head_must_age_before_a_failing_check_or_conflict_is_reported() {
    let now = Utc::now();
    let young = open_head(now, 29);
    let (_root, runtime, id, forge) = fixture(young.clone());
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);

    let aged = open_head(now, 31);
    *forge.0.lock().unwrap() = ReviewDelivery::Open(aged.clone());
    let items = attention(&runtime, &id);
    assert_eq!(items.as_array().unwrap().len(), 1, "{items}");
    assert_eq!(items[0]["reason"], "Required checks failed: Required check");
    assert_eq!(items[0]["severity"], "medium");
    assert_eq!(
        projection(&runtime, &id).unwrap()["stalled_kind"],
        "failed_checks"
    );

    *forge.0.lock().unwrap() = ReviewDelivery::Open(ReviewDeliveryHead {
        mergeable: Some(false),
        failed_required_checks: Vec::new(),
        ..aged
    });
    let items = attention(&runtime, &id);
    assert_eq!(items[0]["reason"], "Pull request conflicts with its base");
    assert_eq!(
        projection(&runtime, &id).unwrap()["stalled_kind"],
        "conflict"
    );

    let jobs = runtime.stored().stores().jobs();
    let repair = jobs
        .insert_job_run(
            "task_pr_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids": [id]})),
            None,
        )
        .unwrap();
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);
    jobs.mark_job_run_running(&repair.run_id, Utc::now(), std::process::id())
        .unwrap();
    jobs.finalize_job_run(&repair.run_id, JobRunState::Success, Utc::now(), None)
        .unwrap();

    *forge.0.lock().unwrap() = ReviewDelivery::Open(ReviewDeliveryHead {
        head_sha: "a507dfa418a79bf69ec840499e87e1f3a05b8e5d".into(),
        ..young
    });
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);

    task::force_update_task_with_identity(
        &runtime,
        &id,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    *forge.0.lock().unwrap() = ReviewDelivery::Open(open_head(now, 31));
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);
}

fn base_holds_are_immediate_and_bound_to_the_current_head() {
    let now = Utc::now();
    let head = open_head(now, 3);
    let (_root, runtime, id, forge) = fixture(head.clone());
    record(
        &runtime,
        &id,
        CI_BASE_SUSPECT_EVENT,
        json!({"head": HEAD, "pr_number": PR, "reason": "Possible base failure"}).to_string(),
    );
    assert_eq!(
        attention(&runtime, &id)[0]["reason"],
        "Possible base failure"
    );
    record(
        &runtime,
        &id,
        PR_AUTO_FIX_BASE_RED_EVENT,
        serde_json::to_string(&PrAutoFixBaseRed::for_failed_head(
            HEAD.into(),
            "Base checks failed".into(),
        ))
        .unwrap(),
    );
    assert_eq!(attention(&runtime, &id)[0]["reason"], "Base checks failed");
    assert_eq!(
        projection(&runtime, &id).unwrap()["blocker"],
        "Base checks failed"
    );

    *forge.0.lock().unwrap() = ReviewDelivery::Open(ReviewDeliveryHead {
        head_sha: "a507dfa418a79bf69ec840499e87e1f3a05b8e5d".into(),
        ..head.clone()
    });
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);

    // An admitted repair of this pull request supersedes the hold.
    *forge.0.lock().unwrap() = ReviewDelivery::Open(head);
    for (pr_number, stopped) in [(PR + 1, true), (PR, false)] {
        record(
            &runtime,
            &id,
            PR_AUTO_FIX_ADMITTED_EVENT,
            json!({"pr_number": pr_number.to_string(), "head_sha": HEAD,
                "blocker": "failed_checks", "attempt": 1, "budget": 3,
                "run_id": "jrun-repair", "crew": "fixer", "crew_source": "pool"})
            .to_string(),
        );
        assert_eq!(projection(&runtime, &id).is_some(), stopped, "{pr_number}");
    }
}

fn failed_delivery_clears_on_repaired_open_head() {
    let now = Utc::now();
    let original = open_head(now, 31);
    let (_root, runtime, id, forge) = fixture(original.clone());
    let run_id = fail_run(&runtime, Some(&id));
    let mut state = PipelineState::new(
        run_id.clone(),
        "task_pr_pipeline".into(),
        json!({"task_id": id}),
    );
    state.record_failure_activity(
        "preserve_completion_failure".into(),
        "landing_review".into(),
        json!({}),
    );
    orbit_core::app::run::write_run_state(runtime.stored(), &run_id, &state).unwrap();
    assert_eq!(attention(&runtime, &id).as_array().unwrap().len(), 1);
    assert_eq!(
        projection(&runtime, &id).unwrap()["stalled_kind"],
        "failed_checks"
    );

    // A head pushed after the failed run supersedes its warning.
    let pushed = Utc::now() + Duration::seconds(5);
    let fresh = ReviewDeliveryHead {
        head_sha: "a507dfa418a79bf69ec840499e87e1f3a05b8e5d".into(),
        ..open_head(pushed, 0)
    };
    *forge.0.lock().unwrap() = ReviewDelivery::Open(fresh.clone());
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);

    *forge.0.lock().unwrap() = ReviewDelivery::Open(ReviewDeliveryHead {
        failed_required_checks: Vec::new(),
        activity_at: None,
        ..fresh.clone()
    });
    assert_eq!(attention(&runtime, &id), json!([]));
    assert_eq!(projection(&runtime, &id), None);

    // A check can finish after the run without a new push of its head.
    let unchanged = ReviewDeliveryHead {
        failed_required_checks: Vec::new(),
        activity_at: Some(pushed),
        ..original
    };
    *forge.0.lock().unwrap() = ReviewDelivery::Open(unchanged.clone());
    assert_eq!(attention(&runtime, &id), json!([]));
    let board = projection(&runtime, &id).unwrap();
    assert_eq!(board["run_id"], run_id);
    assert_eq!(board["run_state"], "failed");
    assert_eq!(board["failed_step_id"], "landing_review");
    assert_eq!(board["pr_number"], PR.to_string());

    // A head whose last movement is unknown cannot prove a repair.
    *forge.0.lock().unwrap() = ReviewDelivery::Open(ReviewDeliveryHead {
        pushed_at: None,
        ..unchanged
    });
    assert_eq!(projection(&runtime, &id).unwrap()["run_id"], run_id);
}

fn slow_review_fixture(
    count: usize,
    first_pr: u64,
    latency: StdDuration,
    stuck: &[u64],
    pace: Pace,
) -> (tempfile::TempDir, Run, Vec<String>, Arc<SlowReviewForge>) {
    crate::scenarios::require_isolated_mutable_fixture("slow review delivery fixture");
    let (root, runtime) = attention_runtime();
    let repo = git2::Repository::init(root.path().join("repo")).unwrap();
    repo.remote("origin", "https://github.com/example/review-fixture.git")
        .unwrap();
    let forge = Arc::new(
        SlowReviewForge::new(latency, open_head(Utc::now(), 45))
            .with_stuck(stuck)
            .with_pace(pace),
    );
    let runtime = orbit_core::runtime::with_task_pr_forge(runtime, forge.clone());
    let mut ids = Vec::with_capacity(count);
    for idx in 0..count {
        let pr = first_pr + idx as u64;
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: format!("Waiting review PR #{pr}"),
                description: "Observe a waiting review pull request.".into(),
                acceptance_criteria: vec!["Report a stalled review delivery.".into()],
                status: Some(TaskStatus::Review),
                external_refs: vec![ExternalRef::github_pr(pr.to_string()).unwrap()],
                ..Default::default()
            },
        )
        .unwrap();
        ids.push(task.id);
    }
    (root, runtime, ids, forge)
}

fn twelve_slow_pull_requests_are_read_completely_within_the_existing_budget() {
    let (_root, runtime, ids, forge) =
        slow_review_fixture(12, 1, StdDuration::from_millis(800), &[], Pace::UNLIMITED);
    let started = Instant::now();
    let response = call(
        &runtime,
        json!({"kind": "review_delivery_stalled"}),
        &session(McpCapability::Operator),
    );
    let elapsed = started.elapsed();

    assert_eq!(response["degraded"], json!([]), "{response}");
    let items = response["items"].as_array().unwrap();
    let seen: BTreeSet<String> = items
        .iter()
        .map(|item| item["refs"]["task_id"].as_str().unwrap().to_owned())
        .collect();
    let expected: BTreeSet<String> = ids.into_iter().collect();
    assert_eq!(seen, expected, "{response}");
    assert!(
        elapsed < StdDuration::from_secs(8),
        "12 reads at 0.8s each should fit inside the 8s budget; took {elapsed:?}"
    );
    let max_in_flight = forge.max_in_flight.load(Ordering::SeqCst);
    assert!(
        (2..=4).contains(&max_in_flight),
        "expected bounded concurrency in 2..=4, observed {max_in_flight}"
    );
    let max_budget = *forge.max_budget_seen.lock().unwrap();
    assert!(
        max_budget <= StdDuration::from_secs(8),
        "review read budget must not grow past 8s; observed {max_budget:?}"
    );
}

fn repeated_reads_reach_every_pull_request_when_more_wait_than_fit_in_one_read() {
    // Each round answers four reads, as four workers do, and every read starts
    // answering 300 ms late. The test sets the rounds; the clock does not decide
    // which reads answer.
    let pace = Pace {
        start_delay: StdDuration::from_millis(300),
        answers_per_round: 4,
    };
    let (_root, runtime, ids, forge) =
        slow_review_fixture(10, 101, StdDuration::from_millis(500), &[], pace);
    let expected: BTreeSet<String> = ids.iter().cloned().collect();
    let repo_root = runtime.base().paths().repo_root.clone();

    let mut observed_across_reads = BTreeSet::new();
    let mut reads_taken = 0usize;
    orbit_core::app::run::with_review_read_budget_for_test(
        &repo_root,
        StdDuration::from_millis(800),
        || {
            for attempt in 1..=6 {
                reads_taken = attempt;
                forge.begin_round();
                let response = call(
                    &runtime,
                    json!({"kind": "review_delivery_stalled"}),
                    &session(McpCapability::Operator),
                );
                let items = response["items"].as_array().unwrap();
                let degraded = response["degraded"].as_array().unwrap();
                let read_now: BTreeSet<String> = items
                    .iter()
                    .map(|item| item["refs"]["task_id"].as_str().unwrap().to_owned())
                    .collect();
                if attempt == 1 {
                    assert!(
                        !read_now.is_empty() && read_now.len() < expected.len(),
                        "fixture must overflow a single read: {response}"
                    );
                }
                for entry in degraded {
                    assert_eq!(entry["kind"], "review_delivery_stalled", "{response}");
                    assert_eq!(entry["code"], "source_unavailable", "{response}");
                }
                for task_id in expected.difference(&read_now) {
                    assert!(
                        degraded.iter().any(|entry| {
                            entry["message"]
                                .as_str()
                                .is_some_and(|message| message.contains(task_id))
                        }),
                        "unread task {task_id} must be reported as unavailable, never as fine: {response}"
                    );
                }
                assert_eq!(
                    read_now.len() + degraded.len(),
                    expected.len(),
                    "every pull request must be either observed or reported unreadable: {response}"
                );
                observed_across_reads.extend(read_now);
                if observed_across_reads == expected {
                    break;
                }
            }
        },
    );

    assert_eq!(
        observed_across_reads, expected,
        "repeated reads must reach every waiting pull request"
    );
    // Four answers per round cover ten pull requests in three rounds, so
    // rotating through them may take one more round at most.
    assert!(
        reads_taken <= 4,
        "10 pull requests with 4 answers per round should be covered within 4 reads, took {reads_taken}"
    );
    let max_in_flight = forge.max_in_flight.load(Ordering::SeqCst);
    assert!(
        (2..=4).contains(&max_in_flight),
        "expected bounded concurrency in 2..=4, observed {max_in_flight}"
    );
}

fn stuck_reads_do_not_starve_healthy_pull_requests_across_repeated_reads() {
    // Four pull requests never answer before the deadline, one for each read
    // worker; the other four answer whenever they are tried, with no per-round
    // slot limit, so a healthy read is never refused merely for starting after
    // the first wave. Every read starts answering 300 ms late inside the
    // 400 ms budget, so a read may manage only one wave of four answers:
    // stuck and healthy pull requests can alternate across reads instead of
    // every healthy one appearing on each read.
    let pace = Pace {
        start_delay: StdDuration::from_millis(300),
        answers_per_round: usize::MAX,
    };
    let (_root, runtime, ids, forge) =
        slow_review_fixture(8, 1, StdDuration::ZERO, &[1, 2, 3, 4], pace);
    let expected: BTreeSet<String> = ids.iter().cloned().collect();
    let healthy: BTreeSet<String> = ids[4..].iter().cloned().collect();
    let repo_root = runtime.base().paths().repo_root.clone();

    let mut healthy_observations: BTreeMap<String, usize> = BTreeMap::new();
    let mut observed_in_reads_3_to_5 = BTreeSet::new();
    orbit_core::app::run::with_review_read_budget_for_test(
        &repo_root,
        StdDuration::from_millis(400),
        || {
            for attempt in 1..=5 {
                forge.begin_round();
                let response = call(
                    &runtime,
                    json!({"kind": "review_delivery_stalled"}),
                    &session(McpCapability::Operator),
                );
                let items = response["items"].as_array().unwrap();
                let degraded = response["degraded"].as_array().unwrap();
                let read_now: BTreeSet<String> = items
                    .iter()
                    .map(|item| item["refs"]["task_id"].as_str().unwrap().to_owned())
                    .collect();
                for task_id in healthy.intersection(&read_now) {
                    *healthy_observations.entry(task_id.clone()).or_insert(0) += 1;
                }
                if attempt >= 3 {
                    observed_in_reads_3_to_5.extend(read_now.intersection(&healthy).cloned());
                }
                for entry in degraded {
                    assert_eq!(entry["kind"], "review_delivery_stalled", "{response}");
                    assert_eq!(entry["code"], "source_unavailable", "{response}");
                }
                for task_id in expected.difference(&read_now) {
                    assert!(
                        degraded.iter().any(|entry| {
                            entry["message"]
                                .as_str()
                                .is_some_and(|message| message.contains(task_id))
                        }),
                        "unread task {task_id} must be reported as unavailable, never as fine: {response}"
                    );
                }
                assert_eq!(
                    read_now.len() + degraded.len(),
                    expected.len(),
                    "every pull request must be either observed or reported unreadable: {response}"
                );
            }
        },
    );

    // Slow pacing can alternate stuck and healthy waves, so a healthy pull
    // request need not appear on every read. It must still be read again
    // after its first observation: at least twice across the five reads, and
    // again within reads 3..=5. An ordering that keeps never-observed stuck
    // pull requests ahead of observed healthy ones reaches each healthy pull
    // request only once, then starves it for the remaining reads.
    for task_id in &healthy {
        let observations = healthy_observations.get(task_id).copied().unwrap_or(0);
        assert!(
            observations >= 2,
            "healthy pull request {task_id} must be observed again after its first \
             observation across repeated reads, observed {observations} time(s): \
             {healthy_observations:?}"
        );
    }
    assert_eq!(
        observed_in_reads_3_to_5, healthy,
        "every healthy pull request must be observed again within reads 3..=5"
    );
}

crate::scenario_table!(
    stalled_review_delivery,
    stop_is_immediate_and_repair_or_a_merge_clears_it,
    standing_completion_hold_suppresses_automatic_handoff_retry,
    approved_completion_hold_surfaces_a_stopped_successor_until_a_later_hold,
    current_head_must_age_before_a_failing_check_or_conflict_is_reported,
    base_holds_are_immediate_and_bound_to_the_current_head,
    failed_delivery_clears_on_repaired_open_head,
    cancelled_delivery_before_review_is_listed_with_manual_next_step,
    cancelled_delivery_is_suppressed_by_active_work_review_draft_or_hold,
    twelve_slow_pull_requests_are_read_completely_within_the_existing_budget,
    repeated_reads_reach_every_pull_request_when_more_wait_than_fit_in_one_read,
    stuck_reads_do_not_starve_healthy_pull_requests_across_repeated_reads,
);
