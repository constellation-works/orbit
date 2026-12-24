//! An executor `host_os` narrows the task's effective OS requirement.
//!
//! The fixture composes the host OS, so a muse crew waits on Linux and is
//! admitted on macOS whether this process runs on either.

mod readiness;

use orbit_common::OrbitError;
use orbit_core::app::run::{CompletionPolicy, ShipMode};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::bootstrap::init::{InitOptions, init_workspace_at_root};
use orbit_core::runtime::Run;
use orbit_engine::Dispatch;
use orbit_engine::Recovery;
use orbit_tools::ToolContext;
use orbit_types::task::HostOs;
use orbit_types::task::{Task, TaskComplexity, TaskStatus};
use orbit_types::workflow::{ExecutorDef, ExecutorType, JobRunState, JobRunTrigger, PipelineState};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use tempfile::TempDir;

/// Muse weighs far more than sol. A Linux draw still selects sol, because the
/// muse executor's `host_os` removes muse-wonder before the draw.
const POOL: &str = r#"
[workflow]
default_crew = "sol"
medium_complexity_crews = ["muse-wonder:1000", "sol:1"]

[crews.sol]
model = "gpt-6.1-sol"
provider = "codex"

[crews.muse-wonder]
model = "muse-spark-1.3"
provider = "muse"
"#;

/// No pool. The default crew's executor cannot run on Linux.
const DEFAULT_MUSE: &str = r#"
[workflow]
default_crew = "muse-wonder"

[crews.sol]
model = "gpt-6.1-sol"
provider = "codex"

[crews.muse-wonder]
model = "muse-spark-1.3"
provider = "muse"
"#;

const WAIT: &str = "waits for a macos host (crew muse-wonder)";

fn runtime_on(os: HostOs, config: &str) -> (TempDir, Run) {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("config.toml"), config).unwrap();
    let runtime = orbit_core::runtime::with_host_os(
        orbit_core::runtime::with_host_resource_probe(
            orbit_core::composition::from_roots(&global, &workspace).expect("build runtime"),
            super::dispatch_admission::PressureProbe::calm(),
        ),
        Some(os),
    );
    // A fresh runtime has no executor store. This fixture explicitly installs
    // a macOS-only muse declaration to exercise the general `host_os`
    // contract; the shipped muse asset itself is unrestricted.
    declare_muse_macos(&runtime);
    (root, runtime)
}

/// An explicitly constrained muse executor: macOS only. Other providers stay undeclared.
pub(crate) fn declare_muse_macos(runtime: &Run) {
    runtime
        .stored()
        .upsert_executor_def(&ExecutorDef {
            name: "muse".to_string(),
            executor_type: ExecutorType::DirectAgent,
            command: Some("muse".to_string()),
            args: Vec::new(),
            inspection_args: None,
            image_input: None,
            stdout_format: None,
            model_pair_override: None,
            model_flag: None,
            timeout_seconds: None,
            auth_probe: None,
            env: Default::default(),
            sandbox: None,
            allow_fallback: false,
            host_os: Some(BTreeSet::from([HostOs::Macos])),
            created_at: None,
            updated_at: None,
        })
        .expect("seed muse host_os");
}

fn add(runtime: &Run, title: &str, crew: Option<&str>, tags: &[&str]) -> Result<Task, OrbitError> {
    let file = format!("fixture-{title}.txt");
    std::fs::write(runtime.base().paths().repo_root.join(&file), "fixture\n").unwrap();
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.to_string(),
            description: format!("Fixture task: {title}"),
            acceptance_criteria: vec!["Fixture task is observable.".to_string()],
            plan: "Fixture plan.".to_string(),
            tags: tags.iter().map(ToString::to_string).collect(),
            complexity: TaskComplexity::Medium,
            context_files: vec![format!("file:{file}")],
            status: Some(TaskStatus::Backlog),
            crew: crew.map(str::to_string),
            ..Default::default()
        },
    )
}

fn backlog(runtime: &Run) -> Value {
    orbit_core::test_support::EngineHost::new(runtime)
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            ToolContext::default(),
        )
        .expect("list backlog tasks")
}

fn admitted(output: &Value) -> Vec<String> {
    output["task_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_string())
        .collect()
}

fn excluded<'a>(output: &'a Value, task: &str) -> Option<&'a Value> {
    output["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == task)
}

fn running_run(runtime: &Run) -> String {
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run(
            "workspace_auto_pipeline",
            1,
            chrono::Utc::now(),
            Some(json!({})),
            None,
        )
        .expect("run");
    orbit_core::app::run::write_run_state(
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id, json!({})),
    )
    .expect("run state");
    jobs.mark_job_run_running(&run.run_id, chrono::Utc::now(), std::process::id())
        .expect("running");
    run.run_id
}

fn ship(runtime: &Run, task: &str) -> OrbitError {
    orbit_core::app::run::submit_ship_run(
        runtime,
        orbit_core::app::run::ShipRunRequest {
            mode: ShipMode::Local,
            base_branch: Some("main"),
            task_ids: &[task.to_string()],
            completion: CompletionPolicy::Review,
            allowed_crews: &[],
            actor: Some("test"),
            claim_token: None,
            trigger: JobRunTrigger::cli(),
            ..Default::default()
        },
    )
    .expect_err("a fixture without job assets never submits a run")
}

