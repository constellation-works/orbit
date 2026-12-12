//! A task's `requires_labels` route it to a host carrying every label.
//!
//! A host carries its `machine.labels` plus its OS. Local admission withholds
//! a task this host lacks a label for and names the wait; a write no known
//! host could serve is refused. The fixture composes the host OS and labels,
//! so each test behaves the same on every machine CI runs it on.

use orbit_common::OrbitError;
use orbit_core::app::run::{CompletionPolicy, ShipMode};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::OrbitRuntime;
use orbit_engine::Dispatch;
use orbit_tools::ToolContext;
use orbit_types::task::HostOs;
use orbit_types::task::{Task, TaskComplexity, TaskStatus};
use orbit_types::workflow::JobRunTrigger;
use serde_json::{Value, json};
use tempfile::TempDir;

/// A workspace runtime admitting tasks as a host running `os` with
/// `machine.labels` set to `labels` (already normalized) would.
fn runtime_on(os: HostOs, labels: &[&str]) -> (TempDir, OrbitRuntime) {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::runtime::with_machine_labels(
        orbit_core::runtime::with_host_os(
            orbit_core::runtime::with_host_resource_probe(
                orbit_core::composition::from_roots(&global, &workspace).expect("build runtime"),
                super::dispatch_admission::PressureProbe::calm(),
            ),
            Some(os),
        ),
        labels.iter().map(ToString::to_string).collect(),
    );
    (root, runtime)
}

