//! Readiness and the drain's backlog snapshot select open tasks from the
//! generated index, so closed history costs them no envelope reads, while
//! the closed tasks their rules still reach stay visible: an epic root's
//! closed descendants, and a closed task an explicit request names.

use chrono::Utc;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::Run;
use orbit_engine::Dispatch;
use orbit_tools::ToolContext;
use orbit_types::task::{TaskComplexity, TaskStatus};
use orbit_types::workflow::{DrainAdmissionForecast, JobRunState, PipelineState};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

use super::dispatch_admission::PressureProbe;

/// Closed tasks in the workspace: far more than a bounded selection reads.
const CLOSED: usize = 300;

/// Counts `task.yaml` parses: the store opens one span per envelope read.
struct EnvelopeReads(Arc<AtomicU64>);

impl<S: tracing::Subscriber> Layer<S> for EnvelopeReads {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _: &tracing::span::Id,
        _: Context<'_, S>,
    ) {
        if attrs.metadata().name() == "task_envelope_read" {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Counts real partition commit-lock acquisitions, excluding re-entrant reads.
struct ReadinessCommitAcquisitions(Arc<AtomicU64>);

impl<S: tracing::Subscriber> Layer<S> for ReadinessCommitAcquisitions {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() != "orbit.common.fs.file_lock" {
            return;
        }
        struct LockPath(String);
        impl tracing::field::Visit for LockPath {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "lock_path" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut path = LockPath(String::new());
        event.record(&mut path);
        if path.0.ends_with("/.task-commit.lock") {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn add(
    runtime: &Run,
    title: &str,
    status: TaskStatus,
    parent: Option<&str>,
    tags: &[&str],
    context_files: &[&str],
) -> String {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.into(),
            description: format!("Fixture task: {title}"),
            acceptance_criteria: vec!["The task is observable.".into()],
            plan: "Fixture plan.".into(),
            complexity: TaskComplexity::Medium,
            parent_id: parent.map(|id| id.parse().unwrap()),
            tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
            context_files: context_files
                .iter()
                .map(|file| (*file).to_string())
                .collect(),
            task_type: Some(orbit_types::task::TaskType::Chore),
            status: Some(status),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string()
}

fn readiness(runtime: &Run, task_ids: &[String]) -> Result<Value, orbit_common::OrbitError> {
    orbit_core::unit::workspace_auto::workspace_auto_readiness(runtime, task_ids, None, 50, &[])
}

fn entry<'a>(readiness: &'a Value, task: &str) -> &'a Value {
    readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task)
        .unwrap_or_else(|| panic!("{task} missing from readiness: {readiness}"))
}

fn fleet_readiness_batches_backlog_commit_lock_acquisitions() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(&global, &workspace).unwrap(),
        PressureProbe::calm(),
    );
    for index in 0..8 {
        add(
            &runtime,
            &format!("waiting {index}"),
            TaskStatus::Backlog,
            None,
            &[],
            &["file:README.md"],
        );
    }
    let facts = orbit_core::unit::workspace_auto::fleet_readiness_facts(runtime.stored());
    orbit_core::unit::workspace_auto::workspace_fleet_readiness(&runtime, &facts).unwrap();
    let acquisitions = Arc::new(AtomicU64::new(0));
    let subscriber =
        tracing_subscriber::registry().with(ReadinessCommitAcquisitions(Arc::clone(&acquisitions)));
    let payload = tracing::subscriber::with_default(subscriber, || {
        orbit_core::unit::workspace_auto::workspace_fleet_readiness(&runtime, &facts).unwrap()
    });
    assert_eq!(payload["tasks"].as_array().unwrap().len(), 8);
    let taken = acquisitions.load(Ordering::Relaxed);
    assert!(
        (1..=3).contains(&taken),
        "fleet readiness must share commit-lock acquisitions across backlog rows (ORB-25648). Recorded {taken} acquisitions for eight rows"
    );
}

