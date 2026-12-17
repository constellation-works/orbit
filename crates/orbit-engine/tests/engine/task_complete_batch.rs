//! Batch `task_complete` must validate every task before completing any.
//!
//! Regression for ORB-17622: a `[review, proposed]` batch previously moved
//! the review task to `done` before refusing the proposed task, leaving a
//! partial completion behind a failed result.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::test_support::impl_test_host;
use orbit_engine::test_support::task_complete;
use orbit_engine::{TaskActivityUpdate, TaskAutomationUpdate};
use orbit_types::task::{Task, TaskHistoryEntry, TaskPriority, TaskStatus, TaskType};
use orbit_types::workflow::{UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_REPORTED_EVENT};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Mutex;

const RUN_ID: &str = "task-complete-batch-run";

const UNMET_REPORT: &str = concat!(
    r#"{"run_id":"impl-run","criteria":"#,
    r#"[{"criterion":2,"status":"partial","reason":"two hosts could not be read"}]}"#,
);

struct BatchHost {
    tasks: Mutex<BTreeMap<String, Task>>,
    owed: Mutex<BTreeMap<String, Vec<usize>>>,
    history: Mutex<BTreeMap<String, Vec<TaskHistoryEntry>>>,
    comments: Mutex<Vec<String>>,
}

impl BatchHost {
    fn new(tasks: Vec<Task>) -> Self {
        Self {
            tasks: Mutex::new(
                tasks
                    .into_iter()
                    .map(|task| (task.id.clone(), task))
                    .collect(),
            ),
            owed: Mutex::new(BTreeMap::new()),
            history: Mutex::new(BTreeMap::new()),
            comments: Mutex::new(Vec::new()),
        }
    }

    fn with_owed(tasks: Vec<Task>, owed: &[(&str, Vec<usize>)]) -> Self {
        let host = Self::new(tasks);
        *host.owed.lock().expect("owed") = owed
            .iter()
            .map(|(id, criteria)| (id.to_string(), criteria.clone()))
            .collect();
        host
    }

