//! A task's terminal decision, or an operator's move back to backlog or
//! someday, closes its Orbit-authored PRs through the runtime's forge; a new
//! run, a failure handoff's hold and automation's own requeues do not.
//!
//! Each test injects a fake forge holding one repository's open PRs: the
//! task's stale delivery PR, its `[BLOCKED]` preservation PR, and PRs that
//! must never be touched (a human's PR on a lookalike branch, another task's
//! PR, a PR whose body does not name the task). The task then moves through
//! the public runtime surface, and the forge's recorded calls are the
//! evidence. The forge contract offers no branch deletion, so a closed PR's
//! branch always remains.

use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_core::runtime::task_pr_forge::{ForgePullRequest, TaskPrForge};
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_types::task::{ExternalRef, TaskStatus};
use orbit_types::workflow::JobRunState;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;
use tracing_subscriber::prelude::*;

const BOT: &str = "orbit-bot";

#[derive(Default)]
struct ForgeState {
    open: BTreeMap<u64, ForgePullRequest>,
    /// `(number, comment)` for every successful close, in order.
    closed: Vec<(u64, String)>,
    lookups: usize,
    login_lookups: usize,
    fail_list: bool,
    fail_login: bool,
    fail_close: Vec<u64>,
}

#[derive(Default, Clone)]
struct FakeForge(Arc<Mutex<ForgeState>>);

impl FakeForge {
    fn state(&self) -> std::sync::MutexGuard<'_, ForgeState> {
        self.0.lock().unwrap()
    }

    fn open_pr(&self, number: u64, head_branch: &str, body: &str, author: &str) {
        self.state().open.insert(
            number,
            ForgePullRequest {
                number,
                head_branch: head_branch.to_string(),
                body: body.to_string(),
                author: author.to_string(),
            },
        );
    }

    fn closed_numbers(&self) -> Vec<u64> {
        self.state()
            .closed
            .iter()
            .map(|(number, _)| *number)
            .collect()
    }

    fn comment_for(&self, number: u64) -> String {
        self.state()
            .closed
            .iter()
            .find(|(closed, _)| *closed == number)
            .map(|(_, comment)| comment.clone())
            .unwrap_or_else(|| panic!("pull request #{number} was not closed"))
    }

    fn still_open(&self) -> Vec<u64> {
        self.state().open.keys().copied().collect()
    }
}

impl TaskPrForge for FakeForge {
    fn open_pull_requests(&self, _repo_root: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        let mut state = self.state();
        state.lookups += 1;
        if state.fail_list {
            return Err(OrbitError::Execution("gh pr list failed: HTTP 502".into()));
        }
        Ok(state.open.values().cloned().collect())
    }

    fn authenticated_login(&self, _repo_root: &Path) -> Result<String, OrbitError> {
        let mut state = self.state();
        state.login_lookups += 1;
        if state.fail_login {
            return Err(OrbitError::Execution("gh api user failed: HTTP 401".into()));
        }
        Ok(BOT.to_string())
    }

    fn close_pull_request(
        &self,
        _repo_root: &Path,
        number: u64,
        comment: &str,
    ) -> Result<(), OrbitError> {
        let mut state = self.state();
        if state.fail_close.contains(&number) {
            return Err(OrbitError::Execution(format!(
                "gh pr close failed for #{number}: HTTP 503"
            )));
        }
        state.open.remove(&number);
        state.closed.push((number, comment.to_string()));
        Ok(())
    }
}

#[derive(Default)]
struct PrClosureWarnings(Arc<Mutex<Vec<String>>>);

impl<S: Subscriber> Layer<S> for PrClosureWarnings {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        if event.metadata().target() != "orbit.core.pr_closure"
            || *event.metadata().level() != tracing::Level::WARN
        {
            return;
        }
        let mut message = CapturedMessage::default();
        event.record(&mut message);
        if let Some(message) = message.0 {
            self.0.lock().unwrap().push(message);
        }
    }
}

