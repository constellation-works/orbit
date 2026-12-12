//! `review.timing = before_pr` (and `before_landing`) on a local-only route
//! is held before dispatch [ORB-14168] [ORB-14849].
//!
//! Readiness, the drain's wave and `orbit doctor`'s review switches share the
//! ship mode automatic delivery uses. Submitting `task_local_pipeline` still
//! fails closed with the same refusal, on a local workspace and on a PR one.

use orbit_common::OrbitError;
use orbit_core::app::plugin::{PluginAddOptions, install_plugin};
use orbit_core::app::review::review_switches;
use orbit_core::app::run::ShipMode;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::OrbitRuntime;
use orbit_core::runtime::WorkspaceRuntimeBinding;
use orbit_engine::Dispatch;
use orbit_tools::ToolContext;
use orbit_types::task::{TaskComplexity, TaskStatus};
use orbit_types::workflow::PipelineState;
use serde_json::{Value, json};
use tempfile::TempDir;

const REFUSAL_MARK: &str = "no meaning on the local-only delivery route";

fn open(ship_mode: ShipMode, global: &str, workspace: &str) -> (TempDir, OrbitRuntime) {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global_root = root.path().join("home/.orbit");
    let repo = root.path().join("repo");
    let workspace_root = repo.join(".orbit");
    std::fs::create_dir_all(&global_root).unwrap();
    std::fs::create_dir_all(&workspace_root).unwrap();
    if !global.is_empty() {
        std::fs::write(global_root.join("config.toml"), global).unwrap();
    }
    if !workspace.is_empty() {
        std::fs::write(workspace_root.join("config.toml"), workspace).unwrap();
    }
    let binding = WorkspaceRuntimeBinding {
        logical_workspace_id: "ws_local_route".to_string(),
        task_partition_id: "ws_local_route".to_string(),
        owner_machine_id: None,
        checkout_role: None,
        repo_root: repo,
        ship_mode,
        base_branch: Some("main".to_string()),
    };
    let runtime = orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots_with_binding(&global_root, &workspace_root, binding)
            .unwrap(),
        super::dispatch_admission::PressureProbe::calm(),
    );
    (root, runtime)
}

fn seed(runtime: &OrbitRuntime, title: &str) -> String {
    seed_with_tags(runtime, title, &[])
}

fn seed_with_tags(runtime: &OrbitRuntime, title: &str, tags: &[&str]) -> String {
    task::add_task(
        runtime.run(),
        TaskAddParams {
            title: title.to_string(),
            description: format!("Fixture task: {title}"),
            acceptance_criteria: vec!["The task is observable.".to_string()],
            plan: "Fixture plan.".to_string(),
            tags: tags.iter().map(ToString::to_string).collect(),
            complexity: TaskComplexity::Medium,
            context_files: vec!["dir:.".into()],
            task_type: Some(orbit_types::task::TaskType::Chore),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .expect("seed task")
    .id
    .to_string()
}

fn install_local_delivery_plugin(runtime: &OrbitRuntime) -> OrbitRuntime {
    let source = runtime
        .global_root()
        .parent()
        .expect("fixture global root parent")
        .join("routeproof-plugin-source");
    let plugin = orbit_types::plugin::plugin_root_in(&source);
    let jobs = plugin.join("definitions/jobs");
    let activities = plugin.join("definitions/activities");
    let backend_dir = plugin.join("bin");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::create_dir_all(&activities).unwrap();
    std::fs::create_dir_all(&backend_dir).unwrap();
    std::fs::write(
        plugin.join("plugin.yaml"),
        "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: routeproof\n  version: 1.0.0\n  description: Local route regression fixture.\nspec:\n  backend:\n    type: exec\n    command: bin/backend.sh\n  tools:\n    - name: hello\n      description: Say hello.\n      execution_kind: read_only\n      mcp_scope: workspace\n      input_schema:\n        type: object\n        properties:\n          subject: { type: string, description: Who to greet. }\n  definitions:\n    activities: [definitions/activities/*.yaml]\n    jobs: [definitions/jobs/*.yaml]\n",
    )
    .unwrap();
    let backend = backend_dir.join("backend.sh");
    std::fs::write(
        &backend,
        "#!/bin/sh\ncat >/dev/null\nprintf '{\"ok\":true,\"output\":{}}\\n'\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        activities.join("delivery.yaml"),
        "schemaVersion: 2\nkind: Activity\nmetadata:\n  name: routeproof_delivery_activity\nspec:\n  type: deterministic\n  description: Plugin route regression fixture.\n  input_schema_json:\n    type: object\n  action: plugin.tool_call\n  config:\n    tool: routeproof.hello\n    input: {}\n",
    )
    .unwrap();
    std::fs::write(
        jobs.join("delivery.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: routeproof_delivery\nspec:\n  state: enabled\n  task_delivery:\n    modes: [local]\n  kind: workflow\n  steps:\n    - id: deliver\n      target: activity:routeproof_delivery_activity\n",
    )
    .unwrap();
    install_plugin(
        runtime.host(),
        source.to_str().expect("fixture plugin source path"),
        &PluginAddOptions {
            enable: true,
            ..Default::default()
        },
    )
    .expect("install local delivery plugin");
    orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots_with_binding(
            &runtime.global_root(),
            &runtime.paths().orbit_dir,
            runtime
                .workspace_runtime_binding()
                .expect("bound fixture workspace")
                .clone(),
        )
        .unwrap(),
        super::dispatch_admission::PressureProbe::calm(),
    )
}

fn backlog(runtime: &OrbitRuntime, input: Value) -> Value {
    orbit_core::test_support::EngineHost::new(runtime.run())
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &input,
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

fn excluded<'a>(output: &'a Value, task: &str) -> &'a Value {
    output["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == task)
        .unwrap_or_else(|| panic!("{task} was not excluded: {output}"))
}

fn readiness_entry(runtime: &OrbitRuntime, task: &str) -> Value {
    let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        runtime.run(),
        &[],
        None,
        50,
        &[],
    )
    .unwrap();
    readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task)
        .cloned()
        .unwrap_or_else(|| panic!("{task} missing from readiness: {readiness}"))
}