/// Linux discovery, the local drain and an explicit ship leave a muse crew
/// waiting, and do not redraw it. A macOS host admits it. The pool draw skips
/// muse-wonder even though it carries almost all of the weight.
fn a_linux_host_waits_on_a_muse_crew_and_a_macos_host_admits_it() {
    let (_root, linux) = runtime_on(HostOs::Linux, POOL);
    let drawn = add(&linux, "drawn", None, &[]).expect("pool draw");
    assert_eq!(
        drawn.crew.as_deref(),
        Some("sol"),
        "muse-wonder is not drawn on Linux"
    );
    let muse = add(&linux, "muse", Some("muse-wonder"), &[]).expect("explicit crew");
    assert_eq!(muse.crew.as_deref(), Some("muse-wonder"));

    let discovered = backlog(&linux);
    assert_eq!(
        admitted(&discovered),
        vec![drawn.id.clone()],
        "{discovered}"
    );
    let skipped = excluded(&discovered, &muse.id).expect("muse is excluded");
    assert_eq!(skipped["reason"], "host_os_mismatch", "{discovered}");
    assert_eq!(skipped["detail"], WAIT, "{discovered}");
    assert_eq!(
        task::get_task(linux.stored(), &muse.id)
            .unwrap()
            .crew
            .as_deref(),
        Some("muse-wonder"),
        "an explicit muse crew is not redrawn"
    );

    let drain = running_run(&linux);
    let wave = orbit_core::test_support::EngineHost::new(&linux)
        .run_deterministic(
            "classify_workspace_auto_tasks",
            &json!({}),
            &json!({"run_id": drain, "max_active_leaf_runs": 4}),
            ToolContext::default(),
        )
        .expect("classify");
    assert_eq!(wave["loose_task_ids"], json!([drawn.id]), "{wave}");
    let pass = orbit_core::app::run::read_run_state(linux.stored(), &drain)
        .unwrap()
        .unwrap()
        .pull_drain
        .drain_last_pass
        .expect("last pass");
    let waiting = pass
        .excluded
        .iter()
        .find(|entry| entry.task_id == muse.id)
        .expect("the pass records the muse task");
    assert_eq!(waiting.reason.as_deref(), Some("host_os_mismatch"));
    assert_eq!(waiting.detail.as_deref(), Some(WAIT));

    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&linux, &[], None, 50, &[])
            .unwrap();
    let entry = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == muse.id.as_str())
        .expect("readiness lists the muse task");
    assert_eq!(entry["reason"], "host_os_mismatch", "{readiness}");
    assert_eq!(entry["detail"], WAIT, "{readiness}");
    let warning = task::host_os_backlog_warning(&linux).expect("drain start warns");
    assert!(
        warning.contains(&format!("{} {WAIT}", muse.id)),
        "{warning}"
    );

    let refused = ship(&linux, &muse.id);
    assert!(
        matches!(&refused, OrbitError::PolicyDenied(message) if message.contains(WAIT)),
        "{refused}"
    );
    let jobs = orbit_core::runtime::JobRuns::shared(
        linux.stored().sqlite_store().unwrap(),
        linux.base().workspace_id().unwrap(),
    );
    assert!(
        jobs.list_job_runs("task_auto_pipeline").unwrap().is_empty(),
        "a refused ship starts nothing"
    );

    let mac = orbit_core::runtime::with_host_os(linux.clone(), Some(HostOs::Macos));
    assert_eq!(
        admitted(&backlog(&mac)),
        vec![drawn.id.clone(), muse.id.clone()]
    );
    let mac_drain = running_run(&mac);
    let mac_wave = orbit_core::test_support::EngineHost::new(&mac)
        .run_deterministic(
            "classify_workspace_auto_tasks",
            &json!({}),
            &json!({"run_id": mac_drain, "max_active_leaf_runs": 4}),
            ToolContext::default(),
        )
        .expect("classify on macOS");
    assert_eq!(
        mac_wave["loose_task_ids"],
        json!([drawn.id, muse.id]),
        "{mac_wave}"
    );
    assert!(task::host_os_backlog_warning(&mac).is_none());
    assert_eq!(
        task::get_task(mac.stored(), &muse.id)
            .unwrap()
            .crew
            .as_deref(),
        Some("muse-wonder")
    );
}

/// `os:linux` assigned to a macOS-only crew is refused before it is stored.
fn an_empty_os_intersection_is_refused_on_add_and_update() {
    let (_root, linux) = runtime_on(HostOs::Linux, POOL);
    let reason = "crew `muse-wonder` (executor `muse`, host_os: macos) does not intersect \
         the task's tags `os:linux`; no host can run it";
    let refused = add(&linux, "conflict", Some("muse-wonder"), &["os:linux"])
        .expect_err("no host can run this assignment");
    assert!(
        matches!(&refused, OrbitError::InvalidInput(message) if message.contains(reason)),
        "{refused}"
    );
    assert!(
        task::list_tasks(linux.stored()).unwrap().is_empty(),
        "nothing was stored"
    );

    let stored = add(&linux, "stored", Some("sol"), &["os:linux"]).expect("sol runs on linux");
    let update = orbit_core::adapter::tool_execution::run_tool(
        &linux,
        "orbit.task.update",
        json!({
            "id": stored.id,
            "crew": "muse-wonder",
            "model": "codex",
        }),
    )
    .expect_err("retargeting onto muse does not intersect os:linux");
    assert!(
        matches!(&update, OrbitError::InvalidInput(message) if message.contains(reason)),
        "{update}"
    );
    let kept = task::get_task(linux.stored(), &stored.id).unwrap();
    assert_eq!(kept.crew.as_deref(), Some("sol"));
    assert_eq!(kept.tags, vec!["os:linux".to_string()]);
}

/// Replay an empty delivery job in the foreground: real automatic crew
/// admission runs, but no worker or provider is launched.
fn select_task_crew(runtime: &Run, task: &str) -> Result<Value, OrbitError> {
    let jobs_dir = runtime.base().paths().global_dir.join("resources/jobs");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    std::fs::write(
        jobs_dir.join("task_auto_pipeline.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: task_auto_pipeline\nspec:\n  state: enabled\n  steps: []\n",
    ).unwrap();
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );
    let source = jobs
        .insert_job_run(
            "task_auto_pipeline",
            1,
            chrono::Utc::now(),
            Some(json!({"task_ids": [task]})),
            None,
        )
        .unwrap();
    jobs.mark_job_run_running(&source.run_id, chrono::Utc::now(), std::process::id())
        .unwrap();
    jobs.finalize_job_run(
        &source.run_id,
        JobRunState::Failed,
        chrono::Utc::now(),
        Some(1),
    )
    .unwrap();
    let before = jobs.list_job_runs("task_auto_pipeline").unwrap().len();
    let replay = orbit_core::app::run::replay_job_run(runtime, &source.run_id);
    if replay.is_err() {
        assert_eq!(
            jobs.list_job_runs("task_auto_pipeline").unwrap().len(),
            before,
            "refusal precedes delivery run insertion"
        );
    }
    let replay = replay?;
    assert!(replay.success, "{replay:?}");
    Ok(jobs
        .get_job_run(&replay.run_id)
        .unwrap()
        .unwrap()
        .input
        .unwrap())
}

fn install_discovery_worker(runtime: &Run) {
    let worker = "host_os_executor::discovery_gate_worker";
    orbit_common::test_env::assert_child_test_exists(worker);
    orbit_core::test_support::install_substitute_pipeline_worker([
        "env".to_string(),
        format!(
            "ORBIT_TEST_OS_GLOBAL={}",
            runtime.base().paths().global_dir.display()
        ),
        format!(
            "ORBIT_TEST_OS_WORKSPACE={}",
            runtime.base().paths().orbit_dir.display()
        ),
        "ORBIT_TEST_OS_RUN={run_id}".to_string(),
        std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        "--exact".into(),
        worker.into(),
        "--ignored".into(),
        "--nocapture".into(),
    ]);
}

/// A substitute gate worker executes only the deterministic fixture job. The
/// real coordinator still performs admission, discovery and child dispatch.
#[test]
#[ignore = "entry point for the host OS pipeline fixture worker"]
fn discovery_gate_worker() {
    let global = std::env::var_os("ORBIT_TEST_OS_GLOBAL").unwrap();
    let workspace = std::env::var_os("ORBIT_TEST_OS_WORKSPACE").unwrap();
    let run = std::env::var("ORBIT_TEST_OS_RUN").unwrap();
    let runtime = orbit_core::runtime::with_host_os(
        orbit_core::runtime::with_host_resource_probe(
            orbit_core::composition::from_roots(
                std::path::Path::new(&global),
                std::path::Path::new(&workspace),
            )
            .unwrap(),
            super::dispatch_admission::PressureProbe::calm(),
        ),
        Some(HostOs::Linux),
    );
    install_discovery_worker(&runtime);
    orbit_core::app::run::execute_pipeline_run_worker(&runtime, &run).unwrap();
}

