//! Prepare/apply classification of status changes and material drift.

use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_engine::Dispatch;
use orbit_tools::ToolContext;
use orbit_types::task::{Task, TaskComplexity, TaskStatus};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

use super::engine_support::runtime_with_workspace_config;

const MATERIAL_DETAIL: &str = "task meaning or dependency evidence changed after preparation";

pub(super) struct Workspace {
    _root: TempDir,
    pub(super) runtime: Run,
    pub(super) repo: PathBuf,
}

pub(super) fn workspace(config_toml: Option<&str>) -> Workspace {
    let (root, runtime, _) = runtime_with_workspace_config(config_toml);
    let repo = runtime.base().paths().repo_root.clone();
    git(&repo, &["init"]);
    git(&repo, &["checkout", "-b", "main"]);
    git(&repo, &["config", "user.name", "Orbit Test"]);
    git(&repo, &["config", "user.email", "orbit-test@example.com"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join(".gitignore"), ".orbit/\n").expect("gitignore");
    std::fs::write(repo.join("README.md"), "fixture\n").expect("readme");
    git(&repo, &["add", ".gitignore", "README.md"]);
    git(&repo, &["commit", "-m", "seed"]);
    Workspace {
        _root: root,
        runtime,
        repo,
    }
}

fn git(repo: &Path, args: &[&str]) {
    let output = crate::git_test_support::command()
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Orbit Test")
        .env("GIT_AUTHOR_EMAIL", "orbit-test@example.com")
        .env("GIT_COMMITTER_NAME", "Orbit Test")
        .env("GIT_COMMITTER_EMAIL", "orbit-test@example.com")
        .output()
        .unwrap_or_else(|error| panic!("spawn git {}: {error}", args.join(" ")));
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn add_task(runtime: &Run, title: &str, status: TaskStatus) -> Task {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.to_string(),
            description: format!("{title} description"),
            acceptance_criteria: vec![format!("{title} is done")],
            plan: format!("{title} plan"),
            status: Some(status),
            ..Default::default()
        },
    )
    .expect("add task")
}

fn prepare(workspace: &Workspace, task_id: &str) -> Value {
    let path = workspace.repo.canonicalize().expect("canonicalize repo");
    orbit_core::test_support::EngineHost::new(&workspace.runtime)
        .run_deterministic(
            "prepare_task_pilot",
            &json!({}),
            &json!({
                "workspace_path": path,
                "task_ids": [task_id],
                "base_branch": "main",
            }),
            ToolContext::default(),
        )
        .expect("prepare task pilot")
}

fn apply(workspace: &Workspace, prepared: &Value) -> Result<Value, String> {
    apply_naming_blockers(&workspace.runtime, prepared, &[])
}