fn running_drain(runtime: &OrbitRuntime) -> String {
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.sqlite_store().unwrap(),
        runtime.workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run(
            "workspace_auto_pipeline",
            1,
            chrono::Utc::now(),
            Some(json!({})),
            None,
        )
        .expect("drain run");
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

/// The detail readiness and the drain's last pass show for this layer.
fn conflict(source: &str) -> String {
    format!(
        "review.timing = before_pr ({source}) holds PR creation for a reviewer and has no \
         meaning on the local-only delivery route; ship through the PR route or set \
         review.timing = off for local delivery (after-landing review is the \
         delivery-code-review auto-task)"
    )
}

fn assert_held(runtime: &OrbitRuntime, task: &str, source: &str) {
    let detail = conflict(source);
    let discovered = backlog(runtime, json!({}));
    assert!(
        admitted(&discovered).is_empty(),
        "a local route must not admit the task: {discovered}"
    );
    let skipped = excluded(&discovered, task);
    assert_eq!(skipped["reason"], "local_route_before_pr", "{discovered}");
    assert_eq!(skipped["detail"], detail, "{discovered}");

    // An explicit mode still wins: the same task is eligible for a PR delivery.
    let as_pr = backlog(runtime, json!({"mode": "pr"}));
    assert_eq!(admitted(&as_pr), vec![task.to_string()], "{as_pr}");

    let drain = running_drain(runtime);
    let wave = orbit_core::test_support::EngineHost::new(runtime.run())
        .run_deterministic(
            "classify_workspace_auto_tasks",
            &json!({}),
            &json!({"run_id": drain, "max_active_leaf_runs": 4}),
            ToolContext::default(),
        )
        .expect("classify");
    assert_eq!(wave["loose_task_ids"], json!([]), "{wave}");
    let pass = orbit_core::app::run::read_run_state(runtime.stored(), &drain)
        .unwrap()
        .unwrap()
        .pull_drain
        .drain_last_pass
        .expect("last pass");
    let waiting = pass
        .excluded
        .iter()
        .find(|entry| entry.task_id == task)
        .expect("the pass records the held task");
    assert_eq!(waiting.reason.as_deref(), Some("local_route_before_pr"));
    assert_eq!(waiting.detail.as_deref(), Some(detail.as_str()));

    let entry = readiness_entry(runtime, task);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "local_route_before_pr", "{entry}");
    assert_eq!(entry["detail"], detail, "{entry}");

    let switches = review_switches(runtime.run(), chrono::Utc::now()).expect("review switches");
    assert!(switches.before_pr.local_route_incompatible);
    assert!(!switches.healthy());
    assert!(
        switches
            .before_pr
            .problems
            .iter()
            .any(|problem| problem == &detail),
        "{:?}",
        switches.before_pr.problems
    );
}