/// Exercise the shipped list/validate/fan-out path, rather than an empty job
/// that proves only initial admission. No provider or delivery is launched.
fn a_supported_explicit_run_crew_survives_discovery_and_replay() {
    let (_root, linux) = runtime_on(HostOs::Linux, DEFAULT_MUSE);
    let task = add(&linux, "run-override", None, &[]).unwrap();
    assert_eq!(task.crew, None);
    let resources = linux.base().paths().global_dir.join("resources");
    std::fs::create_dir_all(resources.join("jobs")).unwrap();
    std::fs::create_dir_all(resources.join("activities")).unwrap();
    for name in [
        "list_backlog_tasks",
        "validate_bundles",
        "invoke_and_wait",
        "pipeline_success_guard",
    ] {
        std::fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("assets/activities/{name}.yaml")),
            resources.join(format!("activities/{name}.yaml")),
        )
        .unwrap();
    }
    let job_path = resources.join("jobs/task_auto_pipeline.yaml");
    let shipped = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/jobs/task_auto_pipeline.yaml"),
    )
    .unwrap();
    let mut job: Value = serde_yaml::from_str(&shipped).unwrap();
    // Bound a broken fixture worker without changing discovery or dispatch.
    job["spec"]["steps"][2]["fan_out"]["worker"]["default_input"]["timeout_seconds"] = json!(30);
    std::fs::write(&job_path, serde_yaml::to_string(&job).unwrap()).unwrap();
    std::fs::write(resources.join("jobs/task_gate_pipeline.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: task_gate_pipeline\nspec:\n  state: enabled\n  steps: []\n",
    ).unwrap();
    install_discovery_worker(&linux);
    let jobs = orbit_core::runtime::JobRuns::shared(
        linux.stored().sqlite_store().unwrap(),
        linux.base().workspace_id().unwrap(),
    );
    // Ordinary submission captures the explicit selection before discovery.
    // Replay then keeps that choice and exercises the same shipped steps.
    let submitted = orbit_core::app::run::submit_pipeline_run(
        &linux,
        "task_auto_pipeline",
        json!({"task_ids": [task.id], "crew": "sol", "mode": "local"}),
        None,
        Some("test"),
    )
    .unwrap();
    let waited = orbit_core::adapter::tool_execution::run_tool(
        &linux,
        "orbit.pipeline.wait",
        json!({"run_ids": [submitted.run_id], "timeout_seconds": 60}),
    )
    .unwrap();
    assert_eq!(
        jobs.get_job_run(&submitted.run_id).unwrap().unwrap().state,
        JobRunState::Success,
        "{waited}"
    );
    let original_children = jobs.list_job_runs("task_gate_pipeline").unwrap();
    assert_eq!(
        original_children.len(),
        1,
        "the original explicit submission dispatches a gate"
    );
    assert_eq!(original_children[0].input.as_ref().unwrap()["crew"], "sol");
    let replay = orbit_core::app::run::replay_job_run(&linux, &submitted.run_id).unwrap();
    assert!(replay.success, "{replay:?}");
    assert_eq!(
        admitted(&replay.pipeline["list_backlog"]),
        vec![task.id.clone()],
        "{replay:?}"
    );
    assert_eq!(replay.pipeline["validate_bundles"]["bundle_count"], 1);
    let input = jobs
        .get_job_run(&replay.run_id)
        .unwrap()
        .unwrap()
        .input
        .unwrap();
    assert_eq!(input["crew_selection"]["source"], "explicit");
    assert_eq!(input["crew_selection"]["crew"], "sol");
    assert_eq!(jobs.list_job_runs("task_gate_pipeline").unwrap().len(), 2);
    let child_id = replay.pipeline["gate_results"][0]["run_id"]
        .as_str()
        .unwrap();
    let child = jobs.get_job_run(child_id).unwrap().unwrap();
    assert_eq!(child.state, JobRunState::Success);
    let child_input = child.input.as_ref().unwrap();
    assert_eq!(child_input["crew"], "sol");
    assert_eq!(child_input["crew_selection"], input["crew_selection"]);

    // A frozen choice is scoped to its task and cannot erase task pins or
    // OS tags, even when a caller names additional tasks at discovery.
    let pinned = add(&linux, "pinned", Some("muse-wonder"), &[]).unwrap();
    let tagged = add(&linux, "tagged", None, &["os:macos"]).unwrap();
    let other = add(&linux, "other", None, &[]).unwrap();
    let listed = orbit_core::test_support::EngineHost::new(&linux)
        .run_deterministic("list_backlog_tasks", &json!({}),
        &json!({"run_id": replay.run_id, "task_ids": [task.id, pinned.id, tagged.id, other.id]}),
        ToolContext::default()).unwrap();
    assert_eq!(admitted(&listed), vec![task.id.clone()]);
    for id in [&pinned.id, &tagged.id, &other.id] {
        assert_eq!(
            excluded(&listed, id).unwrap()["reason"],
            "host_os_mismatch",
            "{listed}"
        );
    }
    // The task records the crew its run used [ORB-19416], under an automatic
    // source, so the override does not pin it.
    let recorded = task::get_task(linux.stored(), &task.id).unwrap();
    assert_eq!(recorded.crew.as_deref(), Some("sol"));
    assert_eq!(
        recorded
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("redraw:run_crew"),
        "run override does not pin the task"
    );
    // Even a matching frozen selection does not release a task's stored pin
    // or its tags if either changes after admission.
    for update in [
        json!({"crew": "muse-wonder"}),
        json!({"crew": "sol", "tags": ["os:macos"]}),
    ] {
        let mut update = update;
        update["id"] = json!(task.id);
        update["model"] = json!("codex");
        orbit_core::adapter::tool_execution::run_tool(&linux, "orbit.task.update", update).unwrap();
        let listed = orbit_core::test_support::EngineHost::new(&linux)
            .run_deterministic(
                "list_backlog_tasks",
                &json!({}),
                &json!({"run_id": replay.run_id, "task_ids": [task.id]}),
                ToolContext::default(),
            )
            .unwrap();
        assert!(admitted(&listed).is_empty(), "{listed}");
        assert_eq!(
            excluded(&listed, &task.id).unwrap()["reason"],
            "host_os_mismatch"
        );
    }
}

