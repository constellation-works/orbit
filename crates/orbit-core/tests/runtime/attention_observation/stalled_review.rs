use chrono::DateTime;
use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::runtime::task_pr_forge::{
    ForgePullRequest, ReviewDelivery, ReviewDeliveryHead, TaskPrForge,
};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{ExternalRef, TaskHistoryEntry};
use orbit_types::workflow::{
    CI_BASE_SUSPECT_EVENT, PR_AUTO_FIX_ADMITTED_EVENT, PR_AUTO_FIX_BASE_RED_EVENT, PrAutoFixBaseRed,
};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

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
        conflicting: false,
        failed_required_checks: vec!["Required check".into()],
        pending_required_checks: false,
        base_green: false,
        observed_at: at,
        pushed_at: Some(at - Duration::minutes(minutes_idle)),
        activity_at: Some(at - Duration::minutes(minutes_idle)),
    }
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
        conflicting: true,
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
        Some("codex".into()),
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

crate::scenario_table!(
    stalled_review_delivery,
    stop_is_immediate_and_repair_or_a_merge_clears_it,
    current_head_must_age_before_a_failing_check_or_conflict_is_reported,
    base_holds_are_immediate_and_bound_to_the_current_head,
    failed_delivery_clears_on_repaired_open_head,
);