fn task(runtime: &OrbitRuntime, title: &str, tags: &[&str], labels: &[&str]) -> Task {
    let file = format!(
        "fixture-{}.txt",
        task::list_task_metadata(runtime.stored()).unwrap().len()
    );
    std::fs::write(runtime.paths().repo_root.join(&file), "fixture\n").unwrap();
    task::add_task(
        runtime.run(),
        TaskAddParams {
            title: title.to_string(),
            description: format!("Fixture task: {title}"),
            acceptance_criteria: vec!["Fixture task is observable.".to_string()],
            plan: "Fixture plan.".to_string(),
            tags: tags.iter().map(ToString::to_string).collect(),
            requires_labels: labels.iter().map(ToString::to_string).collect(),
            complexity: TaskComplexity::Medium,
            context_files: vec![format!("file:{file}")],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .expect("seed task")
}

fn backlog(runtime: &OrbitRuntime) -> Value {
    orbit_core::test_support::EngineHost::new(runtime.run())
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

fn show(runtime: &OrbitRuntime, task: &str) -> Value {
    orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.task.show",
        json!({"id": task}),
    )
    .expect("show task")
}

/// A host carrying `gpu` admits a task requiring it, normalized from `GPU`,
/// and its show names no wait. The same workspace read by a host without the
/// label withholds the task from discovery and readiness with the wait named,
/// refuses an explicit ship, and shows and lists the placement wait. A task
/// requiring only the host's OS label is admitted by an unlabelled host of
/// that OS and withheld by another OS.
fn a_host_without_the_labels_withholds_the_task_and_names_the_wait() {
    let (_root, gpu) = runtime_on(HostOs::Linux, &["gpu"]);
    let labelled = task(&gpu, "labelled", &[], &["GPU"]);
    let linux_only = task(&gpu, "linux only", &[], &["Linux"]);
    let anywhere = task(&gpu, "anywhere", &[], &[]);
    assert_eq!(labelled.requires_labels, vec!["gpu".to_string()]);
    assert_eq!(linux_only.requires_labels, vec!["linux".to_string()]);

    assert_eq!(
        admitted(&backlog(&gpu)),
        vec![
            labelled.id.clone(),
            linux_only.id.clone(),
            anywhere.id.clone()
        ]
    );
    let shown = show(&gpu, &labelled.id);
    assert_eq!(shown["requires_labels"], json!(["gpu"]), "{shown}");
    assert!(shown.get("placement_wait").is_none(), "{shown}");

    let plain = orbit_core::runtime::with_machine_labels(gpu.clone(), Vec::new());
    let wait = "waits for a host labelled `gpu` (requires_labels); this host lacks `gpu`";
    let discovered = backlog(&plain);
    assert_eq!(
        admitted(&discovered),
        vec![linux_only.id.clone(), anywhere.id.clone()],
        "{discovered}"
    );
    let skipped = excluded(&discovered, &labelled.id).expect("the labelled task is excluded");
    assert_eq!(skipped["reason"], "host_labels_missing", "{discovered}");
    assert_eq!(skipped["detail"], wait, "{discovered}");

    let placement = "waits for a host labelled `gpu` (requires_labels): no registered serving \
                     host carries them";
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(plain.run(), &[], None, 50, &[])
            .unwrap();
    let entry = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == labelled.id.as_str())
        .expect("readiness lists the labelled task");
    assert_eq!(entry["eligible"], false, "{readiness}");
    assert_eq!(entry["reason"], "host_labels_missing", "{readiness}");
    assert_eq!(entry["detail"], wait, "{readiness}");
    assert_eq!(entry["placement_wait"], placement, "{readiness}");

    let shown = show(&plain, &labelled.id);
    assert_eq!(shown["placement_wait"], placement, "{shown}");
    let listed = orbit_core::adapter::tool_execution::run_tool(
        plain.run(),
        "orbit.task.list",
        json!({"status": "backlog"}),
    )
    .expect("list tasks");
    let row = listed["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == labelled.id.as_str())
        .expect("the list shows the labelled task");
    assert_eq!(row["placement_wait"], placement, "{listed}");

    let refused = orbit_core::app::run::submit_ship_run(
        plain.run(),
        orbit_core::app::run::ShipRunRequest {
            mode: ShipMode::Local,
            base_branch: Some("main"),
            task_ids: std::slice::from_ref(&labelled.id),
            completion: CompletionPolicy::Review,
            allowed_crews: &[],
            actor: Some("test"),
            claim_token: None,
            trigger: JobRunTrigger::cli(),
            ..Default::default()
        },
    )
    .expect_err("an unlabelled host refuses the ship");
    assert!(
        matches!(&refused, OrbitError::PolicyDenied(message) if message.contains(wait)),
        "{refused}"
    );

    let mac = orbit_core::runtime::with_host_os(plain.clone(), Some(HostOs::Macos));
    let on_mac = backlog(&mac);
    assert_eq!(admitted(&on_mac), vec![anywhere.id], "{on_mac}");
    assert_eq!(
        excluded(&on_mac, &linux_only.id).expect("macOS withholds the linux task")["reason"],
        "host_labels_missing"
    );
}

/// `task.add` and `task.update` refuse a `requires_labels` no known host
/// carries, naming the missing labels and the known label sets, and write
/// nothing. A label set every known host lacks only in combination with the
/// task's `os:` tags is refused too. A servable requirement is stored, and an
/// empty one clears it.
fn an_unservable_label_requirement_is_refused_on_add_and_update() {
    let (root, runtime) = runtime_on(HostOs::Linux, &["xcode-cli"]);
    let workspace = root.path().join("repo").to_string_lossy().into_owned();
    let add = orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.task.add",
        json!({
            "title": "Needs a GPU", "description": "Fixture.", "requires_labels": "gpu,cuda",
            "acceptance_criteria": ["Observable."], "complexity": "low", "model": "codex",
            "workspace": workspace,
        }),
    )
    .expect_err("no host carries gpu");
    assert!(
        matches!(&add, OrbitError::InvalidInput(message)
            if message.contains("no host carries `cuda`, `gpu`")
                && message.contains("`linux`, `xcode-cli`")
                && message.contains("machine.labels")),
        "{add}"
    );
    let combined = orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.task.add",
        json!({
            "title": "Xcode on a Mac", "description": "Fixture.", "tags": ["os:macos"],
            "requires_labels": ["xcode-cli"], "acceptance_criteria": ["Observable."],
            "complexity": "low", "model": "codex", "workspace": workspace,
        }),
    )
    .expect_err("the only xcode-cli host runs Linux");
    assert!(
        matches!(&combined, OrbitError::InvalidInput(message)
            if message.contains("no single host carries all of them")),
        "{combined}"
    );
    assert!(
        task::list_tasks(runtime.stored()).unwrap().is_empty(),
        "nothing was created"
    );

    let valid = task(&runtime, "valid", &[], &[]);
    let update = orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.task.update",
        json!({"id": valid.id, "requires_labels": ["gpu"], "model": "codex",
                "workspace": workspace}),
    )
    .expect_err("no host carries gpu");
    assert!(
        matches!(&update, OrbitError::InvalidInput(message) if message.contains("`gpu`")),
        "{update}"
    );
    assert!(
        task::get_task(runtime.stored(), &valid.id)
            .unwrap()
            .requires_labels
            .is_empty()
    );

    for (labels, stored) in [
        (json!(["Xcode-CLI"]), vec!["xcode-cli"]),
        (json!([]), vec![]),
    ] {
        orbit_core::adapter::tool_execution::run_tool(
            runtime.run(),
            "orbit.task.update",
            json!({"id": valid.id, "requires_labels": labels, "model": "codex",
                    "workspace": workspace}),
        )
        .expect("a servable requirement is stored");
        assert_eq!(
            task::get_task(runtime.stored(), &valid.id)
                .unwrap()
                .requires_labels,
            stored
        );
    }
}