/// Unsupported defaults stay unpinned but cannot be recovered by a later
/// automatic draw, including when host filtering empties a configured pool.
fn an_excluded_default_crew_is_not_pinned() {
    for pool in [
        "",
        "medium_complexity_crews = [\"muse-wonder\"]",
        "medium_complexity_crews = [\"muse-wonder\"]\n[workflow.purpose_crews]\nbaseline_red_repair = [\"muse-wonder\"]",
    ] {
        let config = DEFAULT_MUSE.replace(
            "default_crew = \"muse-wonder\"",
            &format!("default_crew = \"muse-wonder\"\n{pool}"),
        );
        let (_root, linux) = runtime_on(HostOs::Linux, &config);
        let tags = if pool.contains("purpose_crews") {
            vec!["baseline-red-repair"]
        } else {
            vec![]
        };
        let unpinned = add(&linux, "unpinned", None, &tags).expect("creation stays possible");
        assert_eq!(unpinned.crew, None, "the excluded default is not pinned");
        let refused = select_task_crew(&linux, &unpinned.id)
            .expect_err("automatic draw must refuse the unsupported default");
        assert!(
            matches!(&refused, OrbitError::PolicyDenied(message) if message.contains(WAIT)),
            "{refused}"
        );
        let discovered = backlog(&linux);
        assert!(admitted(&discovered).is_empty(), "{discovered}");
        let withheld = excluded(&discovered, &unpinned.id).unwrap();
        assert_eq!(withheld["reason"], "host_os_mismatch", "{discovered}");
        assert!(
            withheld["detail"].as_str().unwrap().contains(WAIT),
            "{discovered}"
        );

        if pool.is_empty() {
            let explicit = orbit_core::test_support::EngineHost::new(&linux)
                .run_deterministic(
                    "list_backlog_tasks",
                    &json!({}),
                    &json!({"task_ids": [unpinned.id]}),
                    ToolContext::default(),
                )
                .unwrap();
            assert!(admitted(&explicit).is_empty(), "{explicit}");
            assert_eq!(
                excluded(&explicit, &unpinned.id).unwrap()["reason"],
                "host_os_mismatch"
            );
            let warning =
                task::host_os_backlog_warning(&linux).expect("the drain explains its wait");
            assert!(warning.contains(WAIT), "{warning}");
            let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
                &linux,
                &[],
                None,
                50,
                &[],
            )
            .unwrap();
            let entry = readiness["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["task_id"] == unpinned.id)
                .unwrap();
            assert_eq!(entry["reason"], "host_os_mismatch", "{readiness}");
            let run = running_run(&linux);
            let wave = orbit_core::test_support::EngineHost::new(&linux)
                .run_deterministic(
                    "classify_workspace_auto_tasks",
                    &json!({}),
                    &json!({"run_id": run, "max_active_leaf_runs": 4}),
                    ToolContext::default(),
                )
                .unwrap();
            assert_eq!(wave["loose_task_ids"], json!([]), "{wave}");
            let refused = ship(&linux, &unpinned.id);
            assert!(
                matches!(&refused, OrbitError::PolicyDenied(message) if message.contains(WAIT)),
                "{refused}"
            );
        }
        let mac = orbit_core::runtime::with_host_os(linux.clone(), Some(HostOs::Macos));
        assert!(admitted(&backlog(&mac)).contains(&unpinned.id));
        let selected = select_task_crew(&mac, &unpinned.id)
            .expect("macOS draws the default or supported pool");
        assert_eq!(selected["crew_selection"]["crew"], "muse-wonder");
        let pinned = add(&mac, "pinned", None, &tags).expect("macOS pins the default or pool");
        assert_eq!(pinned.crew.as_deref(), Some("muse-wonder"));
        if pool.is_empty() {
            // Also exercise the default-provenance fallback, rather than only
            // the unassigned-task fallback above.
            let refused = select_task_crew(&linux, &pinned.id)
                .expect_err("a default assignment is not redrawn onto an unsupported default");
            assert!(
                matches!(&refused, OrbitError::PolicyDenied(message) if message.contains(WAIT)),
                "{refused}"
            );
        }
    }
    let config = POOL.replace("default_crew = \"sol\"", "default_crew = \"muse-wonder\"");
    let (_root, linux) = runtime_on(HostOs::Linux, &config);
    let supported = add(&linux, "supported", None, &[]).unwrap();
    assert_eq!(supported.crew.as_deref(), Some("sol"));
    assert!(admitted(&backlog(&linux)).contains(&supported.id));
    assert_eq!(
        select_task_crew(&linux, &supported.id).unwrap()["crew_selection"]["crew"],
        "sol",
        "a supported pool remains usable beneath an unsupported default"
    );
}

/// Both ordinary and native-inspection activity defaults obey executor host_os.
/// Undeclared executors and explicit task pins keep their existing behavior.
fn activity_defaults_and_unrestricted_crews_remain_consistent() {
    let config = DEFAULT_MUSE
        .replace("provider = \"muse\"", "provider = \"codex\"")
        .replace(
            "default_crew = \"muse-wonder\"",
            "default_crew = \"muse-wonder\"\nmedium_complexity_crews = [\"muse-wonder\"]\n[workflow.purpose_crews]\nfailure_recovery = [\"muse-wonder\"]",
        );
    let (_root, linux) = runtime_on(HostOs::Linux, &config);
    let mut executor = linux
        .stored()
        .list_executor_defs()
        .unwrap()
        .into_iter()
        .find(|def| def.name == "muse")
        .unwrap();
    executor.name = "codex".into();
    linux.stored().upsert_executor_def(&executor).unwrap();
    for (key, inspection) in [
        ("workflow.medium_complexity_crews", false),
        ("workflow.medium_complexity_crews", true),
        ("workflow.purpose_crews.failure_recovery", false),
        ("workflow.purpose_crews.failure_recovery", true),
    ] {
        let run = running_run(&linux);
        let mut input = json!({"run_id": run, "crew_config_key": key});
        if inspection {
            input["inspection_revision"] = json!("fixture-revision");
            input["partition_index"] = json!(0);
        }
        let refused = orbit_core::test_support::EngineHost::new(&linux)
            .agent_crew_config_for_input(&input)
            .expect_err("unsupported activity default is refused");
        assert!(refused.to_string().contains(WAIT), "{refused}");
        assert!(
            orbit_core::app::run::read_run_state(linux.stored(), &run)
                .unwrap()
                .unwrap()
                .activity_crew_draws
                .is_empty()
        );
        let mac = orbit_core::runtime::with_host_os(linux.clone(), Some(HostOs::Macos));
        let selected = orbit_core::test_support::EngineHost::new(&mac)
            .agent_crew_config_for_input(&input)
            .unwrap()
            .unwrap();
        assert_eq!(selected.model.as_deref(), Some("muse-spark-1.3"));
    }
    executor.host_os = None;
    linux.stored().upsert_executor_def(&executor).unwrap();
    let unbounded = add(&linux, "unbounded", None, &[]).unwrap();
    assert_eq!(unbounded.crew.as_deref(), Some("muse-wonder"));
    assert!(admitted(&backlog(&linux)).contains(&unbounded.id));
    assert_eq!(
        select_task_crew(&linux, &unbounded.id).unwrap()["crew_selection"]["crew"],
        "muse-wonder"
    );
    let explicit = add(&linux, "explicit", Some("sol"), &[]).unwrap();
    assert_eq!(
        select_task_crew(&linux, &explicit.id).unwrap()["crew_selection"]["crew"],
        "sol"
    );
}