fn assert_ready(runtime: &OrbitRuntime, task: &str) {
    let discovered = backlog(runtime, json!({}));
    assert_eq!(
        admitted(&discovered),
        vec![task.to_string()],
        "{discovered}"
    );
    assert!(excluded_absent(&discovered, task), "{discovered}");
    let entry = readiness_entry(runtime, task);
    assert_eq!(entry["eligible"], true, "{entry}");
    assert_eq!(entry["reason"], "ready", "{entry}");
    let switches = review_switches(runtime.run(), chrono::Utc::now()).expect("review switches");
    assert!(!switches.before_pr.local_route_incompatible);
}

fn excluded_absent(output: &Value, task: &str) -> bool {
    output["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["id"] != task)
}

fn local_pipeline_error(runtime: &OrbitRuntime, task: &str) -> OrbitError {
    orbit_core::app::run::submit_pipeline_run(
        runtime.run(),
        "task_local_pipeline",
        json!({"task_ids": [task]}),
        None,
        Some("test"),
    )
    .expect_err("this fixture does not complete a local delivery")
}

/// A local workspace holds backlog work while effective `review.timing` is
/// `before_pr`, whether that value is inherited from global config or set on
/// the workspace. A workspace `off` overrides a global `before_pr`. A PR workspace
/// stays eligible. `task_local_pipeline` still refuses the combination on
/// both routes.
fn local_route_holds_before_pr_and_the_pr_route_stays_eligible() {
    let (_root, local_global) = open(ShipMode::Local, "[review]\ntiming = \"before_pr\"\n", "");
    let inherited = seed(&local_global, "inherited");
    assert_eq!(
        local_global
            .operation_policy()
            .review_before_pr
            .source
            .label(),
        "global"
    );
    assert_held(&local_global, &inherited, "global");
    let refused = local_pipeline_error(&local_global, &inherited);
    let OrbitError::InvalidInput(message) = &refused else {
        panic!("local-route admission must refuse before the job loads, got {refused}");
    };
    assert!(message.contains(REFUSAL_MARK), "{message}");
    assert!(message.contains("set review.timing = off"), "{message}");

    let (_root, overridden) = open(
        ShipMode::Local,
        "[review]\ntiming = \"before_pr\"\n",
        "[review]\ntiming = \"off\"\n",
    );
    let cleared = seed(&overridden, "workspace off");
    assert!(
        !overridden.operation_policy().review_before_pr.value,
        "workspace off overrides global before_pr"
    );
    assert_ready(&overridden, &cleared);
    let cleared_submit = local_pipeline_error(&overridden, &cleared);
    assert!(
        !cleared_submit.to_string().contains(REFUSAL_MARK),
        "turning the switch off must leave the local-route guard idle, got {cleared_submit}"
    );

    let (_root, local_workspace) = open(ShipMode::Local, "", "[review]\ntiming = \"before_pr\"\n");
    let workspace_set = seed(&local_workspace, "workspace on");
    assert_eq!(
        local_workspace
            .operation_policy()
            .review_before_pr
            .source
            .label(),
        "workspace"
    );
    assert_held(&local_workspace, &workspace_set, "workspace");
    let workspace_refused = local_pipeline_error(&local_workspace, &workspace_set);
    assert!(
        matches!(&workspace_refused, OrbitError::InvalidInput(message) if message.contains(REFUSAL_MARK)),
        "{workspace_refused}"
    );

    let (_root, pr) = open(ShipMode::Pr, "", "[review]\ntiming = \"before_pr\"\n");
    let pr_task = seed(&pr, "pr route");
    assert_ready(&pr, &pr_task);
    // The job-name guard does not follow the workspace ship mode: a local
    // delivery submitted from a PR workspace is still refused.
    let pr_refused = local_pipeline_error(&pr, &pr_task);
    assert!(
        matches!(&pr_refused, OrbitError::InvalidInput(message) if message.contains(REFUSAL_MARK)),
        "{pr_refused}"
    );
    let as_local = backlog(&pr, json!({"mode": "local"}));
    assert_eq!(
        excluded(&as_local, &pr_task)["reason"],
        "local_route_before_pr",
        "{as_local}"
    );
}

/// [ORB-14849] `review.timing = before_landing` on a local-only route opens
/// no pull request to review, so it is held before dispatch and refused at
/// submission exactly like `before_pr`, under a code of its own.
fn local_route_holds_before_landing_under_its_own_code() {
    let (_root, local) = open(
        ShipMode::Local,
        "",
        "[review]\ntiming = \"before_landing\"\n",
    );
    let task = seed(&local, "before landing");

    let discovered = backlog(&local, json!({}));
    assert!(admitted(&discovered).is_empty(), "{discovered}");
    let skipped = excluded(&discovered, &task);
    assert_eq!(
        skipped["reason"], "local_route_before_landing",
        "{discovered}"
    );
    let detail = skipped["detail"].as_str().unwrap().to_string();
    assert!(
        detail.starts_with("review.timing = before_landing (workspace) ")
            && detail.contains("set review.timing = off"),
        "{detail}"
    );

    let entry = readiness_entry(&local, &task);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "local_route_before_landing", "{entry}");
    assert_eq!(entry["detail"], detail.as_str(), "{entry}");

    let switches = review_switches(local.run(), chrono::Utc::now()).expect("review switches");
    assert!(switches.before_landing.local_route_incompatible);
    assert!(!switches.before_pr.local_route_incompatible);
    assert!(!switches.healthy());
    assert!(
        switches.before_landing.problems.contains(&detail),
        "{:?}",
        switches.before_landing.problems
    );

    let refused = local_pipeline_error(&local, &task);
    let OrbitError::InvalidInput(message) = &refused else {
        panic!("local-route admission must refuse before the job loads, got {refused}");
    };
    assert!(message.contains("set review.timing = off"), "{message}");
}