/// A tags-only update re-checks the stored `requires_labels` against the tags
/// it leaves: a Linux `gpu` task retagged `os:macos` has no serving host, so
/// the update is refused and stores nothing. A tags edit the requirement
/// survives, a combined edit that stays servable, and clearing the requirement
/// still succeed. Bookkeeping that touches neither placement input is not
/// re-checked against the fleet.
fn a_tags_only_update_rechecks_the_stored_label_requirement() {
    let (root, runtime) = runtime_on(HostOs::Linux, &["gpu"]);
    let workspace = root.path().join("repo").to_string_lossy().into_owned();
    let labelled = task(&runtime, "labelled", &["os:linux"], &["gpu"]);

    let retagged = orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.task.update",
        json!({"id": labelled.id, "tags": ["os:macos"], "model": "codex",
                "workspace": workspace}),
    )
    .expect_err("no host carries gpu with os:macos");
    assert!(
        matches!(&retagged, OrbitError::InvalidInput(message)
            if message.contains("no single host carries all of them together")),
        "{retagged}"
    );
    let stored = task::get_task(runtime.stored(), &labelled.id).unwrap();
    assert_eq!(stored.tags, vec!["os:linux".to_string()]);
    assert_eq!(stored.requires_labels, vec!["gpu".to_string()]);

    orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.task.update",
        json!({"id": labelled.id, "tags": ["os:linux", "triage"], "model": "codex",
                "workspace": workspace}),
    )
    .expect("a tags edit the requirement survives is stored");
    orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.task.update",
        json!({"id": labelled.id, "tags": ["os:linux"], "requires_labels": ["GPU"],
                "model": "codex", "workspace": workspace}),
    )
    .expect("a combined edit that stays servable is stored");
    assert_eq!(
        task::get_task(runtime.stored(), &labelled.id)
            .unwrap()
            .requires_labels,
        vec!["gpu".to_string()]
    );

    let mac = orbit_core::runtime::with_host_os(runtime.clone(), Some(HostOs::Macos));
    orbit_core::adapter::tool_execution::run_tool(
        mac.run(),
        "orbit.task.update",
        json!({"id": labelled.id, "title": "renamed", "model": "codex",
            "workspace": workspace}),
    )
    .expect("bookkeeping does not re-check the fleet");

    orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.task.update",
        json!({"id": labelled.id, "tags": ["os:macos"], "requires_labels": [],
                "model": "codex", "workspace": workspace}),
    )
    .expect("clearing the requirement with the retag is stored");
    let cleared = task::get_task(runtime.stored(), &labelled.id).unwrap();
    assert!(cleared.requires_labels.is_empty());
    assert_eq!(cleared.tags, vec!["os:macos".to_string()]);
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_host_without_the_labels_withholds_the_task_and_names_the_wait_scenarios,
    a_host_without_the_labels_withholds_the_task_and_names_the_wait,
    an_unservable_label_requirement_is_refused_on_add_and_update,
    a_tags_only_update_rechecks_the_stored_label_requirement
);