/// Public init loads the shipped declarations: the seeded muse sandbox is
/// translated for this host, and operator choices survive refresh.
fn init_seeds_host_os_and_preserves_operator_constraints() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let seed = || {
        init_workspace_at_root(
            &orbit_common::EnvSnapshot::capture(),
            &global,
            InitOptions {
                global_only: true,
                refresh_defaults: true,
                ..Default::default()
            },
        )
        .expect("seed defaults through public init");
    };
    seed();
    let store =
        orbit_store::FileStore::global_executor_def_store(global.join("resources/executors"));
    let defs = store
        .read()
        .executor_def()
        .list()
        .expect("load seeded catalog");
    assert!(defs.len() > 1, "the shipped catalog is more than muse");
    let muse = store
        .read()
        .executor_def()
        .get("muse")
        .unwrap()
        .expect("muse seeded");
    let expected_sandbox = match std::env::consts::OS {
        "linux" => Some(orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap),
        "macos" => Some(orbit_types::workflow::ExecutorSandboxKind::MacosSandboxExec),
        _ => muse.sandbox,
    };
    assert_eq!(muse.sandbox, expected_sandbox, "seeded muse sandbox");

    let mut customized = muse;
    customized.host_os = Some(BTreeSet::from([HostOs::Linux, HostOs::Macos]));
    store
        .write(|tx| tx.executor_def().put(&customized))
        .expect("operator host_os");
    seed();
    assert_eq!(
        store
            .read()
            .executor_def()
            .get("muse")
            .unwrap()
            .expect("muse present")
            .host_os,
        customized.host_os,
        "an operator-set host_os is not overwritten"
    );

    // Narrow the operator restriction and reseed. The shipped muse declaration
    // is unrestricted, which differs from this operator value, so a refresh
    // that overwrote the operator choice would surface as `None`.
    // (Clearing to `None` is not asserted: with an unrestricted shipped
    // declaration it cannot tell preservation from overwrite.)
    customized.host_os = Some(BTreeSet::from([HostOs::Linux]));
    store
        .write(|tx| tx.executor_def().put(&customized))
        .expect("narrow operator host_os");
    seed();
    assert_eq!(
        store
            .read()
            .executor_def()
            .get("muse")
            .unwrap()
            .expect("muse present")
            .host_os,
        customized.host_os,
        "an updated operator host_os survives refresh"
    );
}

/// The only medium crew is macOS-only, so the draw is deterministic.
const MUSE_ONLY_POOL: &str = r#"
[workflow]
default_crew = "sol"
medium_complexity_crews = ["muse-wonder"]

[crews.sol]
model = "gpt-6.1-sol"
provider = "codex"

[crews.muse-wonder]
model = "muse-spark-1.3"
provider = "muse"
"#;

/// Medium draws sol here; hard's only crew is macOS-only.
const RERATE_POOL: &str = r#"
[workflow]
default_crew = "sol"
medium_complexity_crews = ["sol"]
hard_complexity_crews = ["muse-wonder"]

[crews.sol]
model = "gpt-6.1-sol"
provider = "codex"

[crews.muse-wonder]
model = "muse-spark-1.3"
provider = "muse"
"#;

/// Record a settled execution claim by `machine_id` in this workspace's
/// claim rows, as a follower's pull would leave behind, aged `age_days`.
/// With no lifecycle row the claim reads as legacy: its creation time is
/// the reservation expiry minus the admission TTL.
fn seed_claim_evidence(runtime: &Run, machine_id: &str, age_days: i64) {
    let created = chrono::Utc::now() - chrono::Duration::days(age_days);
    let expires = created + chrono::Duration::seconds(14_400);
    let claim_id = format!("claim-evidence-{machine_id}-{age_days}");
    let payload = json!({
        "claim_id": claim_id,
        "task_id": "ORB-EVIDENCE-1",
        "request_id": claim_id,
        "executed_on": {"machine_id": machine_id, "machine_name": null},
        "run_context": {"run_id": "evidence", "job_name": "auto", "machine_name": null},
        "footprint": [],
        "reservation_id": claim_id,
        "reservation_expires_at": expires.to_rfc3339(),
        "phase": "landed",
    });
    let connection =
        rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
    connection
        .execute(
            "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at)
             VALUES (?1, 'distributed-execution-claim-v1', ?2, ?3, ?2, ?4)",
            rusqlite::params![
                runtime.base().workspace_id().unwrap(),
                claim_id,
                payload.to_string(),
                created.to_rfc3339(),
            ],
        )
        .unwrap();
}

