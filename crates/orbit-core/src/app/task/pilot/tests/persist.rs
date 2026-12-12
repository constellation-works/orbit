//! Prepare/apply classification of status changes and material drift.

use orbit_engine::Dispatch;
use orbit_tools::ToolContext;
use orbit_types::task::{Task, TaskStatus};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

use crate::OrbitRuntime;
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::app::task::pilot::persist::lock_hook::{self, Point};
use crate::app::task::{TaskAddParams, TaskUpdateParams};
use crate::composition::tests::fixture::runtime_with_workspace_config;

pub(super) struct Workspace {
    _root: TempDir,
    pub(super) runtime: OrbitRuntime,
    pub(super) repo: PathBuf,
}

pub(super) fn workspace(config_toml: Option<&str>) -> Workspace {
    let (root, runtime, _) = runtime_with_workspace_config(config_toml);
    let repo = runtime.paths().repo_root.clone();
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
    git_out(repo, args);
}

pub(super) fn git_out(repo: &Path, args: &[&str]) -> String {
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
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// The observed-revision proof a pilot that read `prepared`'s checkout
/// reports: the prepared `source_revision` and its tree.
pub(super) fn proof(prepared: &Value) -> (String, String) {
    let revision = prepared["source"]["source_revision"]
        .as_str()
        .expect("prepared source revision")
        .to_string();
    let repo = prepared["workspace_path"].as_str().expect("workspace path");
    let tree = git_out(
        Path::new(repo),
        &["rev-parse", &format!("{revision}^{{tree}}")],
    );
    (revision, tree)
}

fn add_task(runtime: &OrbitRuntime, title: &str, status: TaskStatus) -> Task {
    task::add_task(
        runtime.run(),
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
    workspace
        .runtime
        .run()
        .engine_host()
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

fn apply_naming_blockers(
    runtime: &OrbitRuntime,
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
    let (revision, tree) = proof(prepared);
    runtime
        .run()
        .engine_host()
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

/// Two applications whose proposed edges close a cycle only together, each
/// acyclic alone: existing B -> C and D -> A, proposed A -> B and C -> D.
/// The second discovers its graph before the first writes and locks it after,
/// so its discovery is stale by the time it holds its locks. Locking only the
/// assessed task and its direct prerequisites let each walk wait on a task
/// the other held until both timed out [ORB-15408].
#[test]
fn overlapping_pilot_graphs_lock_in_order_and_refuse_the_closing_edge() {
    let workspace = workspace(None);
    let mut ids: Vec<String> = ["first", "second", "third", "fourth"]
        .into_iter()
        .map(|title| add_task(&workspace.runtime, title, TaskStatus::Backlog).id)
        .collect();
    ids.sort();
    let [a, b, c, d] = <[String; 4]>::try_from(ids).expect("four tasks");
    for (task, dependency) in [(&b, &c), (&d, &a)] {
        task::update_task(
            workspace.runtime.run(),
            task,
            TaskUpdateParams {
                dependencies: Some(vec![dependency.clone()]),
                ..Default::default()
            },
        )
        .expect("existing edge");
    }
    let first_prepared = prepare(&workspace, &a);
    let second_prepared = prepare(&workspace, &c);

    let paths = workspace.runtime.paths().clone();
    let open =
        || crate::composition::from_roots(&paths.global_dir, &paths.orbit_dir).expect("runtime");
    let discovered = Arc::new(Barrier::new(2));
    let (first_locked, first_holds_locks) = mpsc::channel();
    let second_discoveries = Arc::new(AtomicUsize::new(0));
    let (first, second) = thread::scope(|scope| {
        let first = scope.spawn(|| {
            let runtime = open();
            let discovered = Arc::clone(&discovered);
            let mut points = Vec::new();
            lock_hook::set(Some(Box::new(move |point| {
                if points.contains(&point) {
                    return;
                }
                points.push(point);
                match point {
                    Point::Discovered => {
                        discovered.wait();
                    }
                    Point::Locked => first_locked.send(()).expect("signal first locks"),
                    Point::BeforeDiscovery | Point::BeforeFindingRejection => {}
                }
            })));
            let output =
                apply_naming_blockers(&runtime, &first_prepared, &[format!("Wait for {b}")]);
            lock_hook::set(None);
            output
        });
        let second = scope.spawn(|| {
            let runtime = open();
            let discovered = Arc::clone(&discovered);
            let discoveries = Arc::clone(&second_discoveries);
            lock_hook::set(Some(Box::new(move |point| {
                if point != Point::Discovered || discoveries.fetch_add(1, Ordering::SeqCst) > 0 {
                    return;
                }
                discovered.wait();
                first_holds_locks
                    .recv_timeout(Duration::from_secs(120))
                    .expect("first application holds its locks");
            })));
            let output =
                apply_naming_blockers(&runtime, &second_prepared, &[format!("Wait for {d}")]);
            lock_hook::set(None);
            output
        });
        (
            first.join().expect("first application"),
            second.join().expect("second application"),
        )
    });

    let first = first.expect("first application runs");
    assert_eq!(first["status"], "succeeded", "{first}");
    assert_eq!(first["applied_count"], 1, "{first}");
    let second = second.expect("second application runs");
    assert_eq!(second["status"], "failed", "{second}");
    assert_eq!(second["applied_count"], 0, "{second}");
    let error = second["error"].as_str().expect("second application error");
    assert!(
        error.contains("dependency cycle"),
        "the closing edge is refused by the cycle check, not a lock timeout: {error}"
    );
    assert_eq!(
        second_discoveries.load(Ordering::SeqCst),
        2,
        "the second application rediscovers the graph the first one grew"
    );
    let dependencies = |id: &String| {
        task::get_task(workspace.runtime.stored(), id)
            .expect("task")
            .dependencies()
    };
    assert_eq!(dependencies(&a), std::slice::from_ref(&b));
    assert_eq!(dependencies(&b), std::slice::from_ref(&c));
    assert!(dependencies(&c).is_empty());
    assert_eq!(dependencies(&d), std::slice::from_ref(&a));
}

/// A sweep-seeded footprint is a starting point, not a ceiling: the pilot keeps
/// the seeded selector and can still add the real repair site beside it.
#[test]
fn seeded_scope_is_retained_when_pilot_widens_selectors() {
    let workspace = workspace(None);
    std::fs::write(workspace.repo.join("SEED.md"), "seed\n").expect("write seed");
    git(&workspace.repo, &["add", "SEED.md"]);
    git(&workspace.repo, &["commit", "-m", "seed file"]);
    let task = task::add_task(
        workspace.runtime.run(),
        TaskAddParams {
            title: "Seeded sweep task".to_string(),
            description: "Seeded description".to_string(),
            acceptance_criteria: vec!["Seeded is done.".to_string()],
            plan: "Seeded plan".to_string(),
            context_files: vec!["file:SEED.md".to_string()],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .expect("add seeded task");
    let prepared = prepare(&workspace, &task.id);
    assert_eq!(
        prepared["tasks"][0]["context_files_before"],
        json!(["file:SEED.md"]),
        "{prepared}"
    );
    let task_entry = prepared["tasks"][0].clone();
    let (revision, tree) = proof(&prepared);
    let output = workspace
        .runtime.run().engine_host()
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
                    "task_ids": [task.id],
                    "tasks": [{
                        "task_id": task_entry["task_id"],
                        "context_files_before": task_entry["context_files_before"],
                        "context_files_after": ["file:README.md", "file:SEED.md"],
                        "disposition": "selectors",
                        "recommended_crew": "opus",
                        "recommended_complexity": "low",
                        "assessment_rationale": "SEED.md is the sweep seed; README.md is the repair site.",
                        "validation_approach": "Run the prepare and apply actions.",
                        "confidence": "high",
                        "evidence_gaps": [],
                        "reassessment_triggers": [],
                        "blocked_by": [],
                        "adr_conflicts": [],
                        "utility_warnings": [],
                        "surface_warnings": [],
                        "duplicate_of": Value::Null,
                        "already_landed": Value::Null,
                    }],
                }],
            }),
            ToolContext::default(),
        )
        .expect("apply pilot widening");
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
    let updated = task::get_task(workspace.runtime.stored(), &task.id).expect("task");
    let mut selectors = updated.context_files.clone();
    selectors.sort();
    assert_eq!(
        selectors,
        vec!["file:README.md".to_string(), "file:SEED.md".to_string()],
        "the pilot keeps the seed and adds the repair site"
    );
}

fn apply_finding_invalid(runtime: &OrbitRuntime, prepared: &Value) -> Value {
    let task = &prepared["tasks"][0];
    let (revision, tree) = proof(prepared);
    runtime
        .run()
        .engine_host()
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
                    "task_ids": [task["task_id"]],
                    "tasks": [{
                        "task_id": task["task_id"],
                        "context_files_before": task["context_files_before"],
                        "context_files_after": [],
                        "disposition": "verified_no_diff",
                        "evidence": "The defect the review describes does not exist.",
                        "recommended_crew": "opus",
                        "recommended_complexity": "low",
                        "assessment_rationale": "README.md was read at the pinned revision.",
                        "validation_approach": "Inspect the persisted verdict.",
                        "confidence": "high",
                        "context_evidence_dropped": [],
                        "evidence_gaps": [],
                        "reassessment_triggers": [],
                        "blocked_by": [],
                        "adr_conflicts": [],
                        "utility_warnings": [],
                        "surface_warnings": [],
                        "duplicate_of": Value::Null,
                        "already_landed": Value::Null,
                        "finding_invalid": { "evidence": "README.md:1 is the fixture line." },
                    }],
                }],
            }),
            ToolContext::default(),
        )
        .expect("apply task pilot")
}