fn readiness_reads_open_work_and_the_closed_tasks_its_rules_reach() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    for index in 0..CLOSED {
        add(
            &runtime,
            &format!("closed {index}"),
            TaskStatus::Done,
            None,
            &[],
            &["file:README.md"],
        );
    }
    let ready = add(
        &runtime,
        "ready",
        TaskStatus::Backlog,
        None,
        &[],
        &["file:src/ready.rs"],
    );
    // An epic root that declared nothing while its (closed) child did: it
    // inherited its whole footprint, so admission withholds it.
    let root_task = add(
        &runtime,
        "epic root",
        TaskStatus::Backlog,
        None,
        &["epic"],
        &[],
    );
    add(
        &runtime,
        "closed child",
        TaskStatus::Done,
        Some(&root_task),
        &[],
        &["file:src/child.rs"],
    );
    let closed = add(
        &runtime,
        "closed explicit",
        TaskStatus::Done,
        None,
        &[],
        &["file:README.md"],
    );
    // Two backlog siblings under a closed parent form one group: a lock
    // conflict on one holds the other, which only the parent links.
    add(
        &runtime,
        "holder",
        TaskStatus::InProgress,
        None,
        &[],
        &["file:src/held.rs"],
    );
    let group = add(
        &runtime,
        "closed parent",
        TaskStatus::Done,
        None,
        &[],
        &["file:README.md"],
    );
    let blocked = add(
        &runtime,
        "blocked",
        TaskStatus::Backlog,
        Some(&group),
        &[],
        &["file:src/held.rs"],
    );
    let sibling = add(
        &runtime,
        "sibling",
        TaskStatus::Backlog,
        Some(&group),
        &[],
        &["file:src/sibling.rs"],
    );
    // One listing records the envelope stamps a later process accepts.
    task::list_tasks(runtime.stored()).unwrap();
    drop(runtime);

    let runtime = orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(&global, &workspace).unwrap(),
        PressureProbe::calm(),
    );
    let reads = Arc::new(AtomicU64::new(0));
    let subscriber = tracing_subscriber::registry().with(EnvelopeReads(Arc::clone(&reads)));
    let report =
        tracing::subscriber::with_default(subscriber, || readiness(&runtime, &[]).unwrap());
    let reads = reads.load(Ordering::Relaxed);
    assert!(
        (1..=100).contains(&reads),
        "readiness over {CLOSED} closed tasks must read the open envelopes and what its rules reach (at least one), and at most 100: read {reads}"
    );
    assert_eq!(report["total"], 4, "{report}");
    assert_eq!(
        entry(&report, &blocked)["reason"],
        "context_lock_conflict",
        "{report}"
    );
    assert_eq!(
        entry(&report, &sibling)["reason"],
        "group_member_conflict",
        "{report}"
    );
    assert_eq!(entry(&report, &ready)["eligible"], true, "{report}");
    let withheld = entry(&report, &root_task);
    assert_eq!(withheld["eligible"], false, "{report}");
    assert_eq!(withheld["reason"], "inherited_only_epic_root", "{report}");

    let backlog = orbit_core::test_support::EngineHost::new(&runtime)
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            ToolContext::default(),
        )
        .unwrap();
    assert!(
        backlog["excluded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == root_task.as_str()
                && entry["reason"] == "inherited_only_epic_root"),
        "{backlog}"
    );

    let explicit = readiness(&runtime, std::slice::from_ref(&closed)).unwrap();
    let named = entry(&explicit, &closed);
    assert_eq!(named["status"], "done", "{explicit}");
    assert_eq!(named["reason"], "not_backlog", "{explicit}");
    for unknown in ["ORB-999999", "not-a-task"] {
        let error = readiness(&runtime, &[unknown.to_string()]).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("was not found in this workspace"),
            "{unknown}: {error}"
        );
    }
}