/// A Linux owner can draw the macOS-only crew at creation and on a
/// complexity re-rate, with pool provenance, when a registered macOS host
/// serves this workspace: its execution claim here is recent. The drawn
/// task then waits on the Linux owner — excluded, never redrawn — and a
/// macOS host admits it. A registered Mac with no claim here changes
/// nothing, a follower whose last claim aged out of the window no longer
/// counts, and an explicit crew is kept either way.
fn a_linux_owner_with_a_macos_follower_draws_the_macos_only_crew() {
    const MAC: &str = "hm_fixture_mac";
    const UNRELATED: &str = "hm_fixture_unrelated";
    const STALE: &str = "hm_fixture_stale";
    let (_root, linux) = runtime_on(HostOs::Linux, MUSE_ONLY_POOL);
    seed_claim_evidence(&linux, MAC, 0);
    seed_claim_evidence(&linux, STALE, 8);
    let owner = orbit_core::runtime::with_registered_host_oses(
        linux.clone(),
        [(MAC.to_string(), HostOs::Macos)],
    );
    let drawn = add(&owner, "serving-drawn", None, &[]).expect("pool draw");
    assert_eq!(
        drawn.crew.as_deref(),
        Some("muse-wonder"),
        "a macOS follower serves the workspace, so the draw may pick muse-wonder"
    );
    assert_eq!(
        drawn
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("pool:medium"),
        "the draw records pool provenance"
    );

    // The Linux owner itself does not admit it and does not redraw it.
    let discovered = backlog(&owner);
    assert!(admitted(&discovered).is_empty(), "{discovered}");
    let skipped = excluded(&discovered, &drawn.id).expect("drawn task waits");
    assert_eq!(skipped["reason"], "host_os_mismatch", "{discovered}");
    assert_eq!(skipped["detail"], WAIT, "{discovered}");
    assert_eq!(
        task::get_task(owner.stored(), &drawn.id)
            .unwrap()
            .crew
            .as_deref(),
        Some("muse-wonder"),
        "the pool-drawn muse crew is not redrawn on the Linux owner"
    );

    // A macOS host admits the same task.
    let mac = orbit_core::runtime::with_host_os(linux.clone(), Some(HostOs::Macos));
    assert_eq!(admitted(&backlog(&mac)), vec![drawn.id.clone()]);

    // No macOS follower: the macOS-only pool is skipped and the default
    // chain answers, as before. An explicit crew is unaffected either way.
    let fallback = add(&linux, "no-follower", None, &[]).expect("fallback draw");
    assert_eq!(fallback.crew.as_deref(), Some("sol"));
    // A registered Mac with no claim in this workspace changes nothing:
    // registration alone is not service, even while another host's recent
    // claim sits in the same store.
    let unrelated_owner = orbit_core::runtime::with_registered_host_oses(
        linux.clone(),
        [(UNRELATED.to_string(), HostOs::Macos)],
    );
    let unrelated = add(&unrelated_owner, "unrelated-mac", None, &[]).expect("fallback draw");
    assert_eq!(
        unrelated.crew.as_deref(),
        Some("sol"),
        "an unrelated registered Mac never counts as serving"
    );
    // A follower whose last claim here is older than the window has aged
    // out and no longer counts either.
    let stale_owner = orbit_core::runtime::with_registered_host_oses(
        linux.clone(),
        [(STALE.to_string(), HostOs::Macos)],
    );
    let stale = add(&stale_owner, "stale-follower", None, &[]).expect("fallback draw");
    assert_eq!(
        stale.crew.as_deref(),
        Some("sol"),
        "a follower that stopped pulling ages out of the serving set"
    );
    let explicit = add(&linux, "explicit-muse", Some("muse-wonder"), &[]).expect("explicit");
    assert_eq!(explicit.crew.as_deref(), Some("muse-wonder"));

    // A complexity re-rate on the serving owner redraws into the hard pool's
    // macOS-only crew; without a follower it falls back to the default.
    let (_root2, rerate_linux) = runtime_on(HostOs::Linux, RERATE_POOL);
    seed_claim_evidence(&rerate_linux, MAC, 0);
    let rerate_owner = orbit_core::runtime::with_registered_host_oses(
        rerate_linux.clone(),
        [(MAC.to_string(), HostOs::Macos)],
    );
    let task = add(&rerate_owner, "rerated", None, &[]).expect("medium draw");
    assert_eq!(task.crew.as_deref(), Some("sol"));
    orbit_core::adapter::tool_execution::run_tool(
        &rerate_owner,
        "orbit.task.update",
        json!({"id": task.id, "complexity": "hard", "model": "codex"}),
    )
    .expect("complexity re-rate");
    let rerated = task::get_task(rerate_owner.stored(), &task.id).unwrap();
    assert_eq!(
        rerated.crew.as_deref(),
        Some("muse-wonder"),
        "the re-rate draw counts the macOS follower as serving"
    );
    assert_eq!(
        rerated
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("pool:hard")
    );

    let plain = add(&rerate_linux, "rerated-plain", None, &[]).expect("medium draw");
    orbit_core::adapter::tool_execution::run_tool(
        &rerate_linux,
        "orbit.task.update",
        json!({"id": plain.id, "complexity": "hard", "model": "codex"}),
    )
    .expect("complexity re-rate without a follower");
    assert_eq!(
        task::get_task(rerate_linux.stored(), &plain.id)
            .unwrap()
            .crew
            .as_deref(),
        Some("sol"),
        "without a macOS follower the re-rate falls back as before"
    );

    // Readiness names the registered macOS hosts and whether each pulls
    // here, and shows the OS wait a dependency would otherwise hide.
    let blocker = add(&owner, "unfinished-blocker", Some("sol"), &[]).unwrap();
    let dependent = task::add_task(
        &owner,
        TaskAddParams {
            title: "macos-dependent".to_string(),
            description: "Fixture task: macos-dependent".to_string(),
            acceptance_criteria: vec!["Fixture task is observable.".to_string()],
            plan: "Fixture plan.".to_string(),
            tags: vec!["os:macos".to_string()],
            complexity: TaskComplexity::Medium,
            status: Some(TaskStatus::Backlog),
            crew: Some("sol".to_string()),
            dependencies: vec![blocker.id.clone()],
            ..Default::default()
        },
    )
    .unwrap();
    let fleet_owner = orbit_core::runtime::with_registered_host_oses(
        linux.clone(),
        [
            (MAC.to_string(), HostOs::Macos),
            (STALE.to_string(), HostOs::Macos),
        ],
    );
    let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        &fleet_owner,
        &[drawn.id.clone(), dependent.id.clone()],
        None,
        50,
        &[],
    )
    .unwrap();
    let entry = |id: &str| {
        readiness["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["task_id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} missing: {readiness}"))
    };
    let fleet = "registered macos host(s): hm_fixture_mac pulling (claimed here within 7 days), \
                 hm_fixture_stale not pulling (no claim here within 7 days)";
    let waiting = entry(&drawn.id);
    assert_eq!(waiting["reason"], "host_os_mismatch", "{waiting}");
    assert_eq!(waiting["host_fleet"], fleet, "{waiting}");
    let dependent = entry(&dependent.id);
    assert_eq!(dependent["reason"], "unmet_dependency", "{dependent}");
    assert_eq!(
        dependent["host_os_wait"], "On this linux host: waits for a macos host (os:macos)",
        "{dependent}"
    );
    assert_eq!(dependent["host_fleet"], fleet, "{dependent}");
    let unregistered = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        &linux,
        std::slice::from_ref(&drawn.id),
        None,
        50,
        &[],
    )
    .unwrap();
    assert_eq!(
        unregistered["tasks"][0]["host_fleet"], "no registered host runs macos",
        "{unregistered}"
    );
}

/// Unreadable claim evidence is unknown, never proof that a registered host
/// has not pulled. Exercise the public readiness projection with a damaged
/// persisted claim, without adding a production fault-injection hook.
fn unreadable_claims_do_not_report_registered_hosts_as_not_pulling() {
    const MAC: &str = "hm_fixture_mac";
    let (_root, linux) = runtime_on(HostOs::Linux, POOL);
    let task = add(&linux, "unreadable-claims", Some("muse-wonder"), &[]).unwrap();
    seed_claim_evidence(&linux, MAC, 0);
    let owner =
        orbit_core::runtime::with_registered_host_oses(linux, [(MAC.to_string(), HostOs::Macos)]);
    assert!(owner.stored().serving_host_oses().contains(&HostOs::Macos));

    let connection =
        rusqlite::Connection::open(owner.base().global_root().join("orbit.db")).unwrap();
    assert_eq!(
        connection
            .execute(
                "UPDATE task_coordination_rows SET payload_json = '{}' WHERE workspace_id = ?1 AND kind = 'distributed-execution-claim-v1'",
                [owner.base().workspace_id().unwrap()],
            )
            .unwrap(),
        1
    );
    assert!(task::inspect_execution_claims(owner.stored()).is_err());
    assert_eq!(
        owner.stored().serving_host_oses(),
        BTreeSet::from([HostOs::Linux])
    );

    let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        &owner,
        std::slice::from_ref(&task.id),
        None,
        50,
        &[],
    )
    .unwrap();
    let waiting = &readiness["tasks"][0];
    assert_eq!(waiting["task_id"], task.id, "{readiness}");
    assert_eq!(waiting["reason"], "host_os_mismatch", "{waiting}");
    let fleet = waiting["host_fleet"].as_str().unwrap();
    assert!(
        !fleet.contains("not pulling") && !fleet.contains("no claim here"),
        "unreadable claim records cannot prove the registered host has no recent claim: {fleet}"
    );
    assert!(
        fleet.contains(MAC),
        "the registered host remains visible: {fleet}"
    );
    assert!(fleet.contains("claim records unreadable"), "{fleet}");
}