#[derive(Default)]
struct CapturedMessage(Option<String>);

impl Visit for CapturedMessage {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = Some(format!("{value:?}"));
        }
    }
}

struct Fixture {
    _root: TempDir,
    runtime: Run,
    repo_root: std::path::PathBuf,
    forge: FakeForge,
}

impl Fixture {
    fn new() -> Self {
        Self::with_config(None)
    }

    fn with_config(workspace_config: Option<&str>) -> Self {
        let root =
            TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).expect("create tempdir");
        let global_root = root.path().join("global");
        let repo_root = root.path().join("repo");
        let workspace_root = repo_root.join(".orbit");
        std::fs::create_dir_all(&global_root).expect("create global root");
        std::fs::create_dir_all(&workspace_root).expect("create workspace root");
        if let Some(config) = workspace_config {
            std::fs::write(workspace_root.join("config.toml"), config).expect("write config");
        }
        let forge = FakeForge::default();
        let runtime = orbit_core::runtime::with_task_pr_forge(
            orbit_core::composition::from_roots(&global_root, &workspace_root)
                .expect("build test runtime"),
            Arc::new(forge.clone()),
        );
        Self {
            _root: root,
            runtime,
            repo_root,
            forge,
        }
    }

    /// A backlog task with a plan, so it can enter every status.
    fn add_task(&self, title: &str) -> String {
        let task = orbit_core::adapter::tool_execution::run_tool(
            &self.runtime,
            "orbit.task.add",
            json!({
                "title": title,
                "description": "Fixture task whose PRs the forge holds.",
                "acceptance_criteria": ["Its PRs are handled on terminal decisions."],
                "complexity": "low",
                "workspace": self.repo_root.to_string_lossy(),
                "type": "feature",
                "model": "codex"
            }),
        )
        .expect("add task");
        let id = task["id"].as_str().expect("task id").to_string();
        self.update(json!({ "id": id, "plan": "1. Deliver it.", "model": "codex" }));
        self.update(json!({ "id": id, "status": "backlog", "model": "codex" }));
        id
    }

    fn update(&self, input: Value) -> Value {
        orbit_core::adapter::tool_execution::run_tool(&self.runtime, "orbit.task.update", input)
            .expect("update task")
    }

    /// Record PRs on the task the way delivery automation does.
    fn record_prs(&self, task_id: &str, numbers: &[u64]) {
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .apply_task_automation_update(
                task_id,
                TaskAutomationUpdate {
                    external_refs: numbers
                        .iter()
                        .map(|number| ExternalRef::github_pr(number.to_string()).unwrap())
                        .collect(),
                    ..TaskAutomationUpdate::default()
                },
            )
            .expect("record PR refs");
    }

    fn move_to_review(&self, task_id: &str) {
        self.update(json!({ "id": task_id, "status": "in_progress", "model": "codex" }));
        self.update(json!({
            "id": task_id,
            "status": "review",
            "execution_summary": "Ready for approval.",
            "model": "codex"
        }));
    }

    /// The task's delivery PR and `[BLOCKED]` PR, plus the PRs no decision
    /// about this task may close.
    fn seed_forge(&self, task_id: &str, other_task_id: &str) {
        let body = format!("Delivers {task_id}.\n\nOrbit run jrun-1");
        self.forge
            .open_pr(11, &format!("orbit/{task_id}-aaaa1111"), &body, BOT);
        self.forge.open_pr(
            13,
            &format!("orbit/{task_id}-bbbb2222"),
            &format!("[BLOCKED] preservation for {task_id}"),
            BOT,
        );
        // A human's PR on a lookalike branch, naming the task.
        self.forge
            .open_pr(20, &format!("orbit/{task_id}-manual"), &body, "alice");
        // Another task's Orbit PR, mentioning this task in passing.
        self.forge.open_pr(
            21,
            &format!("orbit/{other_task_id}-cccc3333"),
            &format!("Delivers {other_task_id}; follows {task_id}."),
            BOT,
        );
        // An Orbit-branch PR whose body names only a longer lookalike ID.
        self.forge.open_pr(
            22,
            &format!("orbit/{task_id}-dddd4444"),
            &format!("Delivers {task_id}0."),
            BOT,
        );
    }
}