fn restored_closed_child_retains_inherited_epic_footprint() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let previous = add(
        &runtime,
        "previous parent",
        TaskStatus::Done,
        None,
        &[],
        &[],
    );
    let epic = add(&runtime, "epic", TaskStatus::Backlog, None, &["epic"], &[]);
    let child = add(
        &runtime,
        "closed descendant",
        TaskStatus::Done,
        Some(&previous),
        &[],
        &["file:src/child.rs"],
    );
    task::list_tasks(runtime.stored()).unwrap();
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(&global),
    )
    .unwrap();
    let path = registry
        .canonical_task_bundle_path(&runtime.base().workspace_id().unwrap(), &child)
        .unwrap()
        .join(orbit_types::task::TASK_ENVELOPE_FILE_NAME);
    let mut envelope: orbit_types::task::TaskEnvelopeV2 =
        serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for relation in &mut envelope.relations {
        if relation.relation_type == orbit_types::task::TaskRelationType::ChildOf {
            relation.target = epic.clone();
        }
    }
    let restored = path.with_extension("restored");
    std::fs::write(&restored, serde_yaml::to_string(&envelope).unwrap()).unwrap();
    std::fs::rename(restored, path).unwrap();
    drop(runtime);

    let runtime = orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(&global, &workspace).unwrap(),
        PressureProbe::calm(),
    );
    let report = readiness(&runtime, std::slice::from_ref(&epic)).unwrap();
    assert_eq!(entry(&report, &epic)["eligible"], false, "{report}");
    assert_eq!(
        entry(&report, &epic)["reason"],
        "inherited_only_epic_root",
        "{report}"
    );
    let backlog = orbit_core::test_support::EngineHost::new(&runtime)
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            ToolContext::default(),
        )
        .unwrap();
    assert!(
        backlog["excluded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == epic && entry["reason"] == "inherited_only_epic_root"),
        "{backlog}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    readiness_reads_open_work_and_the_closed_tasks_its_rules_reach_scenarios,
    readiness_reads_open_work_and_the_closed_tasks_its_rules_reach,
    restored_closed_child_retains_inherited_epic_footprint,
    fleet_readiness_batches_backlog_commit_lock_acquisitions,
);

/// A finished drain's retained forecast still names a done task. The admission
/// population omits it, so its title is absent and its status comes from the
/// registry projection (ORB-18957).
fn a_retained_forecast_reports_the_current_status_of_a_done_task() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(&global, &workspace).unwrap(),
        PressureProbe::calm(),
    );
    let done = add(
        &runtime,
        "finished candidate",
        TaskStatus::Done,
        None,
        &[],
        &["file:README.md"],
    );
    let held = add(
        &runtime,
        "waiting candidate",
        TaskStatus::Backlog,
        None,
        &[],
        &["file:src/held.rs"],
    );
    let now = Utc::now();
    let jobs = runtime.stored().stores().jobs();
    let run = jobs
        .insert_job_run("workspace_auto_pipeline", 1, now, Some(json!({})), None)
        .unwrap();
    jobs.mark_job_run_running(&run.run_id, now, std::process::id())
        .unwrap();
    let forecast: DrainAdmissionForecast = serde_json::from_value(json!({
        "mode": "enforce",
        "forecast_at": "2026-10-27T03:59:00Z",
        "admitted": [
            { "task_id": done, "profile_source": "exact" },
            { "task_id": "ORB-UNKNOWN", "profile_source": "none" }
        ],
        "skipped": [{
            "task_id": held,
            "profile_source": "exact",
            "resource": "cpu",
            "minute": 6,
            "percent": 94.0,
            "detail": "cpu 94% at +6m"
        }]
    }))
    .unwrap();
    let mut state = PipelineState::new(
        run.run_id.clone(),
        "workspace_auto_pipeline".into(),
        json!({}),
    );
    state.pull_drain.drain_last_forecast = Some(forecast);
    orbit_core::app::run::write_run_state(runtime.stored(), &run.run_id, &state).unwrap();
    jobs.finalize_job_run(&run.run_id, JobRunState::Success, now, Some(0))
        .unwrap();

    let report = readiness(&runtime, &[]).unwrap();
    let last = &report["capacity"]["last_admission_forecast"];
    assert_eq!(
        last["drain_live"], false,
        "a finished drain's forecast is not a live window (ORB-18957): {report}"
    );
    assert!(
        report["capacity"].get("admission_forecast").is_none(),
        "a pass that built none has no current forecast (ORB-18957): {report}"
    );
    assert_eq!(
        last["task_statuses"][done.as_str()],
        "done",
        "a done task the forecast still names keeps its current status (ORB-18957): {last}"
    );
    assert_eq!(
        last["task_statuses"][held.as_str()],
        "backlog",
        "a held backlog task reports backlog (ORB-18957): {last}"
    );
    assert!(
        last["task_statuses"].get("ORB-UNKNOWN").is_none(),
        "an unknown forecast id gets no invented status (ORB-18957): {last}"
    );
    assert!(
        last["task_titles"].get(done.as_str()).is_none(),
        "a done task stays out of the admission-population titles (ORB-18957): {last}"
    );
    assert_eq!(
        last["task_titles"][held.as_str()],
        "waiting candidate",
        "a backlog task still carries its title (ORB-18957): {last}"
    );
}