/// Automatic assignment filters by the effective tags before drawing, so a
/// serving follower cannot make a satisfiable Linux task or edit fail.
fn serving_host_draws_respect_effective_task_os_tags() {
    const MAC: &str = "hm_fixture_mac";
    let (_root, linux) = runtime_on(HostOs::Linux, MUSE_ONLY_POOL);
    seed_claim_evidence(&linux, MAC, 0);
    let owner = orbit_core::runtime::with_registered_host_oses(
        linux.clone(),
        [(MAC.to_string(), HostOs::Macos)],
    );
    let fallback = add(&owner, "linux-fallback", None, &[" OS:LiNuX "])
        .expect("a macOS-only pool must fall back for a Linux-only task");
    assert_eq!(fallback.crew.as_deref(), Some("sol"));
    assert_eq!(
        fallback
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("default")
    );

    let untagged = add(&owner, "unrestricted-draw", None, &[]).unwrap();
    assert_eq!(untagged.crew.as_deref(), Some("muse-wonder"));
    assert_eq!(
        untagged
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("pool:medium")
    );
    let either = add(&owner, "either-os", None, &["os:linux", "os:macos"]).unwrap();
    assert_eq!(either.crew.as_deref(), Some("muse-wonder"));

    let count = task::list_tasks(owner.stored()).unwrap().len();
    let refused = add(&owner, "impossible-pin", Some("muse-wonder"), &["os:linux"])
        .expect_err("an explicit impossible crew remains refused");
    assert!(matches!(refused, OrbitError::InvalidInput(_)), "{refused}");
    assert_eq!(task::list_tasks(owner.stored()).unwrap().len(), count);

    let pinned = add(&owner, "cleared-linux", Some("sol"), &["os:linux"]).unwrap();
    for (task, tags) in [(&pinned, None), (&untagged, Some(json!(["os:linux"])))] {
        let mut update = json!({"id": task.id, "crew": "", "model": "codex"});
        if let Some(tags) = tags {
            update["tags"] = tags;
        }
        orbit_core::adapter::tool_execution::run_tool(&owner, "orbit.task.update", update)
            .expect("clearing uses the effective tags and compatible fallback");
        let cleared = task::get_task(owner.stored(), &task.id).unwrap();
        assert_eq!(cleared.crew.as_deref(), Some("sol"));
        assert_eq!(
            cleared
                .crew_source
                .as_ref()
                .map(ToString::to_string)
                .as_deref(),
            Some("default")
        );
        assert_eq!(cleared.tags, vec!["os:linux"]);
    }

    let (_rerate_root, linux) = runtime_on(HostOs::Linux, RERATE_POOL);
    seed_claim_evidence(&linux, MAC, 0);
    let owner =
        orbit_core::runtime::with_registered_host_oses(linux, [(MAC.to_string(), HostOs::Macos)]);
    for (title, tags, edited_tags) in [
        ("kept-linux", vec!["os:linux"], None),
        ("added-linux", vec![], Some(json!(["os:linux"]))),
        ("removed-linux", vec!["os:linux"], Some(json!([]))),
    ] {
        let task = add(&owner, title, None, &tags).unwrap();
        let mut update = json!({"id": task.id, "complexity": "hard", "model": "codex"});
        if let Some(tags) = edited_tags {
            update["tags"] = tags;
        }
        orbit_core::adapter::tool_execution::run_tool(&owner, "orbit.task.update", update)
            .expect("valid re-rate");
        let rerated = task::get_task(owner.stored(), &task.id).unwrap();
        let (crew, source) = if title == "removed-linux" {
            ("muse-wonder", "pool:hard")
        } else {
            ("sol", "default")
        };
        assert_eq!(rerated.complexity, Some(TaskComplexity::Hard));
        assert_eq!(rerated.crew.as_deref(), Some(crew), "{title}");
        assert_eq!(
            rerated
                .crew_source
                .as_ref()
                .map(ToString::to_string)
                .as_deref(),
            Some(source),
            "{title}"
        );
        assert_eq!(rerated.tags.is_empty(), title == "removed-linux", "{title}");
    }
}