#[test]
fn landing_through_a_pr_closes_the_tasks_other_orbit_prs_naming_the_landing() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::landing_through_a_pr_closes_the_tasks_other_orbit_prs_naming_the_landing",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Lands through another PR");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[11, 13, 12]);
    fx.move_to_review(&task_id);

    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task_id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Done),
                status_note: Some(
                    "completion authorized by run jrun-9; delivered by pull request #12 merged as \
                     0123456789abcdef0123456789abcdef01234567"
                        .to_string(),
                ),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("complete the task");

    assert_eq!(
        task::get_task(fx.runtime.stored(), &task_id)
            .unwrap()
            .status,
        TaskStatus::Done
    );
    assert_eq!(
        fx.forge.closed_numbers(),
        vec![11, 13],
        "only this task's Orbit-authored PRs close"
    );
    for number in [11, 13] {
        let comment = fx.forge.comment_for(number);
        assert!(
            comment.contains("#12") && comment.contains("0123456789abcdef0123456789abcdef01234567"),
            "the comment names the landing PR and commit: {comment}"
        );
    }
    assert_eq!(
        fx.forge.still_open(),
        vec![20, 21, 22],
        "human, other-task and non-naming PRs stay open"
    );
}

#[test]
fn landing_through_a_commit_names_the_commit() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::landing_through_a_commit_names_the_commit",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Lands through a commit");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[13]);
    fx.move_to_review(&task_id);

    fx.update(json!({
        "id": task_id,
        "status": "done",
        "note": "already landed as fedcba9876543210fedcba9876543210fedcba98",
        "model": "codex"
    }));

    assert_eq!(fx.forge.closed_numbers(), vec![11, 13]);
    assert!(
        fx.forge
            .comment_for(13)
            .contains("fedcba9876543210fedcba9876543210fedcba98"),
        "the comment names the landing commit"
    );
}

#[test]
fn rejecting_closes_the_tasks_orbit_prs_with_the_state_and_reason() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::rejecting_closes_the_tasks_orbit_prs_with_the_state_and_reason",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Rejected task");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[11, 13]);
    fx.move_to_review(&task_id);

    task::reject_task(
        fx.runtime.host(),
        &task_id,
        "superseded by a redesign".to_string(),
        None,
    )
    .expect("reject the task");

    assert_eq!(fx.forge.closed_numbers(), vec![11, 13]);
    let comment = fx.forge.comment_for(13);
    assert!(
        comment.contains("rejected") && comment.contains("superseded by a redesign"),
        "the comment names the state and the reason: {comment}"
    );
    assert_eq!(fx.forge.still_open(), vec![20, 21, 22]);
}

#[test]
fn archiving_closes_the_tasks_orbit_prs_naming_the_state() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::archiving_closes_the_tasks_orbit_prs_naming_the_state",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Archived task");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[13]);

    task::archive_task_as_operator(&fx.runtime, &task_id, false).expect("archive the task");

    assert_eq!(fx.forge.closed_numbers(), vec![11, 13]);
    assert!(fx.forge.comment_for(11).contains("archived"));
}

#[test]
fn archiving_a_done_task_keeps_the_pr_its_approval_left_open() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::archiving_a_done_task_keeps_the_pr_its_approval_left_open",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Approved, then archived before its PR merged");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[13, 11]);
    fx.move_to_review(&task_id);
    task::approve_task(&fx.runtime, &task_id, None, None).expect("approve the review");
    assert_eq!(fx.forge.closed_numbers(), vec![13]);

    task::archive_task_as_operator(&fx.runtime, &task_id, false).expect("archive the task");

    assert_eq!(
        task::get_task(fx.runtime.stored(), &task_id)
            .unwrap()
            .status,
        TaskStatus::Archived
    );
    assert_eq!(
        fx.forge.closed_numbers(),
        vec![13],
        "archiving a done task closes nothing further"
    );
    assert!(
        fx.forge.still_open().contains(&11),
        "the reviewed PR stays open for the operator to merge"
    );
}