/// A finished drain keeps its built final pass under the current-pass key as
/// well as the retained-forecast key. Readiness must expose both as the same
/// timestamped history and retain the current status of a done task.
fn a_terminal_built_forecast_is_projected_as_current_history() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(&global, &workspace).unwrap(),
        PressureProbe::calm(),
    );
    let done = add(
        &runtime,
        "finished candidate",
        TaskStatus::Done,
        None,
        &[],
        &["file:README.md"],
    );
    let now = Utc::now();
    let jobs = runtime.stored().stores().jobs();
    let run = jobs
        .insert_job_run("workspace_auto_pipeline", 1, now, Some(json!({})), None)
        .unwrap();
    jobs.mark_job_run_running(&run.run_id, now, std::process::id())
        .unwrap();
    let forecast: DrainAdmissionForecast = serde_json::from_value(json!({
        "mode": "enforce",
        "forecast_at": "2026-10-27T03:59:00Z",
        "admitted": [{ "task_id": done, "profile_source": "exact" }]
    }))
    .unwrap();
    let mut state = PipelineState::new(
        run.run_id.clone(),
        "workspace_auto_pipeline".into(),
        json!({}),
    );
    state.pull_drain.record_admission_pass(
        serde_json::from_value(json!({
            "recorded_at": "2026-10-27T03:59:00Z",
            "queued": 0,
            "admission_forecast": forecast
        }))
        .unwrap(),
    );
    orbit_core::app::run::write_run_state(runtime.stored(), &run.run_id, &state).unwrap();
    jobs.finalize_job_run(&run.run_id, JobRunState::Success, now, Some(0))
        .unwrap();

    let report = readiness(&runtime, &[]).unwrap();
    let current = &report["capacity"]["admission_forecast"];
    assert_eq!(
        current["drain_live"], false,
        "a finished drain's final pass is historical (ORB-19041): {report}"
    );
    assert_eq!(
        current["forecast_at"], "2026-10-27T03:59:00Z",
        "a finished drain's built forecast keeps its timestamp (ORB-19041): {current}"
    );
    assert_eq!(
        current["task_statuses"][done.as_str()],
        "done",
        "a terminal task keeps its current status on the built final pass (ORB-19041): {current}"
    );
    assert_eq!(
        report["capacity"]["last_admission_forecast"], *current,
        "the current final pass and retained forecast are the same observation (ORB-19041): {report}"
    );
}

crate::scenario_table!(
    retained_forecast_names_current_task_status_scenarios,
    a_retained_forecast_reports_the_current_status_of_a_done_task,
    a_terminal_built_forecast_is_projected_as_current_history,
);

