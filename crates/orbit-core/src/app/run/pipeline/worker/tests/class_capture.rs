//! A delivery's work class is captured once and inherited along its run
//! chain, and a worker without a scope records nothing.

use chrono::Utc;
use orbit_types::task::{TaskComplexity, TaskStatus};
use orbit_types::workflow::{JobRun, PipelineState};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::app::run::pipeline::worker::class_capture::work_class;
use crate::app::task;
use crate::app::task::{TaskAddParams, TaskUpdateParams};
use crate::runtime::Run;
use crate::runtime::host_resource::delivery::RESOURCE_CLASS_KEY;

fn tags(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

/// The template is the most specific key, then `no-diff-expected`, then
/// everything else. An empty `auto-task:` tag names no template, so the first
/// non-empty one does, in either order [ORB-23059].
#[test]
fn work_class_prefers_template_then_no_diff_then_change() {
    for (task_tags, expected) in [
        (
            &["no-diff-expected", "auto-task:docs-audit"][..],
            "auto-task:docs-audit",
        ),
        (&["auto-task:qa-sweep"][..], "auto-task:qa-sweep"),
        (&["no-diff-expected", "os:linux"][..], "no-diff"),
        (&["auto-task:"][..], "change"),
        (&["auto-concurrency"][..], "change"),
        (&[][..], "change"),
        (
            &["auto-task:", "auto-task:docs-audit"][..],
            "auto-task:docs-audit",
        ),
        (
            &["auto-task:docs-audit", "auto-task:"][..],
            "auto-task:docs-audit",
        ),
        (
            &["no-diff-expected", "auto-task:", "auto-task:docs-audit"][..],
            "auto-task:docs-audit",
        ),
        (
            &["auto-task:docs-audit", "auto-task:", "no-diff-expected"][..],
            "auto-task:docs-audit",
        ),
        (&["auto-task:", "no-diff-expected"][..], "no-diff"),
    ] {
        assert_eq!(work_class(&tags(task_tags)), expected, "{task_tags:?}");
    }
}

fn runtime() -> (TempDir, Run) {
    let root = tempfile::tempdir().expect("tempdir");
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = crate::composition::from_roots(&global, &workspace).expect("runtime");
    (root, runtime)
}

fn persisted_run(runtime: &Run, job: &str, input: Value) -> JobRun {
    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run(job, 1, Utc::now(), Some(input.clone()), None)
        .expect("insert run");
    crate::app::run::write_run_state(
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id.clone(), input),
    )
    .expect("seed run state");
    run
}

fn admitted(runtime: &Run, job: &str, task_id: &str, parent: Option<&str>, retried: bool) -> Value {
    let mut input = json!({ "task_ids": [task_id] });
    crate::app::run::pipeline::worker::class_capture::install_resource_class_admission(
        runtime.stored(),
        job,
        &mut input,
        parent,
        retried,
    );
    input
}

