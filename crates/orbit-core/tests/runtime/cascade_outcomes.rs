//! [ORB-15202] What a leaf's unsuccessful outcome means to the gate and auto
//! parents that wait on it.
//!
//! A required check red on the base and a before-landing review refusal that
//! awaits a recorded decision end the run `held`, not `failed`. A cancelled
//! child ends a parent that only waited on it `cancelled`. A parent that
//! fails because a child did records that leaf as a typed `root_cause`, so a
//! failed-run listing folds the chain into one incident.
//!
//! Each run executes one `pipeline_success_guard` step through the detached
//! worker, the step a gate's `require_child_success` and an auto pipeline's
//! `require_gate_success` run, over a child result named in its input.

use chrono::Utc;
use orbit_core::app::run::{fold_run_incidents, job_run_to_json};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::OrbitRuntime;
use orbit_engine::Dispatch;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::contract::JobRunStepParams;
use orbit_types::task::{TaskComplexity, TaskStatus, TaskType};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::{
    BASELINE_RED_HOLD_EVENT, BaselineRedHold, JobRun, JobRunState, JobTargetType, PipelineState,
    REVIEW_LANDING_DECISION_PENDING, RunRootCause,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

const JOB: &str = "cascade_fixture";

struct Fixture {
    _root: TempDir,
    runtime: OrbitRuntime,
    repo: PathBuf,
    jobs: Arc<JobRuns>,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("global");
        let repo = root.path().join("repo");
        let jobs_dir = global.join("resources/jobs");
        std::fs::create_dir_all(&jobs_dir).unwrap();
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        std::fs::write(
            repo.join(".orbit/config.toml"),
            "[workflow]\ndefault_crew = \"fixture\"\n\n\
             [crews.fixture]\nprovider = \"codex\"\nmodel = \"fixture-model\"\n",
        )
        .unwrap();
        std::fs::write(
            jobs_dir.join(format!("{JOB}.yaml")),
            serde_json::to_string(&json!({
                "schemaVersion": 2, "kind": "Job",
                "metadata": {"name": JOB},
                "spec": {"state": "enabled", "steps": [{
                    "id": "require_child_success",
                    "spec": {
                        "type": "deterministic",
                        "action": "pipeline_success_guard",
                        "config": {},
                    },
                    "default_input": {
                        "context": "fixture child run",
                        "results": "{{ input.results }}",
                    },
                }]}
            }))
            .unwrap(),
        )
        .unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.sqlite_store().unwrap(),
            runtime.workspace_id().unwrap(),
        );
        Self {
            _root: root,
            runtime,
            repo,
            jobs,
        }
    }

    /// A queued run of the fixture job over `input`.
    fn queued(&self, input: Value) -> String {
        let run = self
            .jobs
            .insert_job_run(JOB, 1, Utc::now(), Some(input.clone()), None)
            .unwrap();
        self.jobs
            .write_run_state(
                &run.run_id,
                &PipelineState::new(run.run_id.clone(), run.job_id, input),
            )
            .unwrap();
        run.run_id
    }

    /// Run a queued run's worker to its terminal state.
    fn execute(&self, run_id: &str) -> JobRun {
        // The worker reports an unsuccessful run as an error; the stored run
        // is what callers read.
        let _ = orbit_core::app::run::execute_pipeline_run_worker(self.runtime.run(), run_id);
        self.stored(run_id)
    }

    /// Queue and execute a run whose guard checks `results`.
    fn guard(&self, task: Option<&str>, results: Value) -> JobRun {
        let mut input = json!({ "results": results });
        if let Some(task) = task {
            input["task_ids"] = json!([task]);
        }
        let run_id = self.queued(input);
        self.execute(&run_id)
    }

    fn stored(&self, run_id: &str) -> JobRun {
        self.jobs.get_job_run(run_id).unwrap().unwrap()
    }

    fn state(&self, run_id: &str) -> PipelineState {
        self.jobs.read_run_state(run_id).unwrap().unwrap()
    }

    /// Seed the durable boundary as a failed validation step would record it.
    fn failed_leaf(&self, task: &str, code: Option<&str>, message: &str) -> JobRun {
        let run_id = self.queued(json!({"task_ids": [task]}));
        self.jobs
            .mark_job_run_running(&run_id, Utc::now(), std::process::id())
            .unwrap();
        self.jobs
            .complete_job_run_step(
                &run_id,
                &JobRunStepParams {
                    lock_wait_ms: None,
                    step_index: 0,
                    target_type: JobTargetType::Activity,
                    target_id: "validate".to_string(),
                    started_at: Utc::now(),
                    finished_at: Utc::now(),
                    duration_ms: Some(1),
                    exit_code: Some(3),
                    agent_response_json: None,
                    state: JobRunState::Failed,
                    error_code: code.map(str::to_string),
                    error_message: Some(message.to_string()),
                },
            )
            .unwrap();
        self.jobs
            .finalize_job_run(&run_id, JobRunState::Failed, Utc::now(), Some(1))
            .unwrap();
        self.stored(&run_id)
    }

    /// An admissible backlog task.
    fn task(&self) -> String {
        std::fs::write(self.repo.join("feature.txt"), "feature\n").unwrap();
        task::add_task(
            self.runtime.run(),
            TaskAddParams {
                title: "Deliver the feature".to_string(),
                description: "Make the feature work.".to_string(),
                context_files: vec!["file:feature.txt".to_string()],
                complexity: TaskComplexity::Medium,
                task_type: Some(TaskType::Bug),
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    /// Move `task` in progress under `run_id`, as admission does.
    fn couple(&self, task: &str, run_id: &str) {
        orbit_core::test_support::EngineHost::new(self.runtime.run())
            .apply_task_automation_update(
                task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    job_run_id: Some(run_id.to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
    }
}

/// An operator's read of `run_id` through MCP `orbit.workflow.run.show` and
/// through its row of `orbit.workflow.run.list`.
fn mcp_views(runtime: &OrbitRuntime, run_id: &str) -> [(&'static str, Value); 2] {
    let call = |tool: &str, input: Value| {
        // MCP names a family action through its family.
        let (tool, input) = orbit_types::tool::tool_family_call(tool, input);
        orbit_core::adapter::command::execute_tool_command_with_session_context(
            runtime.run(),
            &tool,
            input,
            None,
            None,
            ToolSessionContext {
                effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                ..Default::default()
            },
        )
        .unwrap_or_else(|error| panic!("{tool}: {error}"))
    };
    let shown = call("orbit.workflow.run.show", json!({ "id": run_id }));
    let listed = call("orbit.workflow.run.list", json!({}))["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["run_id"] == run_id)
        .cloned()
        .unwrap_or_else(|| panic!("{run_id} absent from the run list"));
    [("show", shown), ("list", listed)]
}

/// The error codes a run's recorded steps carry.
fn step_codes(run: &JobRun) -> Vec<String> {
    run.steps
        .iter()
        .filter_map(|step| step.error_code.clone())
        .collect()
}

/// The error text a run's last failed step records.
fn failure_text(run: &JobRun) -> String {
    run.steps
        .iter()
        .rev()
        .find_map(|step| step.error_message.clone())
        .unwrap_or_default()
}

fn baseline_red_text() -> String {
    BaselineRedHold {
        base_ref: "origin/agent-main".to_string(),
        base_sha: "0123456789abcdef0123456789abcdef01234567".to_string(),
        command: "make ci-fast".to_string(),
        run_id: "jrun-observed".to_string(),
        selection: None,
        failures: Default::default(),
    }
    .text("the required check fails on the base exactly as on the candidate")
}

fn a_red_base_and_a_pending_landing_decision_end_held_and_other_failures_fail() {
    let fixture = Fixture::new();
    let pending = format!(
        "before-landing review did not approve; {REVIEW_LANDING_DECISION_PENDING} (`orbit review \
         gate decide`)"
    );
    for (error, expected, code) in [
        (baseline_red_text(), JobRunState::Held, Some("baseline_red")),
        (pending, JobRunState::Held, Some("review_decision_pending")),
        (
            "cargo test failed: 2 tests failed".to_string(),
            JobRunState::Failed,
            None,
        ),
    ] {
        let run = fixture.guard(None, json!([{ "status": "failed", "error": error }]));
        assert_eq!(run.state, expected, "{error}: {:?}", run.steps);
        if let Some(code) = code {
            assert!(
                step_codes(&run).iter().any(|recorded| recorded == code),
                "{error}: {:?}",
                run.steps
            );
        }
    }
}

fn a_leaf_held_on_a_red_base_still_holds_its_task_in_the_backlog() {
    let fixture = Fixture::new();
    let task = fixture.task();
    let run_id = fixture.queued(json!({
        "task_ids": [task],
        "results": [{ "status": "failed", "error": baseline_red_text() }],
    }));
    fixture.couple(&task, &run_id);

    let run = fixture.execute(&run_id);

    assert_eq!(run.state, JobRunState::Held, "{:?}", run.steps);
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &task)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
    let history = task::get_task_history(fixture.runtime.stored(), &task).unwrap();
    assert!(
        history
            .iter()
            .any(|entry| entry.event == BASELINE_RED_HOLD_EVENT),
        "{history:?}"
    );
}

fn a_cancelled_leaf_cancels_the_gate_and_auto_parents_that_wait_on_it() {
    let fixture = Fixture::new();
    let leaf = fixture.queued(json!({}));
    orbit_core::app::run::cancel_job_run(fixture.runtime.run(), &leaf).unwrap();
    assert_eq!(fixture.stored(&leaf).state, JobRunState::Cancelled);

    let gate = fixture.guard(None, json!([{ "status": "cancelled", "run_id": leaf }]));
    assert_eq!(gate.state, JobRunState::Cancelled, "{:?}", gate.steps);
    assert!(step_codes(&gate).is_empty(), "{:?}", gate.steps);
    assert_eq!(fixture.state(&gate.run_id).root_cause, None);

    let auto = fixture.guard(
        None,
        json!([{ "status": "cancelled", "run_id": gate.run_id }]),
    );
    assert_eq!(auto.state, JobRunState::Cancelled, "{:?}", auto.steps);
    assert!(step_codes(&auto).is_empty(), "{:?}", auto.steps);
    for (run, child) in [(&gate, &leaf), (&auto, &gate.run_id)] {
        let row = job_run_to_json(run, Some(&fixture.state(&run.run_id)));
        assert!(row["error_code"].is_null(), "{row}");
        assert!(
            row["error_message"].is_null(),
            "an operator-cancelled child must not count as a run failure: {row}"
        );
        assert!(
            run.steps.iter().any(|step| step
                .agent_response_json
                .as_ref()
                .and_then(|output| output["message"].as_str())
                .is_some_and(|message| message.contains(child))),
            "the stored cancellation step must still name {child}: {:?}",
            run.steps
        );
        let events = fixture
            .runtime
            .collect_run_audit_events(&run.run_id)
            .unwrap();
        let finished = events
            .iter()
            .find(|event| {
                matches!(
                    event.body,
                    orbit_core::runtime::audit::run::RunTrailBody::RunFinished { .. }
                )
            })
            .expect("the cancelled parent must have a terminal audit event");
        assert_eq!(finished.raw["outcome"], "cancelled", "{:?}", finished.raw);
        assert!(
            finished.raw["error_message"].is_null(),
            "{:?}",
            finished.raw
        );
        for (surface, mcp) in mcp_views(&fixture.runtime, &run.run_id) {
            assert_eq!(mcp["state"], "cancelled", "{surface}: {mcp}");
            assert!(mcp["error_code"].is_null(), "{surface}: {mcp}");
            assert!(mcp["error_message"].is_null(), "{surface}: {mcp}");
            assert!(
                mcp["steps"].as_array().unwrap().iter().any(|step| {
                    step["error_message"]
                        .as_str()
                        .is_some_and(|message| message.contains(child))
                        || step["agent_response_json"]["message"]
                            .as_str()
                            .is_some_and(|message| message.contains(child))
                }),
                "{surface} must still explain the cancelled child {child}: {mcp}"
            );
        }
    }

    // A failure beside the cancellation is still a failure.
    let mixed = fixture.guard(
        None,
        json!([
            { "status": "cancelled", "run_id": leaf },
            { "status": "failed", "error": "cargo test failed" },
        ]),
    );
    assert_eq!(mixed.state, JobRunState::Failed, "{:?}", mixed.steps);
    let row = job_run_to_json(&mixed, Some(&fixture.state(&mixed.run_id)));
    assert!(
        row["error_message"]
            .as_str()
            .is_some_and(|message| message.contains("cargo test failed")),
        "{row}"
    );
}

fn cascaded_parents_name_their_leaf_and_fold_into_one_incident() {
    let fixture = Fixture::new();
    let task = "ORB-90001";
    let leaf = fixture.failed_leaf(
        task,
        Some("validation_failed"),
        &format!(
            "foo_bar: passing stdout\n{}",
            "large log body\n".repeat(20000)
        ),
    );
    assert_eq!(leaf.state, JobRunState::Failed, "{:?}", leaf.steps);
    assert_eq!(fixture.state(&leaf.run_id).root_cause, None);
    let expected = RunRootCause {
        leaf_run_id: leaf.run_id.clone(),
        task_id: Some(task.to_string()),
        step: Some("validate".to_string()),
        code: Some("validation_failed".to_string()),
    };

    let gate = fixture.guard(
        Some(task),
        json!([{ "status": "failed", "run_id": leaf.run_id, "error": failure_text(&leaf) }]),
    );
    assert_eq!(gate.state, JobRunState::Failed, "{:?}", gate.steps);
    assert_eq!(
        fixture.state(&gate.run_id).root_cause.as_ref(),
        Some(&expected)
    );

    let gate_text = failure_text(&gate);
    assert!(gate_text.len() <= 16 * 1024);
    assert!(!gate_text.contains("foo_bar:") && !gate_text.contains("large log body"));
    for identity in [&leaf.run_id, task, "validate", "validation_failed"] {
        assert!(
            gate_text.contains(identity),
            "leaf identity absent: {gate_text}"
        );
    }
    let auto = fixture.guard(
        None,
        json!([{ "status": "failed", "run_id": gate.run_id, "error": failure_text(&gate) }]),
    );
    assert_eq!(auto.state, JobRunState::Failed, "{:?}", auto.steps);
    assert_eq!(
        fixture.state(&auto.run_id).root_cause.as_ref(),
        Some(&expected),
        "an auto parent inherits its gate's leaf"
    );
    let text = failure_text(&auto);
    assert!(text.contains(&leaf.run_id), "{text}");
    assert!(
        !text.contains("[validation_failed]"),
        "the auto parent names the leaf instead of nesting its text: {text}"
    );
    let projected = job_run_to_json(&auto, Some(&fixture.state(&auto.run_id)));
    assert_eq!(projected["root_cause"]["leaf_run_id"], leaf.run_id.as_str());
    assert_eq!(projected["root_cause"]["task_id"], task);
    assert!(projected["error_message"].is_string(), "{projected}");
    // [ORB-15897] MCP reads the run through the same projection, so an agent
    // sees its root cause and error. Only the displayed steps and the live
    // invocation evidence `show` adds differ.
    for (surface, mcp) in mcp_views(&fixture.runtime, &auto.run_id) {
        for (field, value) in projected.as_object().unwrap() {
            if field != "steps" && field != "agent_invocation" {
                assert_eq!(&mcp[field], value, "{surface} `{field}`: {mcp}");
            }
        }
        assert_eq!(mcp["input"], json!(auto.input), "{surface}");
        // A failed run's record holds only its run-level step, so the audit
        // trail says what the run did.
        assert_eq!(mcp["steps_source"], "audit", "{surface}: {mcp}");
        assert_eq!(mcp["steps"][0]["target_id"], "require_child_success");
    }

    let runs = [auto.clone(), gate.clone(), leaf.clone()];
    let states = runs
        .iter()
        .map(|run| fixture.state(&run.run_id))
        .collect::<Vec<_>>();
    let incidents = fold_run_incidents(&runs, &states.iter().map(Some).collect::<Vec<_>>());
    assert_eq!(incidents.len(), 1, "{incidents:?}");
    assert_eq!(incidents[0].index, 2, "the leaf represents its incident");
    assert_eq!(incidents[0].leaf_run_id, leaf.run_id);
    assert_eq!(
        incidents[0].cascaded_run_ids,
        vec![auto.run_id.clone(), gate.run_id.clone()]
    );
}

fn failure_codes_use_recorded_codes_or_terminal_state_without_scraping_output() {
    let fixture = Fixture::new();
    for (code, expected) in [
        (Some("validation_environment"), "validation_environment"),
        (None, "failed"),
    ] {
        let leaf = fixture.failed_leaf(
            "ORB-90001",
            code,
            "foo_bar: passing output [invented_code] [baseline_red] [provider_transient] Candidate log: `validation/observed/0.json`; base log: `validation/observed/0.baseline.json`.",
        );
        let gate = fixture.guard(
            None,
            json!([{"status": "failed", "run_id": leaf.run_id, "error": failure_text(&leaf)}]),
        );
        let leaf_projection = job_run_to_json(&leaf, Some(&fixture.state(&leaf.run_id)));
        let message = leaf_projection["error_message"].as_str().unwrap();
        for path in [
            "validation/observed/0.json",
            "validation/observed/0.baseline.json",
        ] {
            assert!(
                message.contains(path),
                "run show retains log reference {path}"
            );
        }
        let state = fixture.state(&gate.run_id);
        assert_eq!(
            state.root_cause.as_ref().unwrap().code.as_deref(),
            Some(expected)
        );
        let projected = job_run_to_json(&gate, Some(&state));
        assert_eq!(projected["root_cause"]["code"], expected);
        assert!(!failure_text(&gate).contains("foo_bar:"));
    }
}

/// [ORB-15897] A successful run's record keeps the steps its audit trail
/// holds, and the record answers on MCP as on every run view.
fn mcp_shows_a_finished_runs_recorded_steps_with_their_provenance() {
    let fixture = Fixture::new();
    let run = fixture.guard(None, json!([{ "status": "success" }]));
    assert_eq!(run.state, JobRunState::Success, "{:?}", run.steps);
    assert!(
        !fixture
            .runtime
            .collect_run_audit_steps(&run.run_id)
            .unwrap()
            .is_empty(),
        "the audit trail holds the steps too"
    );
    let projected = job_run_to_json(&run, Some(&fixture.state(&run.run_id)));
    for (surface, mcp) in mcp_views(&fixture.runtime, &run.run_id) {
        assert_eq!(mcp["steps_source"], "record", "{surface}: {mcp}");
        let mut expected_steps = projected["steps"].clone();
        for step in expected_steps.as_array_mut().unwrap() {
            step["agent_executions"] = json!([]);
        }
        if surface == "show" {
            assert_eq!(
                mcp["agent_executions"],
                json!([]),
                "a deterministic step has no provider execution identity"
            );
        }
        assert_eq!(mcp["steps"], expected_steps, "{surface}");
        assert_eq!(mcp["error_code"], Value::Null, "{surface}");
        if surface == "show" {
            assert_eq!(
                mcp["activity_provenance"],
                json!([{
                    "activity_id": "require_child_success",
                    "actual_status": "unavailable",
                    "invocations": [],
                }]),
                "a deterministic step records no provider invocation"
            );
        } else {
            assert!(mcp.get("activity_provenance").is_none(), "{mcp}");
        }
    }
}

// The control transaction lands after the old root-cause reader took its
// snapshot, or just before the transactional writer acquires its snapshot.
fn root_cause_preserves_interleaved_control_and_backlog_policy() {
    use orbit_store::contract::TaskReservationReleaseReason;
    use orbit_tools::ToolContext;
    use orbit_types::workflow::{ChildDispatch, TaskCancellationPolicy};

    let fixture = Fixture::new();
    let task = fixture.task();
    let leaf = fixture.failed_leaf(&task, Some("validation_failed"), "validation failed");
    let parent = fixture.queued(json!({"task_ids": [task]}));
    fixture.couple(&task, &parent);
    let jobs = fixture.jobs.clone();
    let controlled_parent = parent.clone();
    let result = orbit_core::test_support::with_run_root_cause_write_hook(
        move || {
            jobs.update_run_state(&controlled_parent, &mut |_, state| {
                state.task_cancellation_policy = Some(TaskCancellationPolicy {
                    block: false,
                    note: "operator returned the task to backlog".into(),
                    provenance: None,
                });
                state.record_pipeline_output("control_checkpoint", json!({"saved": true}));
                state.record_child_dispatch(ChildDispatch::submitted(
                    "control-child".into(),
                    "child".into(),
                    "invoke_detached".into(),
                    false,
                    false,
                    Utc::now(),
                ));
                Ok(())
            })
            .unwrap();
        },
        || {
            orbit_core::test_support::EngineHost::new(fixture.runtime.run()).run_deterministic(
            "pipeline_success_guard", &json!({}),
            &json!({"run_id": parent, "results": [{"status": "failed", "run_id": leaf.run_id}]}),
            ToolContext::default(),
        )
        },
    );
    assert!(result.is_err(), "the child failure remains authoritative");
    let state = fixture.state(&parent);
    assert_eq!(state.root_cause.as_ref().unwrap().leaf_run_id, leaf.run_id);
    assert_eq!(state.pipeline["control_checkpoint"]["saved"], true);
    assert_eq!(state.child_dispatches.len(), 1);
    assert!(!state.task_cancellation_policy.as_ref().unwrap().block);

    orbit_core::app::run::finalize_job_run_with_reservation_cleanup(
        fixture.runtime.run(),
        &parent,
        JobRunState::Cancelled,
        Utc::now(),
        None,
        TaskReservationReleaseReason::RunTerminal,
    )
    .unwrap();
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &task)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );

    // Missing parent state must not replace the child's failure with a
    // persistence error: root-cause propagation is deliberately best effort.
    let result = orbit_core::test_support::EngineHost::new(fixture.runtime.run()).run_deterministic(
        "pipeline_success_guard", &json!({}),
        &json!({"run_id": "missing-parent", "results": [{"status": "failed", "run_id": leaf.run_id}]}),
        ToolContext::default(),
    );
    assert!(result.unwrap_err().to_string().contains(&leaf.run_id));

    let corrupt = fixture.queued(json!({}));
    let conn = rusqlite::Connection::open(fixture.runtime.global_root().join("orbit.db")).unwrap();
    conn.execute(
        "UPDATE job_run_states SET pipeline_state_json = 'invalid-json' WHERE workspace_id = ?1 AND run_id = ?2",
        rusqlite::params![fixture.runtime.workspace_id().unwrap(), corrupt],
    ).unwrap();
    let result = orbit_core::test_support::EngineHost::new(fixture.runtime.run())
        .run_deterministic(
            "pipeline_success_guard",
            &json!({}),
            &json!({"run_id": corrupt, "results": [{"status": "failed", "run_id": leaf.run_id}]}),
            ToolContext::default(),
        );
    assert!(
        result.unwrap_err().to_string().contains(&leaf.run_id),
        "a refused root-cause write must not replace the child failure"
    );
}

/// [ORB-23967] A run held on `owner_signoff_required` blocks its task under the
/// held note, and the blocked-task recovery backstop does not own that block:
/// no recovery agent is spent on a wait only the operator can clear. A real
/// failed run's block is still recovered.
fn an_owner_signoff_hold_blocks_its_task_outside_the_recovery_backstop() {
    use orbit_core::app::task::EpisodeDisposition;
    use orbit_engine::blocked_workflow_failure_update;
    use orbit_store::contract::TaskReservationReleaseReason;

    let fixture = Fixture::new();
    let held_task = fixture.task();
    let held_run = fixture.queued(json!({"task_ids": [held_task]}));
    fixture.couple(&held_task, &held_run);
    fixture
        .jobs
        .mark_job_run_running(&held_run, Utc::now(), std::process::id())
        .unwrap();
    let now = Utc::now();
    fixture
        .jobs
        .complete_job_run_step(
            &held_run,
            &JobRunStepParams {
                lock_wait_ms: None,
                step_index: 0,
                target_type: JobTargetType::Activity,
                target_id: "implement".to_string(),
                started_at: now,
                finished_at: now,
                duration_ms: Some(1),
                exit_code: Some(1),
                agent_response_json: None,
                state: JobRunState::Failed,
                error_code: Some("owner_signoff_required".to_string()),
                error_message: Some(
                    "owner approval is not recorded yet; error.code=owner_signoff_required;"
                        .to_string(),
                ),
            },
        )
        .unwrap();
    orbit_core::app::run::finalize_job_run_with_reservation_cleanup(
        fixture.runtime.run(),
        &held_run,
        JobRunState::Held,
        Utc::now(),
        Some(1),
        TaskReservationReleaseReason::RunTerminal,
    )
    .unwrap();

    assert_eq!(
        task::get_task(fixture.runtime.stored(), &held_task)
            .unwrap()
            .status,
        TaskStatus::Blocked
    );
    let note = task::get_task_history(fixture.runtime.stored(), &held_task)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| entry.to_status == Some(TaskStatus::Blocked))
        .and_then(|entry| entry.note)
        .unwrap_or_default();
    assert!(note.starts_with("workflow run held:"), "{note}");
    assert!(note.contains("error_code=owner_signoff_required"), "{note}");

    let failed_task = fixture.task();
    orbit_core::test_support::EngineHost::new(fixture.runtime.run())
        .apply_task_automation_update(
            &failed_task,
            blocked_workflow_failure_update(
                "task_pr_pipeline",
                "jrun-failed-control",
                Some("STEP_FAILED"),
                Some("implementation failed its tests"),
            ),
        )
        .unwrap();

    let views = task::blocked_recovery_view(fixture.runtime.stored(), Utc::now()).unwrap();
    assert!(
        views.iter().all(|view| view.episode.task_id != held_task),
        "an owner sign-off hold is not a recovery episode: {views:?}"
    );
    assert!(
        views.iter().any(|view| view.episode.task_id == failed_task
            && view.disposition == EpisodeDisposition::Eligible),
        "a failed run is still recovered: {views:?}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_red_base_and_a_pending_landing_decision_end_held_and_other_failures_fail_scenarios,
    root_cause_preserves_interleaved_control_and_backlog_policy,
    a_red_base_and_a_pending_landing_decision_end_held_and_other_failures_fail,
    an_owner_signoff_hold_blocks_its_task_outside_the_recovery_backstop,
    a_leaf_held_on_a_red_base_still_holds_its_task_in_the_backlog,
    a_cancelled_leaf_cancels_the_gate_and_auto_parents_that_wait_on_it,
    cascaded_parents_name_their_leaf_and_fold_into_one_incident,
    failure_codes_use_recorded_codes_or_terminal_state_without_scraping_output,
    mcp_shows_a_finished_runs_recorded_steps_with_their_provenance
);