#[test]
fn a_new_run_leaves_blocked_prs_open() {
    if !super::dispatch_admission::isolated("task_pr_closure::a_new_run_leaves_blocked_prs_open") {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Blocked then re-run");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[13]);
    fx.update(json!({ "id": task_id, "status": "in_progress", "model": "codex" }));
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task_id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                status_note: Some("failure handoff published PR #13".to_string()),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("block the task");
    fx.update(json!({ "id": task_id, "status": "backlog", "model": "codex" }));

    task::start_task(&fx.runtime, &task_id, None, None).expect("start a new run");

    assert_eq!(
        task::get_task(fx.runtime.stored(), &task_id)
            .unwrap()
            .status,
        TaskStatus::InProgress
    );
    assert!(fx.forge.closed_numbers().is_empty());
    assert_eq!(
        fx.forge.state().lookups,
        0,
        "no forge call before a terminal decision"
    );
    assert!(fx.forge.still_open().contains(&13));
}

#[test]
fn forge_errors_are_warnings_and_never_fail_the_transition() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::forge_errors_are_warnings_and_never_fail_the_transition",
    ) {
        return;
    }
    let fx = Fixture::new();
    let listed = fx.add_task("Lookup fails");
    let closing = fx.add_task("One close fails");
    fx.seed_forge(&closing, &listed);
    fx.record_prs(&listed, &[30]);
    fx.record_prs(&closing, &[11, 13]);

    fx.forge.state().fail_list = true;
    task::archive_task_as_operator(&fx.runtime, &listed, false)
        .expect("a failed PR lookup does not fail the archive");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &listed).unwrap().status,
        TaskStatus::Archived
    );

    fx.forge.state().fail_list = false;
    fx.forge.state().fail_close = vec![11];
    task::reject_task(
        fx.runtime.host(),
        &closing,
        "no longer needed".to_string(),
        None,
    )
    .expect("a failed close does not fail the rejection");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &closing)
            .unwrap()
            .status,
        TaskStatus::Rejected
    );
    assert_eq!(
        fx.forge.closed_numbers(),
        vec![13],
        "the other PR still closes"
    );
}

#[test]
fn pr_closure_warnings_name_the_requeue_or_terminal_decision() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::pr_closure_warnings_name_the_requeue_or_terminal_decision",
    ) {
        return;
    }
    let fx = Fixture::new();
    let requeued = fx.add_task("Requeue warning");
    let terminal = fx.add_task("Terminal warning");
    fx.record_prs(&requeued, &[11]);
    fx.record_prs(&terminal, &[13]);
    fx.move_to_review(&requeued);

    fx.forge.state().fail_list = true;
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(PrClosureWarnings(Arc::clone(&warnings)));
    tracing::subscriber::with_default(subscriber, || {
        fx.update(json!({
            "id": requeued,
            "status": "backlog",
            "note": "try again",
            "model": "codex"
        }));
        task::archive_task_as_operator(&fx.runtime, &terminal, false)
            .expect("a failed PR lookup does not fail the archive");
    });

    let warnings = warnings.lock().unwrap();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings.iter().any(|message| {
            message.contains("after the task's requeue") && !message.contains("terminal decision")
        }),
        "{warnings:?}"
    );
    assert!(
        warnings
            .iter()
            .any(|message| message.contains("after the task's terminal decision")),
        "{warnings:?}"
    );
}