/// Show/list expose admission's constraints without persisting derived data.
fn effective_os_readouts_follow_configuration_and_filter_before_the_limit() {
    let config = format!(
        "{POOL}\n[crews.gone]\nmodel = \"gpt-6.1-sol\"\nprovider = \"codex\"\n\n[crews.dk]\nkind = \"human\"\n"
    );
    let (_root, runtime) = runtime_on(HostOs::Linux, &config);
    let human = add(&runtime, "readout-human", Some("dk"), &[]).unwrap();
    let human_tagged = add(&runtime, "readout-human-linux", Some("dk"), &["os:linux"]).unwrap();
    let mac = add(&runtime, "readout-mac", Some("muse-wonder"), &[]).unwrap();
    let linux = add(&runtime, "readout-linux", Some("sol"), &["os:linux"]).unwrap();
    let plain = add(&runtime, "readout-plain", Some("sol"), &[]).unwrap();
    let gone = add(&runtime, "readout-gone", Some("gone"), &[]).unwrap();
    let tagged_mac = add(
        &runtime,
        "readout-tagged-mac",
        Some("muse-wonder"),
        &["os:macos"],
    )
    .unwrap();
    let before = task::list_tasks(runtime.stored()).unwrap();
    let show = |runtime: &Run, task: &Task| {
        orbit_core::adapter::tool_execution::run_tool(
            runtime,
            "orbit.task.show",
            json!({"id": task.id, "model": "codex"}),
        )
        .unwrap()
    };
    let shown = show(&runtime, &mac);
    assert_eq!(shown["os_requirement"]["any_of"], json!(["macos"]));
    assert_eq!(
        shown["os_requirement"]["source"],
        json!({"tags": [], "crew": "muse-wonder", "executor": "muse"})
    );
    assert_eq!(
        shown["os_requirement"]["describe"],
        "macOS hosts (crew muse-wonder)"
    );
    let projected = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.show",
        json!({"id": mac.id,
        "fields": ["os_requirement"], "model": "codex"}),
    )
    .unwrap();
    assert_eq!(
        projected,
        json!({"os_requirement": shown["os_requirement"].clone()})
    );
    let tagged = show(&runtime, &linux);
    assert_eq!(tagged["os_requirement"]["any_of"], json!(["linux"]));
    assert_eq!(
        tagged["os_requirement"]["source"]["tags"],
        json!(["os:linux"])
    );
    assert!(show(&runtime, &plain).get("os_requirement").is_none());
    // A human crew is configured on this host and has no executor: it never
    // reads as unresolved, and only the task's own OS tags bind it.
    assert!(show(&runtime, &human).get("os_requirement").is_none());
    let human_tagged = show(&runtime, &human_tagged);
    assert_eq!(human_tagged["os_requirement"]["state"], "restricted");
    assert_eq!(human_tagged["os_requirement"]["any_of"], json!(["linux"]));

    // Removing a configured crew makes its stored assignment unresolved.
    std::fs::write(runtime.base().paths().orbit_dir.join("config.toml"), POOL).unwrap();
    let runtime = orbit_core::composition::from_roots(
        &runtime.base().paths().global_dir,
        &runtime.base().paths().orbit_dir,
    )
    .unwrap();
    assert_eq!(
        show(&runtime, &gone)["os_requirement"]["state"],
        "unresolved"
    );
    for (os, expected) in [
        ("macos", vec![&mac.id, &tagged_mac.id, &plain.id]),
        ("linux", vec![&linux.id, &plain.id]),
        ("windows", vec![&plain.id]),
    ] {
        for fields in [None, Some(json!(["id", "os_requirement"]))] {
            let mut input = json!({"runs_on": os, "limit": 50, "model": "codex"});
            if let Some(fields) = fields {
                input["fields"] = fields;
            }
            let listed =
                orbit_core::adapter::tool_execution::run_tool(&runtime, "orbit.task.list", input)
                    .unwrap();
            let ids = listed["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|task| task["id"].as_str().unwrap())
                .collect::<BTreeSet<_>>();
            assert_eq!(
                ids,
                expected.iter().map(|id| id.as_str()).collect(),
                "{listed}"
            );
            assert_eq!(listed["total"], expected.len());
            assert_eq!(listed["truncated"], false);
            for task in listed["tasks"].as_array().unwrap() {
                let id = task["id"].as_str().unwrap();
                let stored = task::get_task(runtime.stored(), id).unwrap();
                assert_eq!(
                    task.get("os_requirement").unwrap_or(&Value::Null),
                    show(&runtime, &stored)
                        .get("os_requirement")
                        .unwrap_or(&Value::Null)
                );
            }
        }
        let limited = orbit_core::adapter::tool_execution::run_tool(
            &runtime,
            "orbit.task.list",
            json!({"runs_on": os, "limit": 1, "model": "codex"}),
        )
        .unwrap();
        assert_eq!(limited["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(limited["total"], expected.len());
        assert_eq!(limited["truncated"], expected.len() > 1);
    }
    assert!(
        orbit_core::adapter::tool_execution::run_tool(
            &runtime,
            "orbit.task.list",
            json!({"runs_on": "plan9", "model": "codex"})
        )
        .is_err()
    );
    // A later executor edit can invalidate an assignment accepted previously.
    let mut executor = runtime
        .stored()
        .list_executor_defs()
        .unwrap()
        .into_iter()
        .find(|def| def.name == "muse")
        .unwrap();
    executor.host_os = Some(BTreeSet::from([HostOs::Linux]));
    runtime.stored().upsert_executor_def(&executor).unwrap();
    let conflict = show(&runtime, &tagged_mac);
    assert_eq!(conflict["os_requirement"]["state"], "conflict");
    assert_eq!(conflict["os_requirement"]["any_of"], json!([]));
    let listed = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.list",
        json!({"runs_on": "macos", "model": "codex"}),
    )
    .unwrap();
    assert_eq!(
        listed["total"], 1,
        "only the unconstrained crew admits macOS after the edit: {listed}"
    );
    assert_eq!(
        task::list_tasks(runtime.stored()).unwrap(),
        before,
        "all task records remain unchanged by reads and config edits"
    );
    let (_root, unassigned) = runtime_on(HostOs::Linux, DEFAULT_MUSE);
    let task = add(&unassigned, "readout-unassigned", None, &[]).unwrap();
    assert_eq!(task.crew, None);
    assert!(
        show(&unassigned, &task).get("os_requirement").is_none(),
        "without a stored crew or OS tags, automatic routing stays undecided"
    );
}

/// A live default-crew edit that names a macOS-only crew added after open is
/// refused by a long-lived Linux runtime exactly as by a freshly opened one.
fn a_live_default_crew_edit_is_limited_like_a_fresh_runtime() {
    let (root, linux) = runtime_on(HostOs::Linux, POOL);
    assert_eq!(
        linux.host().resolve_crew_for_task(None, None).unwrap().name,
        "sol",
        "the startup default runs on Linux"
    );
    let edited = format!(
        "{}\n[crews.muse-new]\nmodel = \"muse-spark-1.3\"\nprovider = \"muse\"\n",
        POOL.replace("default_crew = \"sol\"", "default_crew = \"muse-new\"")
    );
    std::fs::write(root.path().join("repo/.orbit/config.toml"), edited).unwrap();

    let live = linux
        .host()
        .resolve_crew_for_task(None, None)
        .expect_err("the long-lived runtime must refuse the macOS-only default");
    assert!(
        matches!(&live, OrbitError::PolicyDenied(message) if message.contains("waits for a macos host (crew muse-new)")),
        "{live}"
    );
    let fresh = orbit_core::runtime::with_host_os(
        orbit_core::composition::from_roots(
            &root.path().join("home/.orbit"),
            &root.path().join("repo/.orbit"),
        )
        .expect("reopen runtime"),
        Some(HostOs::Linux),
    );
    declare_muse_macos(&fresh);
    let reopened = fresh
        .host()
        .resolve_crew_for_task(None, None)
        .expect_err("a freshly opened runtime refuses the same default");
    assert_eq!(live.to_string(), reopened.to_string());
}

crate::scenario_table!(
    a_linux_host_waits_on_a_muse_crew_and_a_macos_host_admits_it_scenarios,
    a_linux_host_waits_on_a_muse_crew_and_a_macos_host_admits_it,
    a_linux_owner_with_a_macos_follower_draws_the_macos_only_crew,
    unreadable_claims_do_not_report_registered_hosts_as_not_pulling,
    serving_host_draws_respect_effective_task_os_tags,
    an_empty_os_intersection_is_refused_on_add_and_update,
    effective_os_readouts_follow_configuration_and_filter_before_the_limit,
    an_excluded_default_crew_is_not_pinned,
    a_supported_explicit_run_crew_survives_discovery_and_replay,
    init_seeds_host_os_and_preserves_operator_constraints,
    activity_defaults_and_unrestricted_crews_remain_consistent,
    a_live_default_crew_edit_is_limited_like_a_fresh_runtime
);