/// Editing the task's tags after its delivery started changes nothing for
/// that delivery's later runs; a new delivery sees the new tags.
#[test]
fn class_is_captured_once_per_delivery_and_survives_tag_edits() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &class_is_captured_once_per_delivery_and_survives_tag_edits,
    )) {
        return;
    }
    let (_root, runtime) = runtime();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Docs audit fixture".into(),
            tags: tags(&["auto-task:docs-audit", "no-diff-expected"]),
            complexity: TaskComplexity::Medium,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .expect("add task");

    let parent_input = admitted(&runtime, "task_auto_pipeline", &task.id, None, false);
    assert_eq!(
        parent_input[RESOURCE_CLASS_KEY]["work_class"],
        "auto-task:docs-audit"
    );
    assert_eq!(parent_input[RESOURCE_CLASS_KEY]["complexity"], "medium");
    assert_eq!(parent_input[RESOURCE_CLASS_KEY]["resumed"], false);
    let parent = persisted_run(&runtime, "task_auto_pipeline", parent_input.clone());

    task::update_task(
        &runtime,
        &task.id,
        TaskUpdateParams {
            tags: Some(Vec::new()),
            ..Default::default()
        },
    )
    .expect("edit tags");

    let child_input = admitted(
        &runtime,
        "task_gate_pipeline",
        &task.id,
        Some(&parent.run_id),
        false,
    );
    assert_eq!(
        child_input[RESOURCE_CLASS_KEY], parent_input[RESOURCE_CLASS_KEY],
        "a child of the delivery inherits its class"
    );
    let child = persisted_run(&runtime, "task_pr_pipeline", child_input);
    let class = crate::app::run::pipeline::worker::class_capture::delivery_resource_class(
        runtime.stored(),
        &child,
        false,
    )
    .expect("a delivery run has a class");
    assert_eq!(class.work_class, "auto-task:docs-audit");
    assert_eq!(class.complexity.as_deref(), Some("medium"));
    assert_eq!(
        json!(class.admitted_at),
        parent_input[RESOURCE_CLASS_KEY]["admitted_at"]
    );
    assert!(!class.resumed);

    let fresh = admitted(&runtime, "task_auto_pipeline", &task.id, None, false);
    assert_eq!(
        fresh[RESOURCE_CLASS_KEY]["work_class"], "change",
        "a new delivery"
    );

    // A caller cannot pick its own class for a fresh submission.
    let mut forged = json!({ "task_ids": [task.id] });
    forged[RESOURCE_CLASS_KEY] = json!({
        "task_id": task.id, "work_class": "no-diff", "admitted_at": Utc::now(), "resumed": false,
    });
    crate::app::run::pipeline::worker::class_capture::install_resource_class_admission(
        runtime.stored(),
        "task_auto_pipeline",
        &mut forged,
        None,
        false,
    );
    assert_eq!(forged[RESOURCE_CLASS_KEY]["work_class"], "change");

    // A resume keeps the class it carries and is marked for exclusion.
    let mut resumed = parent_input.clone();
    crate::app::run::pipeline::worker::class_capture::install_resource_class_admission(
        runtime.stored(),
        "task_auto_pipeline",
        &mut resumed,
        None,
        true,
    );
    assert_eq!(
        resumed[RESOURCE_CLASS_KEY]["work_class"],
        "auto-task:docs-audit"
    );
    assert_eq!(resumed[RESOURCE_CLASS_KEY]["resumed"], true);

    // Retried runs are told apart at the worker too.
    let retried = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run(
            "task_pr_pipeline",
            1,
            Utc::now(),
            Some(parent_input.clone()),
            Some(parent.run_id.clone()),
        )
        .expect("insert retry");
    assert!(
        crate::app::run::pipeline::worker::class_capture::delivery_resource_class(
            runtime.stored(),
            &retried,
            false
        )
        .unwrap()
        .resumed
    );
    assert!(
        crate::app::run::pipeline::worker::class_capture::delivery_resource_class(
            runtime.stored(),
            &parent,
            true
        )
        .unwrap()
        .resumed,
        "adopted"
    );

    // Non-delivery jobs record nothing.
    let pilot = persisted_run(
        &runtime,
        "task_pilot_pipeline",
        json!({ "task_id": task.id }),
    );
    assert!(
        crate::app::run::pipeline::worker::class_capture::delivery_resource_class(
            runtime.stored(),
            &pilot,
            false
        )
        .is_none()
    );
}

/// A worker that resolved no scope (containment off, no user manager, macOS)
/// starts no sampler, writes no rows and logs nothing at warn or above. One
/// that resolved a scope records its minutes.
#[cfg(target_os = "linux")]
#[test]
fn worker_without_a_scope_records_nothing_and_logs_nothing() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &worker_without_a_scope_records_nothing_and_logs_nothing,
    )) {
        return;
    }
    use crate::app::run::WorkerScopeCgroup;

    let (root, runtime) = runtime();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Scope fixture".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .expect("add task");
    let input = admitted(&runtime, "task_pr_pipeline", &task.id, None, false);
    let run = persisted_run(&runtime, "task_pr_pipeline", input);
    let store = runtime.stored().sqlite_store().unwrap();
    let workspace_id = runtime.base().workspace_id().unwrap();

    let log = root.path().join("warnings.log");
    let writer = std::fs::File::create(&log).unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || writer.try_clone().unwrap())
        .finish();
    let sampler = tracing::subscriber::with_default(subscriber, || {
        crate::app::run::pipeline::worker::usage::sampler::start_resource_sampler_in(
            runtime.stored(),
            None,
            &run,
            false,
        )
    });
    assert!(sampler.is_none());
    assert!(
        store
            .read()
            .unwrap()
            .resource_usage()
            .run_minutes(&workspace_id, &run.run_id)
            .unwrap()
            .is_empty()
    );
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "", "no warning");

    // Not in a worker scope: `/proc/self/cgroup` names a service.
    assert!(
        WorkerScopeCgroup::from_proc_cgroup(
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/orbit.service\n",
            root.path(),
        )
        .is_none()
    );

    let path = format!("app.slice/orbit-worker-{}-0000abcd.scope", run.run_id);
    let scope_dir = root.path().join("cgroup").join(&path);
    std::fs::create_dir_all(&scope_dir).unwrap();
    std::fs::write(scope_dir.join("cpu.stat"), "usage_usec 10\n").unwrap();
    std::fs::write(scope_dir.join("memory.current"), "4096\n").unwrap();
    std::fs::write(scope_dir.join("memory.stat"), "file 1024\nshmem 0\n").unwrap();
    let scope =
        WorkerScopeCgroup::from_proc_cgroup(&format!("0::/{path}\n"), &root.path().join("cgroup"));
    drop(
        crate::app::run::pipeline::worker::usage::sampler::start_resource_sampler_in(
            runtime.stored(),
            scope,
            &run,
            false,
        )
        .expect("a scoped delivery samples"),
    );
    let rows = store
        .read()
        .unwrap()
        .resource_usage()
        .run_minutes(&workspace_id, &run.run_id)
        .unwrap();
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(rows[0].memory_bytes, 3072);
    assert_eq!(rows[0].task_id, task.id);
    assert_eq!(rows[0].complexity.as_deref(), Some("low"));
}