#[test]
fn configured_delivery_authors_replace_the_forge_login() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::configured_delivery_authors_replace_the_forge_login",
    ) {
        return;
    }
    let fx = Fixture::with_config(Some("[pr]\ndelivery_authors = [\"Orbit-Bot\"]\n"));
    let task_id = fx.add_task("Configured identity");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[13]);
    fx.forge.state().fail_login = true;

    task::archive_task_as_operator(&fx.runtime, &task_id, false).expect("archive the task");

    assert_eq!(fx.forge.closed_numbers(), vec![11, 13]);
    assert_eq!(fx.forge.state().login_lookups, 0);
}

#[test]
fn an_operator_requeue_closes_the_tasks_undelivered_orbit_prs() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::an_operator_requeue_closes_the_tasks_undelivered_orbit_prs",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Sent back from review");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[11, 13]);
    fx.move_to_review(&task_id);

    fx.update(json!({
        "id": task_id,
        "status": "backlog",
        "note": "needs a different approach",
        "model": "codex"
    }));

    assert_eq!(fx.forge.closed_numbers(), vec![11, 13]);
    assert_eq!(
        fx.forge.still_open(),
        vec![20, 21, 22],
        "human, other-task and non-naming PRs stay open"
    );

    // A PR opened since, which nothing delivers once the task is shelved.
    fx.forge.open_pr(
        14,
        &format!("orbit/{task_id}-eeee5555"),
        &format!("Delivers {task_id}."),
        BOT,
    );
    fx.update(json!({ "id": task_id, "status": "someday", "model": "codex" }));
    assert_eq!(fx.forge.closed_numbers(), vec![11, 13, 14]);
}

#[test]
fn leaving_blocked_keeps_the_failure_handoff_pr_until_its_candidate_is_discarded() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::leaving_blocked_keeps_the_failure_handoff_pr_until_its_candidate_is_discarded",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Blocked with a handoff PR");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[13]);
    let block = |fx: &Fixture| {
        fx.update(json!({ "id": task_id, "status": "in_progress", "model": "codex" }));
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &task_id,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Blocked),
                    status_note: Some("failure handoff published PR #13".to_string()),
                    ..TaskAutomationUpdate::default()
                },
            )
            .expect("block the task");
    };

    block(&fx);
    fx.update(json!({ "id": task_id, "status": "backlog", "model": "codex" }));
    assert!(
        fx.forge.closed_numbers().is_empty(),
        "the next run resumes the handoff's candidate through its PR"
    );

    block(&fx);
    task::update_task_with_identity(
        &fx.runtime,
        &task_id,
        orbit_core::app::task::TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            discard_candidate: true,
            ..Default::default()
        },
        None,
        Some("codex".to_string()),
    )
    .expect("requeue discarding the candidate");
    assert_eq!(
        fx.forge.closed_numbers(),
        vec![11, 13],
        "a discarded candidate's PRs are closed"
    );
}

#[test]
fn automation_requeues_close_nothing() {
    if !super::dispatch_admission::isolated("task_pr_closure::automation_requeues_close_nothing") {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Held by automation");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[11]);
    fx.update(json!({ "id": task_id, "status": "in_progress", "model": "codex" }));

    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task_id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Backlog),
                status_note: Some("requeued for the next run".to_string()),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("requeue the task");

    assert_eq!(
        task::get_task(fx.runtime.stored(), &task_id)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
    assert!(fx.forge.closed_numbers().is_empty());
    assert_eq!(fx.forge.state().lookups, 0);
}

#[test]
fn a_shelved_failure_handoff_pr_stays_open_across_later_shelf_moves() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::a_shelved_failure_handoff_pr_stays_open_across_later_shelf_moves",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Blocked, then shelved twice");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[13]);
    fx.update(json!({ "id": task_id, "status": "in_progress", "model": "codex" }));
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task_id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                status_note: Some("failure handoff published PR #13".to_string()),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("block the task");

    for status in ["backlog", "someday", "backlog", "someday"] {
        fx.update(json!({ "id": task_id, "status": status, "model": "codex" }));
    }

    assert!(
        fx.forge.closed_numbers().is_empty(),
        "the next run still resumes the handoff's candidate"
    );
}