/// A finished drain submitted through the generic job surface persists its
/// ceiling as a string (`--input max_active_leaf_runs=7`), so readiness must
/// report that submitted ceiling once the drain has finished, exactly as it
/// does while the drain is live. Numeric input keeps its value, and an
/// absent or unparseable ceiling still falls back to the default of 5.
fn a_finished_drain_reports_its_submitted_ceiling() {
    for (input, expected) in [
        (json!({ "max_active_leaf_runs": "7" }), 7),
        (json!({ "max_active_leaf_runs": 7 }), 7),
        (json!({}), 5),
        (json!({ "max_active_leaf_runs": "soon" }), 5),
    ] {
        let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("global");
        let workspace = root.path().join("repo/.orbit");
        std::fs::create_dir_all(&workspace).unwrap();
        let runtime = orbit_core::runtime::with_host_resource_probe(
            orbit_core::composition::from_roots(&global, &workspace).unwrap(),
            PressureProbe::calm(),
        );
        let now = Utc::now();
        let jobs = runtime.stored().stores().jobs();
        let run = jobs
            .insert_job_run("workspace_auto_pipeline", 1, now, Some(input.clone()), None)
            .unwrap();
        jobs.mark_job_run_running(&run.run_id, now, std::process::id())
            .unwrap();
        let state = PipelineState::new(
            run.run_id.clone(),
            "workspace_auto_pipeline".into(),
            json!({}),
        );
        orbit_core::app::run::write_run_state(runtime.stored(), &run.run_id, &state).unwrap();
        jobs.finalize_job_run(&run.run_id, JobRunState::Success, now, Some(0))
            .unwrap();

        let report = readiness(&runtime, &[]).unwrap();
        assert_eq!(
            report["capacity"]["last_drain_max_active_leaf_runs"], expected,
            "a finished drain submitted with {input} reports a last ceiling of {expected}: {report}"
        );
    }
}

crate::scenario_table!(
    readiness_finished_drain_ceiling_scenarios,
    a_finished_drain_reports_its_submitted_ceiling,
);

/// A task named outside the backlog keeps the `not_backlog` reason and gains
/// a detail naming its status and the next step: approval for a proposed
/// task, nothing for a finished one (ORB-44565).
fn readiness_names_status_and_next_step_for_tasks_outside_the_backlog() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let cases: [(TaskStatus, &str, &str); 8] = [
        (TaskStatus::Proposed, "proposed", "--approve"),
        (
            TaskStatus::InProgress,
            "in-progress",
            "already being worked on",
        ),
        (TaskStatus::Review, "review", "awaits review or landing"),
        (TaskStatus::Done, "done", "needs nothing"),
        (TaskStatus::Blocked, "blocked", "paused"),
        (TaskStatus::Archived, "archived", "needs nothing"),
        (TaskStatus::Rejected, "rejected", "declined"),
        (TaskStatus::Someday, "someday", "not yet actionable"),
    ];
    let mut ids = Vec::new();
    for (status, _, _) in &cases {
        // Archived cannot be set at creation; archive a backlog task instead.
        let initial = if *status == TaskStatus::Archived {
            TaskStatus::Backlog
        } else {
            *status
        };
        let id = add(
            &runtime,
            &format!("{status} task"),
            initial,
            None,
            &[],
            &["file:README.md"],
        );
        if *status == TaskStatus::Archived {
            task::archive_task_as_operator(&runtime, &id, false).unwrap();
        }
        ids.push(id);
    }
    let report = readiness(&runtime, &ids).unwrap();
    for ((_, status_name, fragment), id) in cases.iter().zip(&ids) {
        let named = entry(&report, id);
        assert_eq!(named["status"], *status_name, "{report}");
        assert_eq!(named["eligible"], false, "{report}");
        assert_eq!(named["reason"], "not_backlog", "{report}");
        let detail = named["detail"]
            .as_str()
            .unwrap_or_else(|| panic!("a {status_name} task must carry a detail: {named}"));
        assert!(
            detail.contains(status_name),
            "detail for a {status_name} task must name its status: {detail}"
        );
        assert!(
            detail.contains(fragment),
            "detail for a {status_name} task must say its next step ({fragment}): {detail}"
        );
        if *status_name == "proposed" {
            assert!(
                detail.contains(&format!("orbit task update {id} --approve")),
                "a proposed task's detail must name the approve command: {detail}"
            );
        }
    }
}

crate::scenario_table!(
    readiness_not_backlog_detail_scenarios,
    readiness_names_status_and_next_step_for_tasks_outside_the_backlog,
);