/// A worker that runs inside another run's `orbit-worker-*` scope (chained or
/// uncontained) must not sample that scope as its own, nor blame its limit
/// hits on itself; its own scope still records both.
#[cfg(target_os = "linux")]
#[test]
fn foreign_worker_scope_is_ignored_for_sampling_and_limit_attribution() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &foreign_worker_scope_is_ignored_for_sampling_and_limit_attribution,
    )) {
        return;
    }
    use crate::app::run::WorkerScopeCgroup;
    use crate::app::run::pipeline::worker::audit::record_worker_resource_limit_in;
    use crate::app::run::pipeline::worker::scope::WORKER_RESOURCE_LIMIT_ERROR_CODE;
    use crate::app::run::pipeline::worker::usage::sampler::start_resource_sampler_in;
    use orbit_common::OrbitError;

    let (root, runtime) = runtime();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Foreign scope fixture".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .expect("add task");
    let store = runtime.stored().sqlite_store().unwrap();
    let workspace_id = runtime.base().workspace_id().unwrap();
    let cgroup_root = root.path().join("cgroup");

    let scope_in = |unit: &str| {
        let path = format!("app.slice/{unit}");
        let dir = cgroup_root.join(&path);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cpu.stat"), "usage_usec 10\n").unwrap();
        std::fs::write(dir.join("memory.current"), "4096\n").unwrap();
        std::fs::write(dir.join("memory.stat"), "file 1024\nshmem 0\n").unwrap();
        std::fs::write(dir.join("memory.events"), "oom_kill 1\n").unwrap();
        std::fs::write(dir.join("memory.max"), "8192\n").unwrap();
        WorkerScopeCgroup::from_proc_cgroup(&format!("0::/{path}\n"), &cgroup_root)
            .expect("a worker scope")
    };

    let failure = OrbitError::Io("worker failed".into());
    for own in [false, true] {
        let input = admitted(&runtime, "task_pr_pipeline", &task.id, None, false);
        let run = persisted_run(&runtime, "task_pr_pipeline", input);
        let unit = if own {
            format!("orbit-worker-{}-0000abcd.scope", run.run_id)
        } else {
            "orbit-worker-jrun-20200101-0000-ff-0000abcd.scope".to_string()
        };
        let scope = scope_in(&unit);
        assert_eq!(scope.belongs_to_run(&run.run_id), own, "{unit}");

        let sampler = start_resource_sampler_in(runtime.stored(), Some(scope.clone()), &run, false);
        assert_eq!(sampler.is_some(), own, "sampler for {unit}");
        drop(sampler);
        let rows = store
            .read()
            .unwrap()
            .resource_usage()
            .run_minutes(&workspace_id, &run.run_id)
            .unwrap();
        assert_eq!(rows.len(), usize::from(own), "{unit}: {rows:#?}");

        record_worker_resource_limit_in(
            runtime.stored(),
            &run,
            Some(scope),
            Utc::now(),
            Utc::now(),
            Err(&failure),
        );
        let settled = runtime
            .stored()
            .stores()
            .jobs()
            .get_job_run(&run.run_id)
            .unwrap()
            .expect("run");
        let attributed = settled
            .steps
            .iter()
            .any(|step| step.error_code.as_deref() == Some(WORKER_RESOURCE_LIMIT_ERROR_CODE));
        assert_eq!(attributed, own, "limit attribution for {unit}");
    }
}