    /// Record the implementer's current unmet-criteria report for `id`; a
    /// `note` that is not a report's JSON makes the report unreadable.
    fn report_unmet(&self, id: &str, note: &str) {
        self.history
            .lock()
            .expect("history")
            .entry(id.to_string())
            .or_default()
            .push(
                TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_REPORTED_EVENT)
                    .with_note(Some(note.to_string())),
            );
    }

    fn held_entries(&self, id: &str) -> Vec<TaskHistoryEntry> {
        self.history
            .lock()
            .expect("history")
            .get(id)
            .map(|entries| {
                entries
                    .iter()
                    .filter(|entry| entry.event == UNMET_CRITERIA_HELD_EVENT)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    fn status(&self, id: &str) -> TaskStatus {
        self.tasks.lock().expect("tasks")[id].status
    }
}

impl_test_host! {
    impl HostEnvironment for BatchHost {
        fn outstanding_owed_criteria(
            &self,
            task_id: &str,
            _run_id: Option<&str>,
        ) -> Result<Vec<usize>, OrbitError> {
            Ok(self
                .owed
                .lock()
                .expect("owed")
                .get(task_id)
                .cloned()
                .unwrap_or_default())
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for BatchHost {} }

impl_test_host! {
    impl RunLifecycle for BatchHost {
        fn get_task(&self, task_id: &str) -> Result<Task, OrbitError> {
            self.tasks
                .lock()
                .expect("tasks")
                .get(task_id)
                .cloned()
                .ok_or_else(|| OrbitError::Execution(format!("unknown task '{task_id}'")))
        }

        fn get_task_history(&self, task_id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            Ok(self
                .history
                .lock()
                .expect("history")
                .get(task_id)
                .cloned()
                .unwrap_or_default())
        }

        fn apply_task_automation_update(
            &self,
            task_id: &str,
            update: TaskAutomationUpdate,
        ) -> Result<(), OrbitError> {
            self.comments
                .lock()
                .expect("comments")
                .extend(update.append_comments.into_iter().map(|comment| comment.message));
            self.history
                .lock()
                .expect("history")
                .entry(task_id.to_string())
                .or_default()
                .extend(update.append_history);
            Ok(())
        }

        fn update_task_from_activity(
            &self,
            task_id: &str,
            update: TaskActivityUpdate,
        ) -> Result<Task, OrbitError> {
            let mut tasks = self.tasks.lock().expect("tasks");
            let task = tasks
                .get_mut(task_id)
                .ok_or_else(|| OrbitError::Execution(format!("unknown task '{task_id}'")))?;
            if task.status != update.expected_status {
                return Err(OrbitError::Execution(format!(
                    "task '{task_id}' status changed from {} to {}",
                    update.expected_status, task.status
                )));
            }
            task.status = update.status;
            Ok(task.clone())
        }
    }
}

fn task(id: &str, status: TaskStatus) -> Task {
    let now = Utc::now();
    Task {
        granted_tools: Vec::new(),
        requires_labels: Vec::new(),
        job_run_machine: None,
        id: id.to_string(),
        title: format!("Task {id}"),
        description: String::new(),
        acceptance_criteria: Vec::new(),
        tags: Vec::new(),
        required_tools: Vec::new(),
        plan: String::new(),
        execution_summary: String::new(),
        context_files: Vec::new(),
        created_by: None,
        planned_by: None,
        implemented_by: None,
        status,
        priority: TaskPriority::Medium,
        complexity: None,
        task_type: TaskType::Chore,
        pr_status: None,
        external_refs: Vec::new(),
        relations: Vec::new(),
        job_run_id: Some(RUN_ID.to_string()),
        crew: None,
        crew_source: None,
        orchestrator: None,
        orchestrator_model: None,
        orchestrator_model_source: None,
        created_by_model: None,
        origin: None,
        rule_fingerprint: None,
        created_at: now,
        updated_at: now,
        context_creation_sealed_at: None,
        hold: None,
        not_before: None,
    }
}

fn complete(host: &BatchHost, task_ids: &[&str]) -> Result<Value, OrbitError> {
    task_complete(
        host,
        &json!({
            "run_id": RUN_ID,
            "task_ids": task_ids,
        }),
    )
}

#[test]
fn a_batch_with_a_non_review_task_fails_without_changing_any_status() {
    let host = BatchHost::new(vec![
        task("T-review", TaskStatus::Review),
        task("T-proposed", TaskStatus::Proposed),
    ]);

    let error = complete(&host, &["T-review", "T-proposed"])
        .expect_err("a proposed task must refuse the whole batch");

    assert!(
        error.to_string().contains("T-proposed"),
        "the refusal names the non-review task: {error}"
    );
    assert_eq!(
        host.status("T-review"),
        TaskStatus::Review,
        "the first task must remain in review when a later task refuses the batch"
    );
    assert_eq!(host.status("T-proposed"), TaskStatus::Proposed);
}

#[test]
fn a_valid_all_review_batch_completes_every_task() {
    let host = BatchHost::new(vec![
        task("T-one", TaskStatus::Review),
        task("T-two", TaskStatus::Review),
    ]);

    let output = complete(&host, &["T-one", "T-two"]).expect("all-review batch completes");

    assert_eq!(output["completed_task_ids"], json!(["T-one", "T-two"]));
    assert_eq!(host.status("T-one"), TaskStatus::Done);
    assert_eq!(host.status("T-two"), TaskStatus::Done);
}

#[test]
fn a_batch_with_an_owed_review_task_completes_only_the_unowed_tasks() {
    let host = BatchHost::with_owed(
        vec![
            task("T-owed", TaskStatus::Review),
            task("T-ready", TaskStatus::Review),
        ],
        &[("T-owed", vec![0])],
    );

    let output = complete(&host, &["T-owed", "T-ready"]).expect("owed tasks are skipped");

    assert_eq!(output["completed_task_ids"], json!(["T-ready"]));
    assert_eq!(output["owed_task_ids"], json!(["T-owed"]));
    assert_eq!(host.status("T-owed"), TaskStatus::Review);
    assert_eq!(host.status("T-ready"), TaskStatus::Done);
}

#[test]
fn an_owed_task_that_also_reports_an_unmet_criterion_records_one_hold() {
    let host = BatchHost::with_owed(
        vec![
            task("T-both", TaskStatus::Review),
            task("T-owed", TaskStatus::Review),
            task("T-unmet", TaskStatus::Review),
            task("T-ready", TaskStatus::Review),
        ],
        &[("T-both", vec![0]), ("T-owed", vec![0])],
    );
    host.report_unmet("T-both", UNMET_REPORT);
    host.report_unmet("T-unmet", UNMET_REPORT);

    let output = complete(&host, &["T-both", "T-owed", "T-unmet", "T-ready"])
        .expect("held tasks stay in review");
    // A repeated run records nothing a second time.
    complete(&host, &["T-both"]).expect("a resumed run is idempotent");

    assert_eq!(output["completed_task_ids"], json!(["T-ready"]));
    assert_eq!(output["owed_task_ids"], json!(["T-both", "T-owed"]));
    assert_eq!(
        output["unmet_criteria_task_ids"],
        json!(["T-both", "T-unmet"])
    );
    for id in ["T-both", "T-owed", "T-unmet"] {
        assert_eq!(host.status(id), TaskStatus::Review, "{id}");
    }
    assert_eq!(host.status("T-ready"), TaskStatus::Done);
    assert_eq!(host.held_entries("T-both").len(), 1);
    assert_eq!(host.held_entries("T-unmet").len(), 1);
    assert!(host.held_entries("T-owed").is_empty());
    let comments = host.comments.lock().expect("comments");
    assert_eq!(
        comments
            .iter()
            .filter(|comment| comment.contains("criterion 2 partial"))
            .count(),
        2,
        "one hold comment per unmet task: {comments:?}"
    );
}

#[test]
fn an_owed_task_with_an_unreadable_unmet_report_is_held_too() {
    let host = BatchHost::with_owed(
        vec![task("T-both", TaskStatus::Review)],
        &[("T-both", vec![0])],
    );
    host.report_unmet("T-both", "not json");

    let output = complete(&host, &["T-both"]).expect("held task stays in review");

    assert_eq!(output["owed_task_ids"], json!(["T-both"]));
    assert_eq!(output["unmet_criteria_task_ids"], json!(["T-both"]));
    assert_eq!(host.status("T-both"), TaskStatus::Review);
    assert_eq!(host.held_entries("T-both").len(), 1);
    assert!(
        host.comments
            .lock()
            .expect("comments")
            .iter()
            .any(|comment| comment.contains("unreadable"))
    );
}