/// Readiness projections of held source-repair runs read settled task status
/// without recovering a pending `task_commit_journal` row, preserving the
/// `in-progress` and `review` recovery routes.
fn readiness_source_repair_delivery_hold_leaves_pending_journal_unchanged() {
    for code in [
        "delivery_forge_observation_unavailable",
        "delivery_merge_quota_unsent",
    ] {
        for (status, expect_in_progress) in
            [(TaskStatus::InProgress, true), (TaskStatus::Review, false)]
        {
            let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
            let global = root.path().join("global");
            let workspace = root.path().join("repo/.orbit");
            std::fs::create_dir_all(&workspace).unwrap();
            let runtime = orbit_core::runtime::with_host_resource_probe(
                orbit_core::composition::from_roots(&global, &workspace).unwrap(),
                PressureProbe::calm(),
            );
            let tid = add(
                &runtime,
                "Held source repair",
                status,
                None,
                &[],
                &["file:src/repair.rs"],
            );
            let now = Utc::now();
            let mut input = json!({ "task_ids": [tid] });
            input[orbit_types::workflow::SOURCE_REPAIR_KEY] = json!({});
            let jobs = runtime.stored().stores().jobs();
            let run = jobs
                .insert_job_run("task_pr_pipeline", 1, now, Some(input), None)
                .unwrap();
            jobs.mark_job_run_running(&run.run_id, now, std::process::id())
                .unwrap();
            jobs.complete_job_run_step(
                &run.run_id,
                &orbit_store::contract::JobRunStepParams {
                    step_index: 0,
                    target_type: orbit_types::workflow::JobTargetType::Job,
                    target_id: "task_pr_pipeline".into(),
                    started_at: now,
                    finished_at: now,
                    duration_ms: Some(1),
                    exit_code: None,
                    lock_wait_ms: None,
                    agent_response_json: None,
                    state: JobRunState::Held,
                    error_code: Some(code.into()),
                    error_message: Some("held".into()),
                },
            )
            .unwrap();
            jobs.finalize_job_run(&run.run_id, JobRunState::Held, now, None)
                .unwrap();

            let db_path = global.join("orbit.db");
            let ws_id = runtime.base().workspace_id().unwrap();
            let jid = format!("readiness-hold-{code}-{status}");
            rusqlite::Connection::open(&db_path)
                .unwrap()
                .execute(
                    "INSERT INTO task_commit_journal (journal_id, workspace_id, task_id, state, intent_json, created_at) \
                     VALUES (?1, ?2, ?3, 'prepared', '{}', ?4)",
                    rusqlite::params![jid, ws_id, tid, now.to_rfc3339()],
                )
                .unwrap();
            let before = task::observe_task_metadata(runtime.stored()).unwrap();

            let report = readiness(&runtime, std::slice::from_ref(&tid)).unwrap();

            let state: String = rusqlite::Connection::open(&db_path)
                .unwrap()
                .query_row(
                    "SELECT state FROM task_commit_journal WHERE journal_id = ?1",
                    [&jid],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                state, "prepared",
                "{code}/{status}: readiness must not recover a pending task-commit journal"
            );
            assert_eq!(
                task::observe_task_metadata(runtime.stored()).unwrap(),
                before
            );
            let next = entry(&report, &tid)["latest_delivery_hold"]["next"]
                .as_str()
                .unwrap_or_else(|| panic!("{code}/{status}: missing hold next: {report}"));
            assert!(
                !next.contains("orbit job resume"),
                "{code}/{status}: {next}"
            );
            if expect_in_progress {
                assert!(
                    next.contains(
                        "`orbit task requeue <task-id> --discard-candidate --reason '<why>'`"
                    ) && !next.contains("source-repair request"),
                    "{code}/{status}: {next}"
                );
            } else {
                assert!(
                    next.contains("source-repair request")
                        && next.contains(
                            "`orbit task update <task-id> --status backlog --discard-candidate`"
                        )
                        && !next.contains("orbit task requeue"),
                    "{code}/{status}: {next}"
                );
            }
        }
    }
}

crate::scenario_table!(
    readiness_source_repair_hold_observation_scenarios,
    readiness_source_repair_delivery_hold_leaves_pending_journal_unchanged,
);
