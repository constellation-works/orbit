//! Run history predicates and tool projection through the public runtime.
//! The store filters before hydration; task identity costs no task reads.

use chrono::{Duration, Utc};
use orbit_core::app::run::JobRunListParams;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_engine::RunLifecycle;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::JobRunState;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[test]
fn run_pages_filter_in_sql_and_project_task_ids_without_task_reads() {
    if !super::dispatch_admission::isolated(
        "run_history::run_pages_filter_in_sql_and_project_task_ids_without_task_reads",
    ) {
        return;
    }
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Run history fixture".into(),
            description: "Task identity and SQL predicates.".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let task_id = task.id.to_string();
    let now = Utc::now();
    let store = runtime.stored().sqlite_store().unwrap();
    let partition = runtime.base().workspace_id().unwrap();
    let cases = [
        (
            "old",
            JobRunState::Failed,
            30,
            json!({"task_ids":[task_id]}),
        ),
        (
            "failed",
            JobRunState::Failed,
            3,
            json!({"task_ids":[task_id, task_id]}),
        ),
        ("held", JobRunState::Held, 2, json!({"task_ids":[task_id]})),
        (
            "success",
            JobRunState::Success,
            1,
            json!({"task_ids":[task_id]}),
        ),
        (
            "singular",
            JobRunState::Success,
            2,
            json!({"task_id":task_id}),
        ),
        ("empty", JobRunState::Failed, 0, json!({"task_ids":[]})),
        (
            "malformed",
            JobRunState::Failed,
            0,
            json!({"task_ids":"not-an-array"}),
        ),
    ];
    for (index, (id, state, hours, input)) in cases
        .into_iter()
        .chain((0..193).map(|_| {
            (
                "distractor",
                JobRunState::Failed,
                0,
                json!({"task_ids":["other-task"]}),
            )
        }))
        .enumerate()
    {
        let at = now - Duration::hours(hours) + Duration::milliseconds(index as i64);
        let mut run = orbit_core::test_support::EngineHost::new(&runtime)
            .insert_job_run("task_pr_pipeline", 1, at, Some(input), None)
            .unwrap();
        run.state = state;
        run.created_at = at;
        // Use a distinguishable job for assertions without changing allocated IDs.
        run.job_id = id.to_owned();
        store
            .write(|tx| tx.job_run().put(&partition, &run, None))
            .unwrap();
    }
    let since = now - Duration::hours(24);
    for (params, expected) in [
        (
            JobRunListParams {
                task_id: Some(task_id.clone()),
                ..Default::default()
            },
            "success",
        ),
        (
            JobRunListParams {
                states: vec![JobRunState::Failed, JobRunState::Held],
                ..Default::default()
            },
            "distractor",
        ),
        (
            JobRunListParams {
                since: Some(since),
                ..Default::default()
            },
            "distractor",
        ),
        (
            JobRunListParams {
                task_id: Some(task_id.clone()),
                states: vec![JobRunState::Failed, JobRunState::Held],
                since: Some(since),
                ..Default::default()
            },
            "held",
        ),
        (
            JobRunListParams {
                task_id: Some(task_id.clone()),
                states: vec![JobRunState::Failed, JobRunState::Held],
                state: Some(JobRunState::Failed),
                since: Some(since),
                ..Default::default()
            },
            "failed",
        ),
    ] {
        let params = JobRunListParams {
            limit: Some(1),
            ..params
        };
        let runs =
            orbit_core::app::run::list_job_runs_observed(runtime.host(), params.clone()).unwrap();
        assert_eq!(runs.len(), 1, "{params:?}");
        assert_eq!(runs[0].job_id, expected, "{params:?}");
    }
    let combined = orbit_core::app::run::list_job_runs_observed(
        runtime.host(),
        JobRunListParams {
            task_id: Some(task_id.clone()),
            states: vec![JobRunState::Failed, JobRunState::Held],
            since: Some(since),
            limit: Some(200),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        combined
            .iter()
            .map(|run| run.job_id.as_str())
            .collect::<Vec<_>>(),
        ["held", "failed"]
    );
    // Array and singular bindings both match, each run once; empty,
    // malformed and unbound runs stay out.
    let bound = orbit_core::app::run::list_job_runs_observed(
        runtime.host(),
        JobRunListParams {
            task_id: Some(task_id.clone()),
            since: Some(since),
            limit: Some(200),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(bound.len(), 4);
    assert_eq!(
        bound
            .iter()
            .map(|run| run.job_id.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["failed", "held", "singular", "success"])
    );
    assert!(
        orbit_core::app::run::list_job_runs_observed(
            runtime.host(),
            JobRunListParams {
                since: Some(now + Duration::seconds(1)),
                limit: Some(1),
                ..Default::default()
            }
        )
        .unwrap()
        .is_empty()
    );
    let held = orbit_core::app::run::list_job_runs_observed(
        runtime.host(),
        JobRunListParams {
            states: vec![JobRunState::Held],
            limit: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(held[0].job_id, "held");
    // Corrupt an excluded row: client-side filtering would deserialize it and fail.
    let connection = store.connection();
    connection.lock().unwrap().execute(
        "UPDATE job_runs SET knowledge_metrics_json = '{' WHERE workspace_id = ?1 AND job_id = 'distractor'",
        [&partition],
    ).unwrap();
    let matched = orbit_core::app::run::list_job_runs_observed(
        runtime.host(),
        JobRunListParams {
            task_id: Some(task_id.clone()),
            states: vec![JobRunState::Failed, JobRunState::Held],
            since: Some(since),
            limit: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(matched[0].job_id, "held");
    connection
        .lock()
        .unwrap()
        .execute(
            "UPDATE job_runs SET knowledge_metrics_json = NULL WHERE workspace_id = ?1",
            [&partition],
        )
        .unwrap();

    let log = root.path().join("task-queries.jsonl");
    tracing_subscriber::fmt()
        .json()
        .with_env_filter("orbit.store.task_query=trace")
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::NEW)
        .with_span_list(false)
        .with_writer(std::sync::Mutex::new(std::fs::File::create(&log).unwrap()))
        .init();
    for limit in [1, 200] {
        let before = std::fs::read_to_string(&log).unwrap().lines().count();
        let runs = orbit_core::app::run::list_job_runs_observed(
            runtime.host(),
            JobRunListParams {
                limit: Some(limit),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(runs.len(), limit);
        let output = orbit_core::adapter::command::execute_tool_command_with_session_context(
            &runtime,
            "orbit.run",
            json!({"action": "list", "limit": limit}),
            None,
            Some("codex".into()),
            ToolSessionContext {
                effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                ..Default::default()
            },
        )
        .unwrap();
        let items = output["items"].as_array().unwrap();
        assert_eq!(items.len(), limit);
        if limit == 200 {
            for item in items {
                let expected = match item["job_id"].as_str().unwrap() {
                    "empty" | "malformed" => Value::Null,
                    "distractor" => json!(["other-task"]),
                    _ => json!([task_id]),
                };
                assert_eq!(item["task_ids"], expected, "{item}");
            }
        }
        assert_eq!(
            std::fs::read_to_string(&log).unwrap().lines().count() - before,
            0,
            "1- and 200-run pages must issue zero task-store queries, including projection"
        );
    }
    // Prove the query counter observes actual reads, rather than a disabled target.
    task::get_task(runtime.stored(), &task_id).unwrap();
    assert!(
        !std::fs::read_to_string(&log).unwrap().is_empty(),
        "task-query tracing must be active"
    );
}

/// One vocabulary per surface profile, one failure-outcome set, and the page
/// order each profile names.
#[test]
fn run_list_profiles_share_one_state_vocabulary() {
    use orbit_core::app::run::{
        JobRunOrder, RUN_FAILURE_OUTCOMES, RunListFilter, RunListProfile, RunStateSelector,
    };
    let concrete = [
        "pending",
        "running",
        "success",
        "failed",
        "timeout",
        "skipped",
        "retrying",
        "cancelled",
        "interrupted",
        "held",
    ];
    assert_eq!(RunListProfile::History.state_tokens(), concrete);
    let mut workflow = vec!["terminal"];
    workflow.extend(concrete);
    assert_eq!(RunListProfile::Workflow.state_tokens(), workflow);
    let mut dashboard = vec!["all", "active", "failed", "terminal"];
    dashboard.extend(concrete.iter().filter(|token| **token != "failed"));
    assert_eq!(RunListProfile::Dashboard.state_tokens(), dashboard);

    for profile in [
        RunListProfile::History,
        RunListProfile::Workflow,
        RunListProfile::Dashboard,
    ] {
        for token in profile.state_tokens() {
            assert_eq!(profile.parse_state(&token).unwrap().token(), token);
        }
        assert_eq!(
            profile.parse_state("bogus").unwrap_err().to_string(),
            format!(
                "invalid state; expected one of: {}",
                profile.state_tokens().join(", ")
            )
        );
    }
    // `failed` is the concrete state outside the dashboard.
    assert_eq!(
        RunListProfile::Workflow.parse_state("failed").unwrap(),
        RunStateSelector::Concrete(JobRunState::Failed)
    );
    assert_eq!(
        RunListProfile::Dashboard.parse_state("failed").unwrap(),
        RunStateSelector::FailureOutcomes
    );
    for (profile, refused) in [
        (
            RunListProfile::History,
            ["terminal", "active", "all"].as_slice(),
        ),
        (RunListProfile::Workflow, ["active", "all"].as_slice()),
    ] {
        for token in refused {
            assert!(profile.parse_state(token).is_err(), "{profile:?} {token}");
        }
    }

    let params = |profile: RunListProfile, states: Vec<RunStateSelector>| {
        profile.params(RunListFilter {
            states,
            ..RunListFilter::default()
        })
    };
    let failed = params(
        RunListProfile::Dashboard,
        vec![RunStateSelector::FailureOutcomes],
    );
    assert_eq!(failed.states, RUN_FAILURE_OUTCOMES);
    assert_eq!(failed.order_by, JobRunOrder::Recency);
    let active = params(RunListProfile::Dashboard, vec![RunStateSelector::Active]);
    assert_eq!(active.states, [JobRunState::Pending, JobRunState::Running]);
    let all = params(RunListProfile::Dashboard, vec![RunStateSelector::All]);
    assert!(all.state.is_none() && all.states.is_empty() && !all.terminal_only);
    let terminal = params(RunListProfile::Workflow, vec![RunStateSelector::Terminal]);
    assert!(terminal.terminal_only && terminal.state.is_none());
    assert_eq!(terminal.order_by, JobRunOrder::CreatedAt);
    let one = params(
        RunListProfile::History,
        vec![RunStateSelector::Concrete(JobRunState::Held)],
    );
    assert_eq!(one.state, Some(JobRunState::Held));
    assert_eq!(one.order_by, JobRunOrder::CreatedAt);
    let several = params(
        RunListProfile::History,
        vec![
            RunStateSelector::Concrete(JobRunState::Failed),
            RunStateSelector::Concrete(JobRunState::Held),
            RunStateSelector::Concrete(JobRunState::Failed),
        ],
    );
    assert_eq!(several.states, [JobRunState::Failed, JobRunState::Held]);
}