#[test]
fn a_requeue_while_the_tasks_run_is_live_closes_nothing() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::a_requeue_while_the_tasks_run_is_live_closes_nothing",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Requeued under a live run");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[11]);
    fx.move_to_review(&task_id);
    let jobs = orbit_core::runtime::JobRuns::shared(
        fx.runtime.stored().sqlite_store().unwrap(),
        fx.runtime.base().workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run(
            "task_pr_pipeline",
            1,
            chrono::Utc::now(),
            Some(json!({ "task_ids": [task_id] })),
            None,
        )
        .unwrap();
    jobs.mark_job_run_running(&run.run_id, chrono::Utc::now(), std::process::id())
        .unwrap();
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task_id,
            TaskAutomationUpdate {
                job_run_id: Some(run.run_id.clone()),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("bind the run");

    // Force does not authenticate an unbound publication. Refuse atomically,
    // then exercise the live-PR closure guard through the explicit discard.
    let operator = orbit_core::runtime::with_actor(
        fx.runtime.clone(),
        orbit_core::runtime::context::ActorIdentity::human("human:operator"),
    );
    let before = task::get_task(fx.runtime.stored(), &task_id).unwrap();
    let history = task::get_task_history(fx.runtime.stored(), &task_id).unwrap();
    task::force_update_task_with_identity(
        &operator,
        &task_id,
        orbit_core::app::task::TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
        None,
        None,
    )
    .expect_err("force cannot bypass publication authentication");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &task_id).unwrap(),
        before
    );
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &task_id).unwrap(),
        history
    );
    task::force_update_task_with_identity(
        &operator,
        &task_id,
        orbit_core::app::task::TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            discard_candidate: true,
            ..Default::default()
        },
        None,
        None,
    )
    .expect("force requeue under the live run");

    assert!(
        fx.forge.closed_numbers().is_empty(),
        "a live leaf may still be landing the PR"
    );
}

#[test]
fn a_requeue_while_a_resumed_retry_is_live_closes_nothing() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::a_requeue_while_a_resumed_retry_is_live_closes_nothing",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Requeued under a resumed retry");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[11]);
    fx.move_to_review(&task_id);
    let jobs = orbit_core::runtime::JobRuns::shared(
        fx.runtime.stored().sqlite_store().unwrap(),
        fx.runtime.base().workspace_id().unwrap(),
    );
    let source = jobs
        .insert_job_run(
            "task_pr_pipeline",
            1,
            chrono::Utc::now(),
            Some(json!({ "task_ids": [task_id] })),
            None,
        )
        .unwrap();
    assert!(
        jobs.finalize_job_run(
            &source.run_id,
            JobRunState::Interrupted,
            chrono::Utc::now(),
            None,
        )
        .unwrap(),
        "the source run the task stays bound to is terminal"
    );
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task_id,
            TaskAutomationUpdate {
                job_run_id: Some(source.run_id.clone()),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("bind the interrupted source");
    let retry = jobs
        .insert_job_run(
            "task_pr_pipeline",
            2,
            chrono::Utc::now(),
            Some(json!({ "task_ids": [task_id] })),
            Some(source.run_id.clone()),
        )
        .unwrap();
    jobs.mark_job_run_running(&retry.run_id, chrono::Utc::now(), std::process::id())
        .unwrap();
    assert_eq!(
        retry.retry_source_run_id.as_deref(),
        Some(source.run_id.as_str())
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &task_id)
            .unwrap()
            .job_run_id
            .as_deref(),
        Some(source.run_id.as_str()),
        "resume leaves the task bound to the terminal source"
    );

    // Force does not authenticate an unbound publication. Refuse atomically,
    // then exercise the live-PR closure guard through the explicit discard.
    let operator = orbit_core::runtime::with_actor(
        fx.runtime.clone(),
        orbit_core::runtime::context::ActorIdentity::human("human:operator"),
    );
    let before = task::get_task(fx.runtime.stored(), &task_id).unwrap();
    let history = task::get_task_history(fx.runtime.stored(), &task_id).unwrap();
    task::force_update_task_with_identity(
        &operator,
        &task_id,
        orbit_core::app::task::TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
        None,
        None,
    )
    .expect_err("force cannot bypass publication authentication");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &task_id).unwrap(),
        before
    );
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &task_id).unwrap(),
        history
    );
    task::force_update_task_with_identity(
        &operator,
        &task_id,
        orbit_core::app::task::TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            discard_candidate: true,
            ..Default::default()
        },
        None,
        None,
    )
    .expect("force requeue under the live run");

    assert_eq!(
        task::get_task(fx.runtime.stored(), &task_id)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
    assert!(
        fx.forge.closed_numbers().is_empty(),
        "a live retry may still be landing the PR"
    );
    assert!(
        fx.forge.still_open().contains(&11),
        "the landing PR stays open"
    );
}