/// The pilot write commits and releases its locks before the rejection runs.
/// A task edited or settled in that window keeps its state: the verdict judged
/// the sealed material, and a fresh read must not bless what replaced it.
#[test]
fn a_finding_changed_after_the_pilot_write_is_not_rejected() {
    #[derive(PartialEq)]
    enum Change {
        Edit,
        Settle,
        Untouched,
    }
    for change in [Change::Edit, Change::Settle, Change::Untouched] {
        let workspace = workspace(None);
        let task = task::add_task(
            workspace.runtime.run(),
            TaskAddParams {
                title: "README is parsed twice".into(),
                description: "The review claims README.md is parsed twice.".into(),
                acceptance_criteria: vec!["README.md is parsed once.".into()],
                tags: vec!["code-review".into()],
                plan: "Inspect the cited source.".into(),
                context_files: vec!["file:README.md".into()],
                task_type: Some(orbit_types::task::TaskType::Bug),
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        )
        .expect("add finding");
        let prepared = prepare(&workspace, &task.id);
        let paths = workspace.runtime.paths().clone();
        let id = task.id.clone();
        let edit = matches!(change, Change::Edit);
        let settle = matches!(change, Change::Settle);
        lock_hook::set(Some(Box::new(move |point| {
            if point != Point::BeforeFindingRejection {
                return;
            }
            let runtime = crate::composition::from_roots(&paths.global_dir, &paths.orbit_dir)
                .expect("runtime");
            if edit {
                task::update_task(
                    runtime.run(),
                    &id,
                    TaskUpdateParams {
                        description: Some("The review now claims something else.".into()),
                        ..Default::default()
                    },
                )
                .expect("edit the finding");
            }
            if settle {
                task::update_task(
                    runtime.run(),
                    &id,
                    TaskUpdateParams {
                        status: Some(TaskStatus::Archived),
                        ..Default::default()
                    },
                )
                .expect("settle the finding");
            }
        })));
        let applied = apply_finding_invalid(&workspace.runtime, &prepared);
        lock_hook::set(None);
        let rejection = &applied["tasks"][0]["finding_rejection"];
        let current = task::get_task(workspace.runtime.stored(), &task.id).expect("task");
        let verdict =
            task::finding_verification(workspace.runtime.stored(), &task.id).expect("read verdict");
        match change {
            Change::Untouched => {
                assert_eq!(rejection["recorded"], true, "{applied}");
                assert_eq!(current.status, TaskStatus::Rejected);
                assert!(verdict.is_some());
                // Replaying the same application records nothing twice.
                let history = task::get_task_history(workspace.runtime.stored(), &task.id).unwrap();
                let replay = apply_finding_invalid(&workspace.runtime, &prepared);
                assert_eq!(
                    task::get_task_history(workspace.runtime.stored(), &task.id).unwrap(),
                    history,
                    "{replay}"
                );
                assert_eq!(
                    task::get_task(workspace.runtime.stored(), &task.id)
                        .unwrap()
                        .status,
                    TaskStatus::Rejected
                );
            }
            Change::Edit | Change::Settle => {
                assert_eq!(rejection["recorded"], false, "{applied}");
                let expected = if change == Change::Edit {
                    ("material_changed", TaskStatus::Proposed)
                } else {
                    ("status_changed", TaskStatus::Archived)
                };
                assert_eq!(rejection["reason"], expected.0, "{applied}");
                assert_eq!(current.status, expected.1);
                assert!(verdict.is_none(), "no stale verdict is recorded");
            }
        }
    }
}

/// [ORB-25722] A task deleted after assess and before graph discovery is a
/// stale `task_deleted` outcome, as it is under the locks, not `apply_failed`.
#[test]
fn a_task_deleted_before_graph_discovery_is_stale() {
    let workspace = workspace(None);
    let task = add_task(&workspace.runtime, "deleted", TaskStatus::Proposed);
    let prepared = prepare(&workspace, &task.id);
    let paths = workspace.runtime.paths().clone();
    let id = task.id.clone();
    lock_hook::set(Some(Box::new(move |point| {
        if point == Point::BeforeDiscovery {
            task::delete_task(
                crate::composition::from_roots(&paths.global_dir, &paths.orbit_dir)
                    .expect("runtime")
                    .stored(),
                &id,
            )
            .expect("delete the task");
        }
    })));
    let applied = apply_naming_blockers(&workspace.runtime, &prepared, &[]);
    lock_hook::set(None);
    let applied = applied.expect("apply reports the deleted task");
    let outcome = &applied["task_outcomes"][0];
    assert_eq!(outcome["outcome"], "stale", "{applied}");
    assert_eq!(outcome["reason"], "task_deleted", "{applied}");
}