/// [ORB-17432] Review timing only holds local delivery, including when the
/// workspace's automatic ship mode is local and a task selects a plugin job.
fn local_ship_review_holds_local_delivery_but_allows_plugin_route() {
    let (_root, local_before_plugin) =
        open(ShipMode::Local, "", "[review]\ntiming = \"before_pr\"\n");
    let local = install_local_delivery_plugin(&local_before_plugin);
    let plugin_task = seed_with_tags(&local, "plugin delivery", &["delivery:routeproof_delivery"]);
    let local_task = seed(&local, "default local delivery");

    let route = orbit_core::test_support::EngineHost::new(local.run())
        .run_deterministic(
            "resolve_delivery_job",
            &json!({}),
            &json!({"task_ids": [plugin_task], "mode": "local"}),
            ToolContext::default(),
        )
        .expect("resolve plugin delivery route");
    assert_eq!(route["job_name"], "routeproof_delivery", "{route}");
    let local_route = orbit_core::test_support::EngineHost::new(local.run())
        .run_deterministic(
            "resolve_delivery_job",
            &json!({}),
            &json!({"task_ids": [local_task], "mode": "local"}),
            ToolContext::default(),
        )
        .expect("resolve default local delivery route");
    assert_eq!(
        local_route["job_name"], "task_local_pipeline",
        "{local_route}"
    );

    let discovered = backlog(&local, json!({}));
    assert_eq!(
        admitted(&discovered),
        vec![plugin_task.clone()],
        "{discovered}"
    );
    assert!(excluded_absent(&discovered, &plugin_task), "{discovered}");
    assert_eq!(
        excluded(&discovered, &local_task)["reason"],
        "local_route_before_pr",
        "{discovered}"
    );
    let plugin_readiness = readiness_entry(&local, &plugin_task);
    assert_eq!(plugin_readiness["eligible"], true, "{plugin_readiness}");
    let local_readiness = readiness_entry(&local, &local_task);
    assert_eq!(local_readiness["eligible"], false, "{local_readiness}");
    assert_eq!(
        local_readiness["reason"], "local_route_before_pr",
        "{local_readiness}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    local_route_holds_before_pr_and_the_pr_route_stays_eligible_scenarios,
    local_route_holds_before_pr_and_the_pr_route_stays_eligible,
    local_route_holds_before_landing_under_its_own_code,
    local_ship_review_holds_local_delivery_but_allows_plugin_route
);