fn apply_naming_blockers(
    runtime: &Run,
    prepared: &Value,
    blocked_by: &[String],
) -> Result<Value, String> {
    let task = &prepared["tasks"][0];
    let task_id = task["task_id"].as_str().expect("prepared task id");
    let assessment = json!({
        "task_id": task_id,
        "context_files_before": task["context_files_before"],
        "context_files_after": ["file:README.md"],
        "disposition": "selectors",
        "recommended_crew": "opus",
        "recommended_complexity": "low",
        "assessment_rationale": "README.md is the assessed selector.",
        "validation_approach": "Run the prepare and apply actions.",
        "confidence": "high",
        "evidence_gaps": [],
        "reassessment_triggers": [],
        "blocked_by": blocked_by,
        "adr_conflicts": [],
        "utility_warnings": [],
        "surface_warnings": [],
        "duplicate_of": Value::Null,
        "already_landed": Value::Null,
    });
    // The fixture pilot read its checkout: report the observed pair of
    // the prepared revision and its tree.
    let revision = prepared["source"]["source_revision"]
        .as_str()
        .expect("prepared source revision")
        .to_string();
    let tree = {
        let repo = prepared["workspace_path"].as_str().expect("workspace path");
        let output = crate::git_test_support::command()
            .args(["rev-parse", &format!("{revision}^{{tree}}")])
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    orbit_core::test_support::EngineHost::new(runtime)
        .run_deterministic(
            "apply_task_pilot_results",
            &json!({}),
            &json!({
                "workspace_path": prepared["workspace_path"],
                "prepared": prepared,
                "results": [{
                    "partition_index": 0,
                    "observed_revision": revision,
                    "observed_tree": tree,
                    "task_ids": [task_id],
                    "tasks": [assessment],
                }],
            }),
            ToolContext::default(),
        )
        .map_err(|error| error.to_string())
}

fn assert_refused(
    workspace: &Workspace,
    before: &Task,
    output: &Value,
    expected_outcome: &str,
    reason: &str,
    detail: &str,
) {
    assert_eq!(output["applied_count"], 0, "{output}");
    let status = if expected_outcome == "superseded" {
        "succeeded"
    } else {
        "failed"
    };
    assert_eq!(output["status"], status, "{output}");
    let outcome = &output["task_outcomes"][0];
    assert_eq!(outcome["outcome"], expected_outcome, "{outcome}");
    assert_eq!(outcome["reason"], reason, "{outcome}");
    assert_eq!(outcome["detail"], detail, "{outcome}");
    if expected_outcome == "stale" {
        let error = output["error"].as_str().expect("apply error");
        assert!(error.contains(reason) && error.contains(detail), "{error}");
    } else {
        assert!(output["error"].is_null());
    }
    let after = task::get_task(workspace.runtime.stored(), &before.id).expect("task");
    assert_eq!(after.status, before.status);
    assert_eq!(after.title, before.title);
    assert_eq!(after.description, before.description);
    assert_eq!(after.acceptance_criteria, before.acceptance_criteria);
    assert_eq!(after.plan, before.plan);
    assert_eq!(after.context_files, before.context_files);
    assert_eq!(after.complexity, before.complexity);
    assert_eq!(after.crew, before.crew);
    assert_eq!(after.dependencies(), before.dependencies());
    let history = task::get_task_history(workspace.runtime.stored(), &before.id).expect("history");
    assert!(
        history
            .iter()
            .all(|entry| entry.event != "task_pilot_applied"),
        "apply wrote the task"
    );
}

fn assert_applied(workspace: &Workspace, task_id: &str, output: &Value) {
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
    let task = task::get_task(workspace.runtime.stored(), task_id).expect("task");
    assert_eq!(task.context_files, vec!["file:README.md".to_string()]);
    assert_eq!(task.complexity, Some(TaskComplexity::Low));
    let comments = task::get_task_comments(workspace.runtime.stored(), task_id).unwrap();
    let comment = comments
        .iter()
        .rev()
        .find(|comment| comment.by == "task-pilot")
        .unwrap();
    assert_eq!(
        comment.message.lines().count(),
        1,
        "pilot audits must not consume the human comment budget"
    );
    let reference: Value = serde_json::from_str(&comment.message).unwrap();
    let path = reference["assessment_artifact"]
        .as_str()
        .expect("full pilot audit belongs in an artifact");
    assert!(path.starts_with("pilot/assessment-"));
    assert_eq!(
        reference["operation_id"].as_str(),
        comment.receipt().map(|receipt| receipt.operation_id)
    );
    assert!(reference["summary"].as_str().unwrap().contains("selectors"));
    let audit = crate::task_pilot::pilot_audit(&workspace.runtime, task_id, comment);
    assert_eq!(audit["assessment"]["task_id"], task_id);
    // A normal attachment must not make trusted pilot evidence unreadable.
    // Reproduced through the public update API during artifact QA: replacing
    // the bytes previously succeeded, then even a repair update was refused.
    let replacement = task::update_task_as_human(
        &workspace.runtime,
        task_id,
        TaskUpdateParams {
            upsert_artifacts: vec![orbit_types::task::TaskArtifact {
                path: path.into(),
                media_type: "application/json".into(),
                content: b"{}".to_vec(),
                created_by: None,
            }],
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap_err();
    assert!(
        replacement.to_string().contains("sealed evidence"),
        "{replacement}"
    );
    assert_eq!(
        crate::task_pilot::pilot_audit(&workspace.runtime, task_id, comment),
        audit
    );

    assert_eq!(
        audit["assessment"]["context_files_after"],
        json!(["file:README.md"])
    );

    let history = task::get_task_history(workspace.runtime.stored(), task_id).expect("history");
    assert!(
        history
            .iter()
            .any(|entry| entry.event == "task_pilot_applied"),
        "apply did not record the write"
    );
}

fn meaning_edits_name_the_drifted_component_and_write_nothing() {
    let workspace = workspace(None);
    let cases = [
        ("title", "title"),
        ("description", "description"),
        ("criteria", "criteria"),
        ("plan", "plan"),
        ("selectors", "selectors"),
    ];
    for (label, component) in cases {
        let task = add_task(&workspace.runtime, label, TaskStatus::Backlog);
        let prepared = prepare(&workspace, &task.id);
        let edited = task::force_update_task_with_identity(
            &workspace.runtime,
            &task.id,
            edit_params(label),
            None,
            None,
        )
        .expect("edit");
        let output = apply(&workspace, &prepared).expect("apply");
        assert_refused(
            &workspace,
            &edited,
            &output,
            "superseded",
            "material_changed",
            &format!("{MATERIAL_DETAIL}: {component}"),
        );
    }

    let task = add_task(&workspace.runtime, "both", TaskStatus::Backlog);
    let prepared = prepare(&workspace, &task.id);
    let edited = task::force_update_task_with_identity(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            title: Some("both retitled".to_string()),
            plan: Some("both replanned".to_string()),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("edit title and plan");
    let output = apply(&workspace, &prepared).expect("apply");
    assert_refused(
        &workspace,
        &edited,
        &output,
        "superseded",
        "material_changed",
        &format!("{MATERIAL_DETAIL}: plan, title"),
    );
}

fn edit_params(label: &str) -> TaskUpdateParams {
    match label {
        "title" => TaskUpdateParams {
            title: Some("retitled".to_string()),
            ..Default::default()
        },
        "description" => TaskUpdateParams {
            description: Some("rewritten description".to_string()),
            ..Default::default()
        },
        "criteria" => TaskUpdateParams {
            acceptance_criteria: Some(vec!["a different criterion".to_string()]),
            ..Default::default()
        },
        "plan" => TaskUpdateParams {
            plan: Some("a different plan".to_string()),
            ..Default::default()
        },
        "selectors" => TaskUpdateParams {
            context_files: Some(vec!["file:README.md".to_string()]),
            ..Default::default()
        },
        _ => panic!("unknown edit {label}"),
    }
}

fn context_files_outside_freshness_stay_context_files_changed() {
    let workspace = workspace(Some(
        "[workflow.task_pilot_freshness]\nmaterial_fields = [\"title\", \"description\", \"criteria\", \"plan\"]\n",
    ));
    let task = add_task(&workspace.runtime, "selectors", TaskStatus::Backlog);
    let prepared = prepare(&workspace, &task.id);
    let edited = task::force_update_task_with_identity(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            context_files: Some(vec!["file:README.md".to_string()]),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("edit selectors");
    let output = apply(&workspace, &prepared).expect("apply");
    assert_refused(
        &workspace,
        &edited,
        &output,
        "superseded",
        "context_files_changed",
        "task context_files changed after preparation",
    );
}

fn task_prepared_in_progress_is_not_rewritten() {
    let workspace = workspace(None);
    let task = add_task(&workspace.runtime, "active", TaskStatus::Backlog);
    let mut prepared = prepare(&workspace, &task.id);
    // Older preparations could capture active work. Keep exercising apply's
    // persisted-input fence even though prepare now refuses that selection.
    prepared["tasks"][0]["status"] = json!(TaskStatus::InProgress);
    task::force_update_task_with_identity(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("start");
    let started = task::get_task(workspace.runtime.stored(), &task.id).expect("started");
    let output = apply(&workspace, &prepared).expect("apply");
    assert_refused(
        &workspace,
        &started,
        &output,
        "stale",
        "status_not_mutable",
        "task-pilot does not rewrite in-progress, review, or terminal work",
    );
}

fn proposed_to_backlog_still_applies() {
    let workspace = workspace(None);
    let task = add_task(&workspace.runtime, "promote", TaskStatus::Proposed);
    let prepared = prepare(&workspace, &task.id);
    task::force_update_task_with_identity(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("move to backlog");
    let output = apply(&workspace, &prepared).expect("apply");
    assert_applied(&workspace, &task.id, &output);
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );
}

fn malformed_component_map_fails_apply_without_writing() {
    let workspace = workspace(None);
    let task = add_task(&workspace.runtime, "malformed", TaskStatus::Backlog);
    let before = task::get_task(workspace.runtime.stored(), &task.id).expect("task");
    let mut prepared = prepare(&workspace, &task.id);
    prepared["tasks"][0]["material_components"] = json!("not-an-object");
    let error = apply(&workspace, &prepared).expect_err("malformed components");
    assert!(error.contains("material_components"), "{error}");
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .expect("task")
            .complexity,
        before.complexity
    );
    let history = task::get_task_history(workspace.runtime.stored(), &task.id).expect("history");
    assert!(
        history
            .iter()
            .all(|entry| entry.event != "task_pilot_applied")
    );
}

const CREW_AND_DEPENDENCIES: &str = "\
[workflow.task_pilot_freshness]
material_fields = [\"title\", \"description\", \"criteria\", \"plan\", \"selectors\", \"crew\", \"dependencies\"]
";

fn configured_crew_and_dependency_meaning_drift_are_named() {
    let workspace = workspace(Some(CREW_AND_DEPENDENCIES));
    let task = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "crew".to_string(),
            description: "crew description".to_string(),
            acceptance_criteria: vec!["crew is resolved".to_string()],
            plan: "crew plan".to_string(),
            status: Some(TaskStatus::Backlog),
            crew: Some("opus".to_string()),
            ..Default::default()
        },
    )
    .expect("add crewed task");
    let prepared = prepare(&workspace, &task.id);
    let edited = task::force_update_task_with_identity(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            crew: Some(Some("luna".to_string())),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("change crew");
    let output = apply(&workspace, &prepared).expect("apply");
    assert_refused(
        &workspace,
        &edited,
        &output,
        "superseded",
        "material_changed",
        &format!("{MATERIAL_DETAIL}: crew"),
    );

    let dependency = add_task(&workspace.runtime, "dependency", TaskStatus::Backlog);
    let main = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "dependent".to_string(),
            description: "dependent description".to_string(),
            acceptance_criteria: vec!["dependency meaning is stable".to_string()],
            plan: "dependent plan".to_string(),
            status: Some(TaskStatus::Backlog),
            dependencies: vec![dependency.id.clone()],
            ..Default::default()
        },
    )
    .expect("add dependent task");
    let prepared = prepare(&workspace, &main.id);
    task::force_update_task_with_identity(
        &workspace.runtime,
        &dependency.id,
        TaskUpdateParams {
            description: Some("dependency meaning changed".to_string()),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("edit dependency");
    let before = task::get_task(workspace.runtime.stored(), &main.id).expect("dependent");
    let output = apply(&workspace, &prepared).expect("apply");
    assert_refused(
        &workspace,
        &before,
        &output,
        "stale",
        "material_changed",
        &format!("{MATERIAL_DETAIL}: dependencies"),
    );
}

fn dependency_status_alone_still_applies_and_is_not_named_with_a_title_edit() {
    let workspace = workspace(Some(CREW_AND_DEPENDENCIES));
    let dependency = add_task(&workspace.runtime, "status dependency", TaskStatus::Backlog);
    let main = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "status main".to_string(),
            description: "status main description".to_string(),
            acceptance_criteria: vec!["dependency status can move".to_string()],
            plan: "status main plan".to_string(),
            status: Some(TaskStatus::Backlog),
            dependencies: vec![dependency.id.clone()],
            ..Default::default()
        },
    )
    .expect("add dependent task");
    let prepared = prepare(&workspace, &main.id);
    task::force_update_task_with_identity(
        &workspace.runtime,
        &dependency.id,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("start dependency");
    let output = apply(&workspace, &prepared).expect("apply");
    assert_applied(&workspace, &main.id, &output);

    let dependency = add_task(&workspace.runtime, "mixed dependency", TaskStatus::Backlog);
    let main = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "mixed main".to_string(),
            description: "mixed main description".to_string(),
            acceptance_criteria: vec!["title drift is not a dependency edit".to_string()],
            plan: "mixed main plan".to_string(),
            status: Some(TaskStatus::Backlog),
            dependencies: vec![dependency.id.clone()],
            ..Default::default()
        },
    )
    .expect("add mixed task");
    let prepared = prepare(&workspace, &main.id);
    task::force_update_task_with_identity(
        &workspace.runtime,
        &dependency.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("finish dependency");
    let edited = task::force_update_task_with_identity(
        &workspace.runtime,
        &main.id,
        TaskUpdateParams {
            title: Some("mixed main retitled".to_string()),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("retitle");
    let output = apply(&workspace, &prepared).expect("apply");
    assert_refused(
        &workspace,
        &edited,
        &output,
        "superseded",
        "material_changed",
        &format!("{MATERIAL_DETAIL}: title"),
    );
}

/// A proposed task whose pilot assessment artifact has gone missing (the
/// state a restore without attachments leaves behind) must hold only its own
/// readout. List and show keep serving every task, and the broken task reports
/// its audit as unavailable instead of failing the page.
fn missing_assessment_artifact_degrades_only_its_own_readout() {
    let workspace = workspace(None);
    let broken = add_task(&workspace.runtime, "broken audit", TaskStatus::Proposed);
    let healthy = add_task(&workspace.runtime, "healthy", TaskStatus::Proposed);
    let output = apply(&workspace, &prepare(&workspace, &broken.id)).expect("apply");
    assert_eq!(output["status"], "succeeded", "{output}");
    let comment = task::get_task_comments(workspace.runtime.stored(), &broken.id)
        .expect("comments")
        .into_iter()
        .rev()
        .find(|comment| comment.by == "task-pilot")
        .expect("pilot receipt");
    let reference: Value = serde_json::from_str(&comment.message).expect("reference");
    let path = reference["assessment_artifact"]
        .as_str()
        .expect("assessment artifact path")
        .to_string();
    crate::artifact_tools::drop_artifact_manifest_entry(
        &workspace.runtime.base().global_root(),
        &broken.id,
        &path,
    );
    assert!(
        task::get_task_artifact(workspace.runtime.stored(), &broken.id, &path)
            .expect("artifact read")
            .is_none(),
        "the assessment artifact must now be missing"
    );

    let listed = orbit_core::adapter::tool_execution::run_tool(
        &workspace.runtime,
        "orbit.task.list",
        json!({"status": "proposed"}),
    )
    .expect("list must survive one unreadable pilot audit");
    let rows = listed["tasks"].as_array().expect("task rows");
    let row = |id: &str| {
        rows.iter()
            .find(|row| row["id"] == id)
            .unwrap_or_else(|| panic!("{id} missing from list: {listed}"))
    };
    assert_eq!(row(&healthy.id)["pilot_warnings"], json!([]), "{listed}");
    assert_eq!(
        row(&broken.id)["pilot_warnings"][0]["kind"],
        "pilot_assessment_unavailable",
        "{listed}"
    );

    let shown = orbit_core::adapter::tool_execution::run_tool(
        &workspace.runtime,
        "orbit.task.show",
        json!({"id": broken.id}),
    )
    .expect("show must survive one unreadable pilot audit");
    assert_eq!(
        shown["pilot_warnings"][0]["kind"], "pilot_assessment_unavailable",
        "{shown}"
    );
    assert_eq!(
        shown["resolvable_pilot_admission_hold"],
        json!(false),
        "{shown}"
    );

    // [ORB-25722] Automatic discovery excludes only the broken task.
    let discovered = orbit_core::test_support::EngineHost::new(&workspace.runtime)
        .run_deterministic(
            "prepare_task_pilot",
            &json!({}),
            &json!({
                "workspace_path": workspace.repo.canonicalize().expect("canonicalize repo"),
                "base_branch": "main",
            }),
            ToolContext::default(),
        )
        .expect("automatic discovery must survive one unreadable pilot audit");
    assert_eq!(
        discovered["excluded_by_reason"]["pilot_assessment_unavailable"], 1,
        "{discovered}"
    );
    assert!(
        discovered["task_ids"]
            .as_array()
            .is_some_and(|ids| ids.contains(&json!(healthy.id))),
        "{discovered}"
    );
}

fn unreadable_assessment_degrades_show_and_refuses_admission() {
    for oversized in [false, true] {
        let workspace = workspace(None);
        let task = add_task(&workspace.runtime, "unreadable audit", TaskStatus::Proposed);
        let output = apply(&workspace, &prepare(&workspace, &task.id)).expect("apply");
        assert_eq!(output["status"], "succeeded", "{output}");
        let comment = task::get_task_comments(workspace.runtime.stored(), &task.id)
            .expect("comments")
            .into_iter()
            .rev()
            .find(|comment| comment.by == "task-pilot")
            .expect("pilot receipt");
        let reference: Value = serde_json::from_str(&comment.message).expect("reference");
        let path = reference["assessment_artifact"]
            .as_str()
            .expect("artifact path");
        let blob = crate::artifact_tools::find_artifact_blob(
            &workspace.runtime.base().global_root(),
            &task.id,
            path,
        );
        if oversized {
            let content =
                vec![b'x'; orbit_types::task::MAX_TASK_ARTIFACT_CONTENT_BYTES as usize + 1];
            std::fs::write(&blob, &content).expect("oversize blob");
            let manifest_path = blob
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("manifest.yaml");
            let mut manifest: orbit_types::task::ArtifactManifestV2 =
                serde_yaml::from_str(&std::fs::read_to_string(&manifest_path).expect("manifest"))
                    .expect("parse manifest");
            let entry = manifest
                .files
                .iter_mut()
                .find(|entry| entry.path == path)
                .expect("entry");
            entry.size_bytes = content.len() as u64;
            entry.sha256 = orbit_common::security::release::sha256_hex(&content);
            std::fs::write(manifest_path, serde_yaml::to_string(&manifest).unwrap())
                .expect("write manifest");
        } else {
            std::fs::remove_file(&blob).expect("remove blob");
            std::fs::create_dir(&blob).expect("replace blob with directory");
        }
        let error = orbit_core::app::task::has_resolvable_pilot_admission_hold(
            workspace.runtime.host(),
            &task.id,
        )
        .expect_err("admission must fail closed on unreadable evidence");
        if oversized {
            assert!(
                matches!(error, orbit_common::OrbitError::InvalidInput(_)),
                "{error:?}"
            );
        } else {
            assert!(
                matches!(error, orbit_common::OrbitError::Io(_)),
                "{error:?}"
            );
        }
        let shown = orbit_core::adapter::tool_execution::run_tool(
            &workspace.runtime,
            "orbit.task.show",
            json!({"id": task.id}),
        )
        .expect("show must survive unreadable pilot evidence");
        let warnings = shown["pilot_warnings"].as_array().expect("warnings");
        assert_eq!(warnings.len(), 1, "{shown}");
        assert_eq!(
            warnings[0]["kind"], "pilot_assessment_unavailable",
            "{shown}"
        );
        assert_eq!(shown["resolvable_pilot_admission_hold"], false, "{shown}");
    }
}

fn dangling_or_corrupt_pilot_blob_degrades_show() {
    // 0: blob absent with manifest retained. 1: same-length bytes whose
    // sha256 no longer matches the manifest. 2: appended bytes whose size
    // (and sha256) no longer match the manifest.
    for variant in 0..3 {
        let workspace = workspace(None);
        let task = add_task(&workspace.runtime, "dangling audit", TaskStatus::Proposed);
        let output = apply(&workspace, &prepare(&workspace, &task.id)).expect("apply");
        assert_eq!(output["status"], "succeeded", "{output}");
        let comment = task::get_task_comments(workspace.runtime.stored(), &task.id)
            .expect("comments")
            .into_iter()
            .rev()
            .find(|comment| comment.by == "task-pilot")
            .expect("pilot receipt");
        let reference: Value = serde_json::from_str(&comment.message).expect("reference");
        let path = reference["assessment_artifact"]
            .as_str()
            .expect("artifact path");
        let blob = crate::artifact_tools::find_artifact_blob(
            &workspace.runtime.base().global_root(),
            &task.id,
            path,
        );
        match variant {
            0 => std::fs::remove_file(&blob).expect("remove blob"),
            1 => {
                let mut bytes = std::fs::read(&blob).expect("read blob");
                bytes[0] ^= 0xff;
                std::fs::write(&blob, &bytes).expect("tamper blob");
            }
            _ => {
                let mut bytes = std::fs::read(&blob).expect("read blob");
                bytes.push(b'x');
                std::fs::write(&blob, &bytes).expect("append blob");
            }
        }
        // Store integrity and admission stay fail-closed, and both the full
        // bundle read and the single-artifact read name the same fault.
        let fault = [
            orbit_common::ArtifactPayloadFault::Missing,
            orbit_common::ArtifactPayloadFault::DigestMismatch,
            orbit_common::ArtifactPayloadFault::SizeMismatch,
        ][variant];
        let full_read = task::get_task(workspace.runtime.stored(), &task.id)
            .expect_err("full bundle read must refuse damaged evidence");
        let admission = orbit_core::app::task::has_resolvable_pilot_admission_hold(
            workspace.runtime.host(),
            &task.id,
        )
        .expect_err("admission must refuse damaged evidence");
        for error in [full_read, admission] {
            assert!(
                matches!(
                    &error,
                    orbit_common::OrbitError::TaskBundleCorrupt { payload_fault, .. }
                        if *payload_fault == Some(fault)
                ),
                "variant {variant}: {error:?}"
            );
        }
        let shown = orbit_core::adapter::tool_execution::run_tool(
            &workspace.runtime,
            "orbit.task.show",
            json!({"id": task.id}),
        )
        .unwrap_or_else(|error| {
            panic!("variant {variant}: show must degrade damaged pilot evidence: {error}")
        });
        let warnings = shown["pilot_warnings"].as_array().expect("warnings");
        assert_eq!(warnings.len(), 1, "variant {variant}: {shown}");
        assert_eq!(
            warnings[0]["kind"], "pilot_assessment_unavailable",
            "variant {variant}: {shown}"
        );
        assert_eq!(
            shown["resolvable_pilot_admission_hold"], false,
            "variant {variant}: {shown}"
        );
    }

    // Unrelated structural corruption stays an explicit show error.
    let workspace = workspace(None);
    let task = add_task(
        &workspace.runtime,
        "structurally corrupt",
        TaskStatus::Proposed,
    );
    let output = apply(&workspace, &prepare(&workspace, &task.id)).expect("apply");
    assert_eq!(output["status"], "succeeded", "{output}");
    let comment = task::get_task_comments(workspace.runtime.stored(), &task.id)
        .expect("comments")
        .into_iter()
        .rev()
        .find(|comment| comment.by == "task-pilot")
        .expect("pilot receipt");
    let reference: Value = serde_json::from_str(&comment.message).expect("reference");
    let path = reference["assessment_artifact"]
        .as_str()
        .expect("artifact path");
    let blob = crate::artifact_tools::find_artifact_blob(
        &workspace.runtime.base().global_root(),
        &task.id,
        path,
    );
    let bundle_dir = blob
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .expect("bundle dir");
    std::fs::write(bundle_dir.join("task.yaml"), ": [invalid envelope\n")
        .expect("corrupt envelope");
    let error = task::get_task(workspace.runtime.stored(), &task.id)
        .expect_err("full bundle read must refuse a malformed envelope");
    assert!(
        matches!(
            &error,
            orbit_common::OrbitError::TaskBundleCorrupt {
                payload_fault: None,
                ..
            }
        ),
        "{error:?}"
    );
    orbit_core::adapter::tool_execution::run_tool(
        &workspace.runtime,
        "orbit.task.show",
        json!({"id": task.id}),
    )
    .expect_err("structural corruption must remain an explicit show error");
}

fn backlog_open_decisions_degrade_per_task_and_keep_writes_strict() {
    use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
    use orbit_engine::RunLifecycle;
    use orbit_types::task::{
        DecisionBinding, DecisionGate, DecisionRequest, PilotAdmissionVerdict, TaskArtifact,
    };
    use std::collections::BTreeMap;

    // 0: undecodable receipt body, 1: missing assessment artifact,
    // 2: receipt digest mismatch against stored artifact.
    for variant in 0..3 {
        let workspace = workspace(None);
        let task = add_task(
            &workspace.runtime,
            &format!("backlog unreadable {variant}"),
            TaskStatus::Backlog,
        );
        let operation_id = format!("{variant:064x}");
        let decision = DecisionRequest::new(
            task.id.clone(),
            DecisionGate::PilotAdmission,
            PilotAdmissionVerdict::decision_answers(),
            DecisionBinding::PilotOperation {
                operation_id: operation_id.clone(),
            },
            "task_pilot".into(),
            chrono::Utc::now(),
        );
        orbit_core::test_support::EngineHost::new(&workspace.runtime)
            .apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    append_history: vec![decision.history_entry("task-pilot")],
                    ..Default::default()
                },
            )
            .expect("record decision_requested");

        let receipt_comment = match variant {
            0 => format!("operation_id={operation_id}\n{{\"assessment\":broken"),
            1 => format!(
                "operation_id={operation_id}\n{}",
                json!({
                    "summary": "missing artifact",
                    "assessment_artifact": format!("pilot/assessment-{operation_id}.json"),
                    "assessment_sha256": "0".repeat(64),
                    "operation_id": operation_id,
                })
            ),
            _ => {
                let path = "pilot/assessment.json";
                task::update_task_with_identity(
                    &workspace.runtime,
                    &task.id,
                    TaskUpdateParams {
                        upsert_artifacts: vec![TaskArtifact::from_text(
                            path,
                            json!({"assessment": {"task_id": task.id}}).to_string(),
                        )],
                        ..Default::default()
                    },
                    None,
                    None,
                )
                .expect("store assessment artifact");
                format!(
                    "operation_id={operation_id}\n{}",
                    json!({
                        "summary": "digest mismatch",
                        "assessment_artifact": path,
                        "assessment_sha256": "f".repeat(64),
                        "operation_id": operation_id,
                    })
                )
            }
        };
        task::update_task_as_human(
            &workspace.runtime,
            &task.id,
            TaskUpdateParams {
                comment: Some(receipt_comment),
                ..Default::default()
            },
            "task-pilot".to_string(),
        )
        .expect("record pilot receipt");

        let shown = orbit_core::adapter::tool_execution::run_tool(
            &workspace.runtime,
            "orbit.task.show",
            json!({"id": task.id}),
        )
        .unwrap_or_else(|error| {
            panic!("variant {variant}: orbit.task.show must degrade open_decisions: {error}")
        });
        assert_eq!(
            shown["resolvable_pilot_admission_hold"], false,
            "variant {variant}: {shown}"
        );
        assert_eq!(
            shown.get("open_decisions"),
            Some(&Value::Null),
            "variant {variant}: unreadable pilot evidence must mark open_decisions unknown: {shown}"
        );

        let admission_err = orbit_core::app::task::has_resolvable_pilot_admission_hold(
            workspace.runtime.host(),
            &task.id,
        )
        .expect_err("admission must refuse unreadable pilot evidence");
        let answer_err = task::answer_decision_request_as_human(
            &workspace.runtime,
            &decision.id,
            "clear",
            None,
            "human:daniel".into(),
            None,
        )
        .expect_err("decision answering must refuse unreadable pilot evidence");
        let decision_read_err = task::get_task_decision_requests(&workspace.runtime, &task.id)
            .expect_err("strict decision read must refuse unreadable pilot evidence");
        let projected_err = orbit_core::adapter::tool_execution::run_tool(
            &workspace.runtime,
            "orbit.task.show",
            json!({"id": task.id, "fields": ["open_decisions"]}),
        )
        .expect_err("strict open_decisions field projection must refuse unreadable pilot evidence");
        let expected_sub = match variant {
            0 => "decode pilot assessment:",
            1 => "not found",
            _ => "pilot assessment artifact digest mismatch",
        };
        let open_decisions_error = shown["open_decisions_error"]
            .as_str()
            .unwrap_or_else(|| panic!("variant {variant}: missing open_decisions_error: {shown}"));
        assert!(
            open_decisions_error
                .to_ascii_lowercase()
                .contains(expected_sub),
            "variant {variant}: expected '{expected_sub}' in '{open_decisions_error}'"
        );
        assert!(
            admission_err.to_string().ends_with(open_decisions_error),
            "variant {variant}: open_decisions_error '{open_decisions_error}' must match underlying cause '{}'",
            admission_err
        );
        for err in [
            &admission_err,
            &answer_err,
            &decision_read_err,
            &projected_err,
        ] {
            let text = err.to_string();
            assert!(
                text.to_ascii_lowercase().contains(expected_sub),
                "variant {variant}: expected '{expected_sub}' in '{text}'"
            );
        }
        assert_eq!(
            answer_err.to_string(),
            admission_err.to_string(),
            "variant {variant}: answering error text must stay identical"
        );
        assert_eq!(
            decision_read_err.to_string(),
            admission_err.to_string(),
            "variant {variant}: strict decision read error text must stay identical"
        );
        assert_eq!(
            projected_err.to_string(),
            admission_err.to_string(),
            "variant {variant}: open_decisions projection error text must stay identical"
        );

        // A request that does not depend on pilot evidence stays visible
        // alongside the unreadable-evidence signal.
        let non_pilot = DecisionRequest::new(
            task.id.clone(),
            DecisionGate::ResidentAuthority,
            vec![orbit_types::task::DecisionAnswer::plain(
                "approve",
                "Approve",
                "Grant requested authority",
            )],
            DecisionBinding::ResidentAuthority { revision: 0 },
            "resident".into(),
            chrono::Utc::now(),
        );
        orbit_core::test_support::EngineHost::new(&workspace.runtime)
            .apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    append_history: vec![non_pilot.history_entry("resident")],
                    ..Default::default()
                },
            )
            .expect("record non-pilot decision_requested");
        let with_non_pilot = orbit_core::adapter::tool_execution::run_tool(
            &workspace.runtime,
            "orbit.task.show",
            json!({"id": task.id}),
        )
        .expect("show with non-pilot request and unreadable pilot evidence");
        assert_eq!(
            with_non_pilot["open_decisions"][0]["id"], non_pilot.id,
            "variant {variant}: non-pilot request must remain visible: {with_non_pilot}"
        );
        assert_eq!(
            with_non_pilot["open_decisions_error"].as_str(),
            Some(open_decisions_error),
            "variant {variant}: unreadable pilot evidence must still be reported: {with_non_pilot}"
        );

        // A backlog task with no decision request carries neither key, even
        // when its pilot evidence is unreadable.
        let no_decision = add_task(
            &workspace.runtime,
            &format!("backlog no decision {variant}"),
            TaskStatus::Backlog,
        );
        task::update_task_as_human(
            &workspace.runtime,
            &no_decision.id,
            TaskUpdateParams {
                comment: Some(format!(
                    "operation_id={operation_id}\n{{\"assessment\":broken"
                )),
                ..Default::default()
            },
            "task-pilot".to_string(),
        )
        .expect("record unreadable pilot receipt on task without decision");
        let shown_no_decision = orbit_core::adapter::tool_execution::run_tool(
            &workspace.runtime,
            "orbit.task.show",
            json!({"id": no_decision.id}),
        )
        .expect("show backlog task without decision request");
        assert!(
            shown_no_decision.get("open_decisions").is_none(),
            "variant {variant}: task without decision request must omit open_decisions: {shown_no_decision}"
        );
        assert!(
            shown_no_decision.get("open_decisions_error").is_none(),
            "variant {variant}: task without decision request must carry no open_decisions_error: {shown_no_decision}"
        );
    }

    // An unrelated structural error raised while computing the hold still
    // propagates through both dashboard row projection and task_show_json.
    let workspace = workspace(None);
    let task = add_task(
        &workspace.runtime,
        "backlog manifest corruption",
        TaskStatus::Backlog,
    );
    let operation_id = "e".repeat(64);
    let path = "pilot/assessment.json";
    task::update_task_with_identity(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                path,
                json!({"assessment": {"task_id": task.id}}).to_string(),
            )],
            ..Default::default()
        },
        None,
        None,
    )
    .expect("store assessment artifact");
    let decision = DecisionRequest::new(
        task.id.clone(),
        DecisionGate::PilotAdmission,
        PilotAdmissionVerdict::decision_answers(),
        DecisionBinding::PilotOperation {
            operation_id: operation_id.clone(),
        },
        "task_pilot".into(),
        chrono::Utc::now(),
    );
    orbit_core::test_support::EngineHost::new(&workspace.runtime)
        .apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                append_history: vec![decision.history_entry("task-pilot")],
                ..Default::default()
            },
        )
        .expect("record decision_requested");
    task::update_task_as_human(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            comment: Some(format!(
                "operation_id={operation_id}\n{}",
                json!({
                    "summary": "valid receipt",
                    "assessment_artifact": path,
                    "assessment_sha256": "0".repeat(64),
                    "operation_id": operation_id,
                })
            )),
            ..Default::default()
        },
        "task-pilot".to_string(),
    )
    .expect("record pilot receipt");

    let row = task::get_task_row(workspace.runtime.stored(), &task.id).expect("read row");
    let blob = crate::artifact_tools::find_artifact_blob(
        &workspace.runtime.base().global_root(),
        &task.id,
        path,
    );
    let manifest_path = blob
        .parent()
        .and_then(Path::parent)
        .expect("artifacts dir")
        .join("manifest.yaml");
    std::fs::write(&manifest_path, ": [invalid manifest\n").expect("corrupt manifest");

    let core = orbit_core::composition::core_for_command(workspace.runtime.clone());
    let row_err = task::exec(
        &core,
        task::Command::Read(task::Read::Rows(Box::new(task::RowsRead {
            rows: vec![row.clone()],
            riskiness: None,
        }))),
    )
    .and_then(task::Outcome::into_rows)
    .expect_err("structural manifest corruption must propagate through row projection");
    assert!(
        matches!(
            &row_err,
            orbit_common::OrbitError::TaskBundleCorrupt {
                payload_fault: None,
                ..
            }
        ),
        "{row_err:?}"
    );
    let show_err = task::task_show_json(&workspace.runtime, &row, &BTreeMap::new())
        .expect_err("structural manifest corruption must propagate through task_show_json");
    assert!(
        matches!(
            &show_err,
            orbit_common::OrbitError::TaskBundleCorrupt {
                payload_fault: None,
                ..
            }
        ),
        "{show_err:?}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    meaning_edits_name_the_drifted_component_and_write_nothing_scenarios,
    meaning_edits_name_the_drifted_component_and_write_nothing,
    context_files_outside_freshness_stay_context_files_changed,
    task_prepared_in_progress_is_not_rewritten,
    proposed_to_backlog_still_applies,
    malformed_component_map_fails_apply_without_writing,
    configured_crew_and_dependency_meaning_drift_are_named,
    dependency_status_alone_still_applies_and_is_not_named_with_a_title_edit,
    missing_assessment_artifact_degrades_only_its_own_readout,
    unreadable_assessment_degrades_show_and_refuses_admission,
    dangling_or_corrupt_pilot_blob_degrades_show,
    backlog_open_decisions_degrade_per_task_and_keep_writes_strict
);