#[test]
fn leaving_a_terminal_status_or_unshelving_closes_nothing() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::leaving_a_terminal_status_or_unshelving_closes_nothing",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Done, then forced back");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[13, 11]);
    fx.move_to_review(&task_id);
    task::approve_task(&fx.runtime, &task_id, None, None).expect("approve the review");
    assert_eq!(fx.forge.closed_numbers(), vec![13], "the landing #11 stays");

    task::force_update_task_with_identity(
        &fx.runtime,
        &task_id,
        orbit_core::app::task::TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("force the task back to the backlog");
    assert_eq!(
        fx.forge.closed_numbers(),
        vec![13],
        "the landing the done transition kept stays open"
    );

    // Un-shelving puts nothing away, so it closes nothing either.
    let shelved = fx.add_task("Shelved, then unshelved");
    fx.update(json!({ "id": shelved, "status": "someday", "model": "codex" }));
    fx.forge.open_pr(
        40,
        &format!("orbit/{shelved}-ffff6666"),
        &format!("Delivers {shelved}."),
        BOT,
    );
    fx.record_prs(&shelved, &[40]);
    fx.update(json!({ "id": shelved, "status": "backlog", "model": "codex" }));
    assert!(fx.forge.still_open().contains(&40));
}

/// A body published from a repository template that has no task placeholder
/// still closes on a terminal decision, because of the generated identity
/// comment. A human author, another branch, a body with no task token and a
/// longer lookalike id stay open.
#[test]
fn a_template_body_without_a_task_placeholder_still_closes_on_terminal() {
    if !super::dispatch_admission::isolated(
        "task_pr_closure::a_template_body_without_a_task_placeholder_still_closes_on_terminal",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Fix the widget");
    let other = fx.add_task("Unrelated task");
    let identity = format!("<!-- orbit-delivery-task: {task_id} -->");
    let body = format!("## Summary\n\nFix the widget\n\n{identity}");
    fx.forge
        .open_pr(11, &format!("orbit/{task_id}-0123abcd"), &body, BOT);
    fx.forge
        .open_pr(20, &format!("orbit/{task_id}-aaaaaaaa"), &body, "alice");
    fx.forge
        .open_pr(21, &format!("orbit/{other}-cccccccc"), &body, BOT);
    fx.forge.open_pr(
        22,
        &format!("orbit/{task_id}-dddddddd"),
        "## Summary\n\nFix the widget",
        BOT,
    );
    fx.forge.open_pr(
        23,
        &format!("orbit/{task_id}-eeeeeeee"),
        &format!("## Summary\n\nFix the widget\n\n<!-- orbit-delivery-task: {task_id}0 -->"),
        BOT,
    );
    fx.forge
        .open_pr(24, &format!("orbit/{task_id}0-ffffffff"), &body, BOT);
    fx.record_prs(&task_id, &[11]);
    fx.move_to_review(&task_id);

    task::reject_task(
        fx.runtime.host(),
        &task_id,
        "superseded by a redesign".to_string(),
        None,
    )
    .expect("reject the task");

    assert_eq!(fx.forge.closed_numbers(), vec![11]);
    assert!(
        fx.forge.comment_for(11).contains("rejected"),
        "the comment names the terminal state"
    );
    assert_eq!(
        fx.forge.still_open(),
        vec![20, 21, 22, 23, 24],
        "author, branch and whole-token checks still hold"
    );
}

crate::scenario_table!(
    sibling_delivery_contract,
    landing_does_not_close_a_sibling_delivery_named_in_an_external_ref
);

fn landing_does_not_close_a_sibling_delivery_named_in_an_external_ref() {
    let fx = Fixture::with_config(Some(
        "[branch]\nname_template = 'feature/{{ext.jira}}-{{task_id}}-{{hash}}'\n",
    ));
    let sibling = fx.add_task("Landing task");
    let owner = fx.add_task("Still delivering");
    let body = format!("Delivers {owner}; follows {sibling}.");
    fx.forge.open_pr(
        11,
        &format!("feature/X-{sibling}-{sibling}-0123abcd"),
        &body,
        BOT,
    );
    fx.forge.open_pr(
        12,
        &format!("feature/X-{sibling}-{owner}-0123abcd"),
        &body,
        BOT,
    );
    fx.record_prs(&sibling, &[11, 13]);
    fx.move_to_review(&sibling);
    fx.update(json!({
        "id": sibling, "status": "done", "model": "codex",
        "note": "delivered by pull request #13 merged as 0123456789abcdef0123456789abcdef01234567"
    }));
    assert_eq!(fx.forge.closed_numbers(), vec![11]);
    assert_eq!(fx.forge.still_open(), vec![12]);
    assert_eq!(
        task::get_task(fx.runtime.stored(), &owner).unwrap().status,
        TaskStatus::Backlog
    );
}

/// A requeue made through an audited call closes the task's PRs as steps
/// of that call, each recorded before the forge is asked and settled by its
/// answer. A close the forge failed has no receipt: the call stays listed
/// with it, so the operator can check that PR.
#[test]
fn a_reserved_calls_pr_closes_are_its_steps_and_a_failed_close_stays_unknown() {
    use orbit_store::contract::AuditStepOutcome;

    if !super::dispatch_admission::isolated(
        "task_pr_closure::a_reserved_calls_pr_closes_are_its_steps_and_a_failed_close_stays_unknown",
    ) {
        return;
    }
    let fx = Fixture::new();
    let task_id = fx.add_task("Sent back through an audited call");
    let other = fx.add_task("Unrelated task");
    fx.seed_forge(&task_id, &other);
    fx.record_prs(&task_id, &[11, 13]);
    fx.move_to_review(&task_id);
    fx.forge.state().fail_close = vec![13];

    orbit_core::adapter::command::execute_tool_command(
        &fx.runtime,
        "orbit.task.update",
        json!({
            "id": task_id,
            "status": "backlog",
            "note": "needs a different approach",
            "model": "codex"
        }),
        None,
        Some("codex".into()),
    )
    .expect("a failed close does not fail the requeue");
    assert_eq!(fx.forge.closed_numbers(), vec![11]);

    let held = fx
        .runtime
        .stored()
        .calls_held_by_unknown_steps()
        .expect("calls held by unknown steps");
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(
        held[0].event.tool_name.as_deref(),
        Some("orbit.task.update")
    );
    let closes: Vec<_> = held[0]
        .steps
        .iter()
        .filter(|step| step.kind == "pull_request_close")
        .map(|step| {
            (
                step.target.clone().unwrap_or_default(),
                step.outcome,
                step.receipt.clone(),
            )
        })
        .collect();
    let repo = fx.repo_root.display();
    assert_eq!(
        closes,
        [
            (
                format!("pull request #11 in {repo}"),
                AuditStepOutcome::Committed,
                Some("the forge answered closed".to_string()),
            ),
            (
                format!("pull request #13 in {repo}"),
                AuditStepOutcome::Prepared,
                None,
            ),
        ]
    );
}
