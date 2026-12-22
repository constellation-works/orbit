//! Backlog work that declares no footprint [ORB-15191].
//!
//! A backlog task with no `context_files` holds no file lock. Three such tasks
//! promoted into a live four-slot drain used to run concurrently and all edit
//! one stylesheet. Now a multi-slot drain or ship waits for the task pilot to
//! persist selectors, and when no pilot will, runs the task only alone. A
//! single-slot drain and an explicitly selected ship keep admitting it.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_core::runtime::Run;
use orbit_engine::Dispatch;
use orbit_tools::ToolContext;
use orbit_types::task::{TaskComplexity, TaskPilotState, TaskStatus};
use serde_json::{Value, json};

use super::{
    Seed, admitted, as_operator, configured_runtime, list_backlog_tasks, readiness_task,
    reserve_locks, running_run, runtime, seed, write_files,
};

const MACHINE: &str = "fixture-machine";

const PILOT: &str = "fixture-pilot";

/// A state-triggered task pilot this host owns, as `orbit routine` declares it.
fn write_pilot(repo: &std::path::Path, owner: &str, enabled: bool) {
    let routines = repo.join(".orbit/routines");
    std::fs::create_dir_all(&routines).unwrap();
    let routine = json!({
        "schemaVersion": 1, "name": PILOT, "enabled": enabled,
        "target": "job:task_pilot_pipeline",
        "trigger": {"state": {
            "kind": "preparation_eligible", "owner_machine": owner, "branch": "main",
            "debounce_minutes": 2, "max_wait_minutes": 10, "max_items": 50,
            "retries": 1, "deadline_minutes": 90,
        }},
    });
    std::fs::write(routines.join("fixture-pilot.yaml"), routine.to_string()).unwrap();
}

fn empty(runtime: &Run, title: &str) -> String {
    seed(
        runtime,
        Seed {
            title,
            context_files: Some(&[]),
            ..Seed::default()
        },
    )
    .id
}

fn classify_with(runtime: &Run, drain: &str, slots: u32) -> Value {
    orbit_core::test_support::EngineHost::new(runtime)
        .run_deterministic(
            "classify_workspace_auto_tasks",
            &json!({}),
            &json!({"run_id": drain, "max_active_leaf_runs": slots}),
            ToolContext::default(),
        )
        .expect("classify")
}

fn deferred<'a>(wave: &'a Value, task: &str) -> &'a Value {
    wave["deferred_conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task)
        .unwrap_or_else(|| panic!("{task} is not deferred: {wave:#}"))
}

fn set_context(runtime: &Run, task: &str, selectors: &[&str]) {
    task::update_task_as_human(
        runtime,
        task,
        TaskUpdateParams {
            context_files: Some(selectors.iter().map(ToString::to_string).collect()),
            ..Default::default()
        },
        "fixture operator".into(),
    )
    .unwrap();
}

/// Append the receipt a task-pilot assessment leaves, as the pilot does.
fn record_pilot_assessment(runtime: &Run, task: &str) {
    let feasibility_rules = orbit_core::test_support::pilot_feasibility_rules_digest();
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(&runtime.base().global_root()),
    )
    .unwrap();
    let at = chrono::Utc::now();
    orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
        registry,
        runtime.base().workspace_id().unwrap(),
        runtime.stored().sqlite_store().unwrap(),
    )
    .unwrap()
    .task
    .history
    .update_task_history(
        task,
        orbit_store::contract::TaskHistoryUpdateParams {
            actor: "task-pilot".into(),
            append_comments: vec![orbit_types::task::TaskComment {
                actor: None,
                at,
                by: "task-pilot".into(),
                // The pilot seals the feasibility rules it ran under; a receipt
                // without the current digest is stale.
                message: format!(
                    "operation_id=fixture-pilot\n{}",
                    json!({"assessment": {}, "pilot_feasibility_rules": feasibility_rules}),
                ),
                operation_id: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
}

/// With a pilot that will prepare them, two empty-context backlog tasks wait
/// for it in a multi-slot drain, its readiness and a discovery ship, and run
/// under the ordinary lock rules once they carry selectors. A single-slot
/// drain and an explicit ship admit them as before. Once the pilot has
/// assessed a task and left it without selectors, it stops waiting and goes
/// only alone.
fn a_multi_slot_drain_waits_for_the_pilot_to_prepare_empty_context_work() {
    let (_root, runtime, repo) = runtime();
    let runtime =
        orbit_core::runtime::with_automation_machine_identity(runtime, Some(MACHINE.into()));
    write_pilot(&repo, MACHINE, true);
    let first = empty(&runtime, "restyle cards");
    let second = empty(&runtime, "restyle code");
    let drain = running_run(&runtime, "workspace_auto_pipeline", json!({}));

    assert!(
        orbit_core::app::routine::pause_routine(
            orbit_core::app::routine::RoutineStore {
                env: runtime.base().env(),
                opener: orbit_core::composition::store_opener(),
                global_root: &runtime.base().global_root()
            },
            PILOT,
            "fixture",
        )
        .unwrap()
    );
    let paused = classify_with(&runtime, &drain, 2);
    assert_eq!(deferred(&paused, &first)["reason"], "awaiting_footprint");
    assert!(
        orbit_core::app::routine::resume_routine(
            orbit_core::app::routine::RoutineStore {
                env: runtime.base().env(),
                opener: orbit_core::composition::store_opener(),
                global_root: &runtime.base().global_root()
            },
            PILOT,
        )
        .unwrap()
    );

    let wave = classify_with(&runtime, &drain, 2);
    assert_eq!(wave["loose_task_ids"], json!([]), "{wave:#}");
    for task in [&first, &second] {
        let entry = deferred(&wave, task);
        assert_eq!(entry["reason"], "awaiting_footprint", "{entry}");
        assert!(entry["detail"].is_string(), "{entry}");
    }
    let shown = as_operator(&runtime, "orbit.workflow.run.show", json!({"id": drain}));
    let waiting = shown["drain_last_pass"]["deferred"].as_array().unwrap();
    assert_eq!(waiting.len(), 2, "{shown:#}");
    assert!(
        waiting
            .iter()
            .all(|entry| entry["reason"] == "awaiting_footprint"),
        "{shown:#}"
    );
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&runtime, &[], Some(2), 50, &[])
            .unwrap();
    for task in [&first, &second] {
        let entry = readiness_task(&readiness, task);
        assert_eq!(entry["reason"], "awaiting_footprint", "{entry}");
        assert_ne!(entry["eligible"], true, "{entry}");
    }
    let discovery = list_backlog_tasks(&runtime, json!({}));
    assert_eq!(admitted(&discovery), Vec::<String>::new(), "{discovery:#}");
    for task in [&first, &second] {
        assert_eq!(
            super::excluded_entry(&discovery, task)["reason"],
            "awaiting_footprint",
            "{discovery:#}"
        );
    }

    // An explicitly selected ship and a one-slot drain keep today's rule.
    let explicit = list_backlog_tasks(&runtime, json!({"task_ids": [first, second]}));
    assert_eq!(
        admitted(&explicit),
        vec![first.clone(), second.clone()],
        "{explicit:#}"
    );
    let single = classify_with(&runtime, &drain, 1);
    assert_eq!(single["loose_task_ids"], json!([first]), "{single:#}");

    // Selectors persisted: ordinary lock rules, overlapping then disjoint.
    write_files(&repo, &["site/custom.css", "site/code.css"]);
    set_context(&runtime, &first, &["file:site/custom.css"]);
    set_context(&runtime, &second, &["file:site/custom.css"]);
    let overlapping = classify_with(&runtime, &drain, 2);
    assert_eq!(
        overlapping["loose_task_ids"],
        json!([first]),
        "{overlapping:#}"
    );
    let entry = deferred(&overlapping, &second);
    assert_eq!(entry["reason"], "conflict_deferred", "{entry}");
    assert_eq!(entry["blocking_task_ids"], json!([first]), "{entry}");
    set_context(&runtime, &second, &["file:site/code.css"]);
    let disjoint = classify_with(&runtime, &drain, 2);
    assert_eq!(
        disjoint["loose_task_ids"],
        json!([first, second]),
        "{disjoint:#}"
    );

    // Assessed and still empty: the pilot declined, so the task stops
    // waiting and goes alone, behind the work ranked ahead of it.
    let declined = empty(&runtime, "restyle footer");
    let waiting = classify_with(&runtime, &drain, 3);
    assert_eq!(
        deferred(&waiting, &declined)["reason"],
        "awaiting_footprint",
        "{waiting:#}"
    );
    record_pilot_assessment(&runtime, &declined);
    let assessed = classify_with(&runtime, &drain, 3);
    assert_eq!(
        assessed["loose_task_ids"],
        json!([first, second]),
        "{assessed:#}"
    );
    let entry = deferred(&assessed, &declined);
    assert_eq!(entry["reason"], "awaiting_exclusive_slot", "{entry}");
    assert_eq!(entry["conflicts"], json!([]), "{entry}");

    // Give the assessed task its own footprint so it cannot reserve the
    // tree ahead of the ineligible one.
    write_files(&repo, &["site/footer.css"]);
    set_context(&runtime, &declined, &["file:site/footer.css"]);
    let ineligible = empty(&runtime, "ineligible");
    set_tags(&runtime, &ineligible, &["no-pilot"]);
    let wave = classify_with(&runtime, &drain, 4);
    assert_eq!(
        deferred(&wave, &ineligible)["reason"],
        "awaiting_exclusive_slot"
    );
}

/// With a pilot owned elsewhere, empty-context work applies the whole-tree rule: it is admitted
/// only when nothing else editing is in flight or ahead of it in the wave,
/// blocks other editing work while it runs, and, when it must wait, reserves
/// the tree so lower-ranked editing work cannot keep it waiting. Work tagged
/// `no-diff-expected` neither waits nor is held.
fn an_enabled_pilot_owned_elsewhere_keeps_the_whole_tree_rule() {
    let (_root, runtime, repo) = runtime();
    let runtime =
        orbit_core::runtime::with_automation_machine_identity(runtime, Some(MACHINE.into()));
    write_pilot(&repo, "other-machine", true);
    let first = empty(&runtime, "restyle cards");
    let second = empty(&runtime, "restyle code");
    let editing = seed(&runtime, Seed::default()).id;
    let no_diff = seed(
        &runtime,
        Seed {
            title: "side effects only",
            tags: &["no-diff-expected"],
            context_files: Some(&[]),
            ..Seed::default()
        },
    )
    .id;
    let drain = running_run(&runtime, "workspace_auto_pipeline", json!({}));

    // Nothing in flight: the first goes alone, holding the tree in its wave.
    let wave = classify_with(&runtime, &drain, 4);
    assert_eq!(wave["loose_task_ids"], json!([first, no_diff]), "{wave:#}");
    for task in [&second, &editing] {
        let entry = deferred(&wave, task);
        assert_eq!(entry["reason"], "conflict_deferred", "{entry}");
        assert_eq!(entry["blocking_task_ids"], json!([first]), "{entry}");
        assert_eq!(entry["conflicts"][0]["provenance"], "same_wave", "{entry}");
    }
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&runtime, &[], Some(4), 50, &[])
            .unwrap();
    assert_eq!(readiness_task(&readiness, &first)["reason"], "ready");
    let entry = readiness_task(&readiness, &second);
    assert_eq!(entry["reason"], "conflict_deferred", "{entry}");
    assert_eq!(entry["blocking_task_ids"], json!([first]), "{entry}");

    // While it runs it holds the tree.
    running_run(&runtime, "task_auto_pipeline", json!({"task_ids": [first]}));
    let held = classify_with(&runtime, &drain, 4);
    assert_eq!(held["loose_task_ids"], json!([no_diff]), "{held:#}");
    for task in [&second, &editing] {
        let entry = deferred(&held, task);
        assert_eq!(entry["blocking_task_ids"], json!([first]), "{entry}");
        assert_eq!(
            entry["conflicts"][0]["provenance"], "unknown_footprint",
            "{entry}"
        );
    }

    // Once the running task declares a footprint, a leaf is still in
    // flight: the next empty-context task waits for an exclusive slot and
    // reserves the tree, so the editing task ranked behind it waits too.
    write_files(&repo, &["src/lib.rs"]);
    set_context(&runtime, &first, &["dir:src"]);
    let reserved = classify_with(&runtime, &drain, 4);
    assert_eq!(reserved["loose_task_ids"], json!([no_diff]), "{reserved:#}");
    let entry = deferred(&reserved, &second);
    assert_eq!(entry["reason"], "awaiting_exclusive_slot", "{entry}");
    assert!(entry["detail"].is_string(), "{entry}");
    let entry = deferred(&reserved, &editing);
    assert_eq!(entry["blocking_task_ids"], json!([second]), "{entry}");
    assert_eq!(
        entry["conflicts"][0]["provenance"], "exclusive_reservation",
        "{entry}"
    );
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&runtime, &[], Some(4), 50, &[])
            .unwrap();
    let entry = readiness_task(&readiness, &second);
    assert_eq!(entry["reason"], "awaiting_exclusive_slot", "{entry}");
    let discovery = list_backlog_tasks(&runtime, json!({}));
    assert!(!admitted(&discovery).contains(&second), "{discovery:#}");
    assert_eq!(
        super::excluded_entry(&discovery, &second)["reason"],
        "awaiting_exclusive_slot",
        "{discovery:#}"
    );
}

/// A minted `comment-hygiene` instance is prepared before admission: it
/// mints `proposed` without selectors, so with no pilot a multi-slot drain
/// admits unrelated editing work instead of holding the whole tree for it.
/// Pre-admission preparation (the pilot's selector write, then approval to
/// backlog) establishes the batch footprint before any claim, after which
/// the instance and disjoint editing work admit together.
fn comment_hygiene_is_prepared_before_admission() {
    let (_root, runtime, repo) = runtime();
    let definitions = runtime.base().paths().local_dir.join("auto_tasks");
    std::fs::create_dir_all(&definitions).unwrap();
    std::fs::write(
        definitions.join("comment-hygiene.yaml"),
        include_str!("../../../assets/auto_tasks/comment-hygiene.yaml"),
    )
    .unwrap();
    write_files(&repo, &["src/checked.rs", "src/other.rs"]);
    let minted = orbit_core::app::auto_task::auto_task_mint(&runtime, "comment-hygiene").unwrap();
    assert_eq!(
        minted.status,
        TaskStatus::Proposed,
        "a selector-free editing chore must wait for preparation, not backlog admission"
    );
    assert!(minted.context_files.is_empty(), "{minted:?}");
    let editing = seed(
        &runtime,
        Seed {
            title: "unrelated editing",
            context_files: Some(&["file:src/other.rs"]),
            ..Seed::default()
        },
    )
    .id;
    let drain = running_run(&runtime, "workspace_auto_pipeline", json!({}));

    // No pilot: the unprepared instance is no drain candidate, so it cannot
    // defer unrelated editing work with a whole-tree conflict.
    let wave = classify_with(&runtime, &drain, 2);
    assert_eq!(wave["loose_task_ids"], json!([editing]), "{wave:#}");
    assert_eq!(
        admitted(&list_backlog_tasks(&runtime, json!({}))),
        vec![editing.clone()]
    );

    // Preparation before admission: persist the batch selectors while the
    // task is still proposed (no execution claim exists to refuse the
    // write), then approve it to backlog.
    set_context(&runtime, &minted.id, &["file:src/checked.rs"]);
    task::update_task_as_human(
        &runtime,
        &minted.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
        "fixture operator".into(),
    )
    .unwrap();
    let prepared = classify_with(&runtime, &drain, 2);
    assert_eq!(
        prepared["loose_task_ids"],
        json!([editing, minted.id]),
        "{prepared:#}"
    );
}

fn set_tags(runtime: &Run, task: &str, tags: &[&str]) {
    task::update_task_as_human(
        runtime,
        task,
        TaskUpdateParams {
            tags: Some(tags.iter().map(ToString::to_string).collect()),
            ..Default::default()
        },
        "fixture operator".into(),
    )
    .unwrap();
}

/// The newest history entry `event` recorded on `task`, with its note.
fn last_event(runtime: &Run, task: &str, event: &str) -> (String, Value) {
    let entry = task::get_task_history(runtime.stored(), task)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| entry.event == event)
        .unwrap_or_else(|| panic!("{task} records no {event}"));
    let note = serde_json::from_str(entry.note.as_deref().unwrap_or("null")).unwrap();
    (entry.by, note)
}

/// [ORB-25084] An operator's `readiness-waived` tag waives a backlog task's
/// readiness gaps: the empty-context task no longer goes alone, an
/// unassessed one is no longer withheld, and both are admitted beside other
/// editing work. Only an operator adds it, history names who and what was
/// waived, a host-OS wait stays, and removing it restores the rule.
fn an_operator_waiver_admits_unprepared_work_like_ready_work() {
    let (_root, runtime, repo) = runtime();
    write_pilot(&repo, "other-machine", true);
    let empty_task = empty(&runtime, "restyle cards");
    let editing = seed(&runtime, Seed::default()).id;
    let unassessed = task::add_task(
        &runtime,
        orbit_core::app::task::TaskAddParams {
            title: "unsized".into(),
            description: "Fixture task: unsized".into(),
            acceptance_criteria: vec!["Fixture task is observable.".into()],
            plan: "Fixture plan.".into(),
            context_files: Vec::new(),
            complexity: orbit_types::task::TaskComplexity::Unassessed,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let other_os = if cfg!(target_os = "linux") {
        "os:macos"
    } else {
        "os:linux"
    };
    let elsewhere = seed(
        &runtime,
        Seed {
            title: "other host",
            tags: &[other_os],
            context_files: Some(&[]),
            ..Seed::default()
        },
    )
    .id;
    let drain = running_run(&runtime, "workspace_auto_pipeline", json!({}));

    // Unwaived: the empty-context task goes alone and the unsized one is
    // withheld.
    let wave = classify_with(&runtime, &drain, 4);
    assert_eq!(wave["loose_task_ids"], json!([empty_task]), "{wave:#}");
    let discovery = list_backlog_tasks(&runtime, json!({}));
    assert_eq!(
        super::excluded_entry(&discovery, &unassessed)["reason"],
        "unassessed_complexity",
        "{discovery:#}"
    );
    let shown = as_operator(&runtime, "orbit.task.show", json!({"id": empty_task}));
    assert_eq!(
        shown["readiness"]["waivable"],
        json!(["missing_context_files"]),
        "{shown:#}"
    );

    // Neither an agent nor a filing sets the waiver.
    let refused = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.update",
        json!({"id": empty_task, "model": "codex", "tags": ["readiness-waived"]}),
    )
    .unwrap_err();
    assert!(
        matches!(refused, orbit_common::OrbitError::CapabilityDenied(_)),
        "{refused}"
    );
    assert!(
        task::get_task(runtime.stored(), &empty_task)
            .unwrap()
            .tags
            .is_empty()
    );
    let filed = task::add_task(
        &runtime,
        orbit_core::app::task::TaskAddParams {
            title: "filed waived".into(),
            tags: vec!["readiness-waived".into()],
            ..Default::default()
        },
    );
    assert!(
        matches!(filed, Err(orbit_common::OrbitError::InvalidInput(_))),
        "{filed:?}"
    );

    // The operator's waiver: both are admitted with the editing task.
    for task in [&empty_task, &unassessed] {
        set_tags(&runtime, task, &["readiness-waived"]);
    }
    set_tags(&runtime, &elsewhere, &[other_os, "readiness-waived"]);
    let waived = classify_with(&runtime, &drain, 4);
    let mut loose: Vec<String> = serde_json::from_value(waived["loose_task_ids"].clone()).unwrap();
    loose.sort();
    let mut expected = vec![empty_task.clone(), editing.clone(), unassessed.clone()];
    expected.sort();
    assert_eq!(loose, expected, "{waived:#}");
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&runtime, &[], Some(4), 50, &[])
            .unwrap();
    for task in [&empty_task, &unassessed] {
        assert_eq!(readiness_task(&readiness, task)["eligible"], true);
    }
    let (by, note) = last_event(&runtime, &empty_task, "readiness_waived");
    assert_eq!(by, "fixture operator");
    assert_eq!(note["waived"], json!(["missing_context_files"]), "{note}");
    let (_, note) = last_event(&runtime, &unassessed, "readiness_waived");
    assert_eq!(
        note["waived"],
        json!(["missing_context_files", "unassessed_complexity"]),
        "{note}"
    );
    let shown = as_operator(&runtime, "orbit.task.show", json!({"id": empty_task}));
    assert_eq!(shown["readiness"]["gaps"][0]["waived"], true, "{shown:#}");
    assert_eq!(
        shown["readiness"]["gaps"][0]["waived_by"], "operator",
        "{shown:#}"
    );
    assert!(shown["readiness"].get("waivable").is_none(), "{shown:#}");

    // A host-capability exclusion is not a readiness gap.
    let discovery = list_backlog_tasks(&runtime, json!({}));
    assert_eq!(
        super::excluded_entry(&discovery, &elsewhere)["reason"],
        "host_os_mismatch",
        "{discovery:#}"
    );

    // Removed: the rule applies again.
    set_tags(&runtime, &empty_task, &[]);
    let restored = classify_with(&runtime, &drain, 4);
    assert_eq!(
        restored["loose_task_ids"],
        json!([empty_task]),
        "{restored:#}"
    );
    assert_eq!(
        deferred(&restored, &editing)["blocking_task_ids"],
        json!([empty_task]),
        "{restored:#}"
    );
    let (by, note) = last_event(&runtime, &empty_task, "readiness_waiver_removed");
    assert_eq!(by, "fixture operator");
    assert_eq!(note["restored"], json!(["missing_context_files"]), "{note}");

    write_pilot(&repo, "other-machine", false);
    let shown = as_operator(&runtime, "orbit.task.show", json!({"id": unassessed}));
    assert_eq!(shown["readiness"]["gaps"][0]["waived_by"], "operator");
    set_tags(&runtime, &unassessed, &[]);
    let shown = as_operator(&runtime, "orbit.task.show", json!({"id": unassessed}));
    assert_eq!(shown["readiness"]["gaps"][0]["waived_by"], "pilot_off");
    let (_, note) = last_event(&runtime, &unassessed, "readiness_waiver_removed");
    assert_eq!(note["restored"], json!([]), "{note}");
}

/// Disabled preparation lets an unsized task ship with or without selectors,
/// including through the named child list step. It records the waiver once,
/// and enabling the routine again makes an unlocked running leaf hold the tree.
fn disabling_the_pilot_waives_backlog_readiness() {
    let (_root, runtime, _) = configured_runtime(
        r#"
[workflow]
default_crew = "default-coders"
[crews.default-coders]
model = "code-model"
provider = "codex"
backend = "cli"
[crews.configured-coders]
model = "code-model"
provider = "codex"
backend = "cli"
"#,
        &["first.rs", "second.rs"],
    );
    let runtime =
        orbit_core::runtime::with_automation_machine_identity(runtime, Some(MACHINE.into()));
    let repo = &runtime.base().paths().repo_root;
    write_pilot(repo, MACHINE, false);
    let add = |title: &str, context_files: Vec<String>, crew: Option<String>| {
        task::add_task(
            &runtime,
            orbit_core::app::task::TaskAddParams {
                title: title.into(),
                description: "Fixture delivery.".into(),
                acceptance_criteria: vec!["Fixture is observable.".into()],
                plan: "Fixture plan.".into(),
                context_files,
                complexity: TaskComplexity::Unassessed,
                status: Some(TaskStatus::Backlog),
                crew,
                ..Default::default()
            },
        )
        .unwrap()
        .id
    };
    let bare = add("selector-free", vec![], None);
    let editing = add(
        "declared edit",
        vec!["file:first.rs".into()],
        Some("configured-coders".into()),
    );
    let drain = running_run(&runtime, "workspace_auto_pipeline", json!({}));

    let shown = as_operator(&runtime, "orbit.task.show", json!({"id": bare}));
    assert_eq!(shown["resolved_crew"], "default-coders", "{shown:#}");
    assert_eq!(
        as_operator(&runtime, "orbit.task.show", json!({"id": editing}))["resolved_crew"],
        "configured-coders",
    );
    let gaps = shown["readiness"]["gaps"].as_array().unwrap();
    assert_eq!(gaps.len(), 2, "{shown:#}");
    for gap in gaps {
        assert_eq!(gap["severity"], "advisory", "{gap}");
        assert_eq!(gap["waived"], true, "{gap}");
        assert_eq!(gap["waived_by"], "pilot_off", "{gap}");
    }
    assert_eq!(gaps[0]["code"], "missing_context_files");
    assert_eq!(gaps[1]["code"], "unassessed_complexity");
    let written = as_operator(
        &runtime,
        "orbit.task.update",
        json!({"id": bare, "context_files": []}),
    );
    assert_eq!(
        written["warnings"],
        json!([format!(
            "{} Fix: {}.",
            gaps[0]["message"].as_str().unwrap(),
            gaps[0]["fix"].as_str().unwrap()
        )]),
        "{written:#}"
    );

    // The drain's surfaces say so: the readiness read reports the pilot off and
    // the unprepared tasks it admits, and a multi-slot start prints one line.
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&runtime, &[], Some(2), 50, &[])
            .unwrap();
    assert_eq!(readiness["task_pilot"]["state"], "off", "{readiness:#}");
    assert_eq!(
        readiness["task_pilot"]["unprepared"],
        json!({"total": 2, "tasks": [
            {"task_id": bare, "gaps": ["missing_context_files", "unassessed_complexity"]},
            {"task_id": editing, "gaps": ["unassessed_complexity"]},
        ]}),
        "{readiness:#}"
    );
    let line = String::from(
        "Task pilot is off: backlog tasks with no context files run beside other work \
         without file locks.",
    );
    let drain_notices = || {
        orbit_core::app::run::submission_notices(
            &runtime,
            orbit_core::app::run::SubmissionKind::Drain,
        )
    };
    let off = TaskPilotState::Off;
    let mut notices = drain_notices();
    notices.note_task_pilot_off(off, 1);
    assert!(!notices.notes().contains(&line));
    notices.note_task_pilot_off(off, 2);
    assert!(notices.notes().contains(&line), "{notices:#?}");
    let mut pull = orbit_core::app::run::submission_notices(
        &runtime,
        orbit_core::app::run::SubmissionKind::PullDrain,
    );
    pull.note_task_pilot_off(off, 2);
    assert!(!pull.notes().contains(&line));

    let wave = classify_with(&runtime, &drain, 1);
    assert_eq!(wave["loose_task_ids"], json!([bare]), "{wave:#}");
    for slots in [2, 2] {
        let wave = classify_with(&runtime, &drain, slots);
        assert_eq!(wave["loose_task_ids"], json!([bare, editing]), "{wave:#}");
    }
    let discovery = list_backlog_tasks(&runtime, json!({"task_ids": [bare, editing]}));
    assert_eq!(
        admitted(&discovery),
        [bare.clone(), editing.clone()],
        "{discovery:#}"
    );
    let history = task::get_task_history(runtime.stored(), &bare).unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|entry| entry.event == "admitted_unprepared")
            .count(),
        1
    );
    let (_, note) = last_event(&runtime, &bare, "admitted_unprepared");
    assert_eq!(
        note,
        json!({
            "drain_run_id": drain,
            "waived": ["missing_context_files", "unassessed_complexity"],
        })
    );
    let (_, note) = last_event(&runtime, &editing, "admitted_unprepared");
    assert_eq!(note["waived"], json!(["unassessed_complexity"]));
    assert!(
        task::get_task(runtime.stored(), &bare)
            .unwrap()
            .tags
            .is_empty()
    );
    assert_eq!(reserve_locks(&runtime, &bare)["reserved_files"], json!([]));

    running_run(&runtime, "task_auto_pipeline", json!({"task_ids": [bare]}));
    let same_file = seed(&runtime, Seed::named("overlap").files(&["file:first.rs"])).id;
    let independent = seed(
        &runtime,
        Seed::named("independent").files(&["file:second.rs"]),
    )
    .id;
    let wave = classify_with(&runtime, &drain, 4);
    assert_eq!(
        wave["loose_task_ids"],
        json!([editing, independent]),
        "{wave:#}"
    );
    assert_eq!(
        deferred(&wave, &same_file)["blocking_task_ids"],
        json!([editing])
    );

    write_pilot(repo, MACHINE, true);
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&runtime, &[], Some(2), 50, &[])
            .unwrap();
    assert!(readiness.get("task_pilot").is_none(), "{readiness:#}");
    let mut notices = drain_notices();
    notices.note_task_pilot_off(TaskPilotState::Enabled, 2);
    assert!(!notices.notes().contains(&line.to_string()), "{notices:#?}");
    let wave = classify_with(&runtime, &drain, 4);
    assert_eq!(wave["loose_task_ids"], json!([]), "{wave:#}");
    assert_eq!(
        deferred(&wave, &independent)["blocking_task_ids"],
        json!([bare])
    );
}

/// A replica checkout's owner orders and prepares its work, so a follower's
/// readiness carries no task_pilot block even while no pilot is enabled on
/// this machine; the owner read over the same backlog keeps the off block.
fn a_replica_readiness_carries_no_task_pilot_block() {
    let (_root, runtime, _) = configured_runtime(
        r#"
[workflow]
default_crew = "default-coders"
[crews.default-coders]
model = "code-model"
provider = "codex"
backend = "cli"
"#,
        &["first.rs"],
    );
    let runtime =
        orbit_core::runtime::with_automation_machine_identity(runtime, Some(MACHINE.into()));
    write_pilot(&runtime.base().paths().repo_root, MACHINE, false);
    task::add_task(
        &runtime,
        orbit_core::app::task::TaskAddParams {
            title: "selector-free".into(),
            description: "Fixture delivery.".into(),
            acceptance_criteria: vec!["Fixture is observable.".into()],
            plan: "Fixture plan.".into(),
            context_files: vec![],
            complexity: TaskComplexity::Unassessed,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();

    let owner =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&runtime, &[], Some(2), 50, &[])
            .unwrap();
    assert_eq!(owner["task_pilot"]["state"], "off", "{owner:#}");

    let replica =
        orbit_core::runtime::with_coordination_write_owner(runtime, Some("owner-machine".into()));
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&replica, &[], Some(2), 50, &[])
            .unwrap();
    assert_eq!(readiness["replica"], json!(true), "{readiness:#}");
    assert!(readiness.get("task_pilot").is_none(), "{readiness:#}");
}

fn pilot_path(repo: &std::path::Path) -> std::path::PathBuf {
    repo.join(".orbit/routines/fixture-pilot.yaml")
}

/// Write `bytes` at the pilot path, replacing a previous definition.
fn write_pilot_bytes(repo: &std::path::Path, bytes: &[u8]) {
    let path = pilot_path(repo);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();
}

/// Hide the preparation catalog and return the path and failure fragments the
/// warning names for it.
///
/// Replaces the routines directory with a regular file on every platform, so
/// both origins fail closed deterministically: `resolve_definition_child`
/// rejects the non-directory before enumeration, and each `scan_origin`
/// reports `failed to list routines` for `.orbit/routines` and
/// `.orbit/routines/local`. Unlike mode 000, this fails the same way for
/// runners that can read through file permissions (e.g. root with DAC
/// override).
fn conceal_catalog(repo: &std::path::Path) -> (&'static str, &'static str) {
    let routines = repo.join(".orbit/routines");
    std::fs::remove_dir_all(&routines).unwrap();
    std::fs::write(&routines, b"not-a-directory").unwrap();
    (".orbit/routines", "failed to list routines")
}

/// Undo [`conceal_catalog`] so a later phase can write a definition again.
fn reveal_catalog(repo: &std::path::Path) {
    let routines = repo.join(".orbit/routines");
    if routines.is_file() {
        std::fs::remove_file(&routines).unwrap();
    }
}

/// A multi-slot wave while the catalog cannot prove the pilot is off.
///
/// `expected_path` names the failed path the warning must cite (the
/// definition file for a definition failure, the routines directory for a
/// non-directory) and `failure` names its failure class.
fn assert_catalog_keeps_guards(
    runtime: &Run,
    drain: &str,
    bare: &str,
    editing: &str,
    unassessed: &str,
    expected_path: &str,
    failure: &str,
) {
    let wave = classify_with(runtime, drain, 4);
    assert_eq!(wave["loose_task_ids"], json!([bare]), "{wave:#}");
    let entry = deferred(&wave, editing);
    assert_eq!(entry["reason"], "conflict_deferred", "{entry}");
    assert_eq!(entry["blocking_task_ids"], json!([bare]), "{entry}");
    assert_eq!(entry["conflicts"][0]["provenance"], "same_wave", "{entry}");
    let discovery = list_backlog_tasks(runtime, json!({}));
    assert_eq!(
        super::excluded_entry(&discovery, unassessed)["reason"],
        "unassessed_complexity",
        "{discovery:#}"
    );
    assert!(
        !admitted(&discovery).iter().any(|id| id == unassessed),
        "{discovery:#}"
    );

    let bare_shown = as_operator(runtime, "orbit.task.show", json!({"id": bare}));
    let gap = &bare_shown["readiness"]["gaps"][0];
    assert_eq!(gap["code"], "missing_context_files", "{gap}");
    assert!(gap.get("waived").is_none(), "{gap}");
    let unassessed_shown = as_operator(runtime, "orbit.task.show", json!({"id": unassessed}));
    let gap = &unassessed_shown["readiness"]["gaps"][0];
    assert_eq!(gap["code"], "unassessed_complexity", "{gap}");
    assert_eq!(gap["severity"], "blocking", "{gap}");
    assert!(gap.get("waived_by").is_none(), "{gap}");

    let pass = as_operator(runtime, "orbit.workflow.run.show", json!({"id": drain}));
    let warning = pass["drain_last_pass"]["task_pilot_warning"]
        .as_str()
        .unwrap_or_else(|| panic!("admission reports no configuration problem: {pass:#}"));
    assert!(
        warning.contains("does not treat the task pilot as off"),
        "{warning}"
    );
    assert!(warning.contains(expected_path), "{warning}");
    assert!(warning.contains(failure), "{warning}");
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(runtime, &[], Some(4), 50, &[])
            .unwrap();
    assert!(readiness.get("task_pilot").is_none(), "{readiness:#}");
    assert_eq!(
        readiness["capacity"]["task_pilot_warning"],
        json!(warning),
        "{readiness:#}"
    );
    let history = task::get_task_history(runtime.stored(), bare).unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|entry| entry.event == "admitted_unprepared")
            .count(),
        0,
        "{history:#?}"
    );
}

/// An invalid or unreadable preparation definition is not a disabled pilot.
/// A multi-slot drain keeps the footprint and complexity guards and reports
/// the configuration problem. A valid `enabled: false` definition still
/// waives both.
fn a_bad_preparation_catalog_keeps_the_readiness_guards() {
    let (_root, runtime, _) = configured_runtime(
        r#"
[workflow]
default_crew = "default-coders"
[crews.default-coders]
model = "code-model"
provider = "codex"
backend = "cli"
"#,
        &["first.rs", "second.rs"],
    );
    let runtime =
        orbit_core::runtime::with_automation_machine_identity(runtime, Some(MACHINE.into()));
    let repo = runtime.base().paths().repo_root.clone();
    let add = |title: &str, context_files: Vec<String>, complexity: TaskComplexity| {
        task::add_task(
            &runtime,
            orbit_core::app::task::TaskAddParams {
                title: title.into(),
                description: "Fixture delivery.".into(),
                acceptance_criteria: vec!["Fixture is observable.".into()],
                plan: "Fixture plan.".into(),
                context_files,
                complexity,
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    };
    let bare = add("selector-free", vec![], TaskComplexity::Medium);
    let editing = add(
        "declared edit",
        vec!["file:first.rs".into()],
        TaskComplexity::Medium,
    );
    let unassessed = add(
        "unsized edit",
        vec!["file:second.rs".into()],
        TaskComplexity::Unassessed,
    );
    let drain = running_run(&runtime, "workspace_auto_pipeline", json!({}));

    write_pilot_bytes(&repo, b"schemaVersion: [\n");
    assert_catalog_keeps_guards(
        &runtime,
        &drain,
        &bare,
        &editing,
        &unassessed,
        "fixture-pilot.yaml",
        "parse failed",
    );

    let (expected_path, failure) = conceal_catalog(&repo);
    assert_catalog_keeps_guards(
        &runtime,
        &drain,
        &bare,
        &editing,
        &unassessed,
        expected_path,
        failure,
    );

    reveal_catalog(&repo);
    write_pilot(&repo, MACHINE, false);
    let wave = classify_with(&runtime, &drain, 4);
    let mut loose: Vec<String> = serde_json::from_value(wave["loose_task_ids"].clone()).unwrap();
    loose.sort();
    let mut expected = vec![bare.clone(), editing.clone(), unassessed.clone()];
    expected.sort();
    assert_eq!(loose, expected, "{wave:#}");
    let shown = as_operator(&runtime, "orbit.task.show", json!({"id": bare}));
    assert_eq!(
        shown["readiness"]["gaps"][0]["waived_by"], "pilot_off",
        "{shown:#}"
    );
    let shown = as_operator(&runtime, "orbit.task.show", json!({"id": unassessed}));
    assert_eq!(
        shown["readiness"]["gaps"][0]["waived_by"], "pilot_off",
        "{shown:#}"
    );
    assert_eq!(shown["readiness"]["gaps"][0]["severity"], "advisory");
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&runtime, &[], Some(4), 50, &[])
            .unwrap();
    assert_eq!(readiness["task_pilot"]["state"], "off", "{readiness:#}");
    let pass = as_operator(&runtime, "orbit.workflow.run.show", json!({"id": drain}));
    let warning = pass["drain_last_pass"]["task_pilot_warning"]
        .as_str()
        .unwrap_or("");
    assert!(
        !warning.contains("does not treat the task pilot as off"),
        "{warning}"
    );
    let history = task::get_task_history(runtime.stored(), &bare).unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|entry| entry.event == "admitted_unprepared")
            .count(),
        1,
        "{history:#?}"
    );
}

/// Nine invalid preparation definitions keep the readiness guards and keep the
/// drain warning bounded: the warning names the first eight problems in path
/// order and counts the ninth as `and 1 more`, on the admission pass and on
/// the readiness copy of it.
fn a_catalog_with_nine_bad_definitions_names_eight_and_counts_the_rest() {
    let (_root, runtime, _) = configured_runtime(
        r#"
[workflow]
default_crew = "default-coders"
[crews.default-coders]
model = "code-model"
provider = "codex"
backend = "cli"
"#,
        &["first.rs", "second.rs"],
    );
    let runtime =
        orbit_core::runtime::with_automation_machine_identity(runtime, Some(MACHINE.into()));
    let repo = runtime.base().paths().repo_root.clone();
    let routines = repo.join(".orbit/routines");
    std::fs::create_dir_all(&routines).unwrap();
    for index in 1..=9 {
        std::fs::write(
            routines.join(format!("bad-{index:02}.yaml")),
            b"schemaVersion: [\n",
        )
        .unwrap();
    }
    let bare = empty(&runtime, "selector-free");
    let drain = running_run(&runtime, "workspace_auto_pipeline", json!({}));

    let wave = classify_with(&runtime, &drain, 4);
    assert_eq!(wave["loose_task_ids"], json!([bare]), "{wave:#}");

    let pass = as_operator(&runtime, "orbit.workflow.run.show", json!({"id": drain}));
    let warning = pass["drain_last_pass"]["task_pilot_warning"]
        .as_str()
        .unwrap_or_else(|| panic!("admission reports no configuration problem: {pass:#}"));
    assert!(
        warning.contains("does not treat the task pilot as off"),
        "{warning}"
    );
    for index in 1..=8 {
        assert!(
            warning.contains(&format!("bad-{index:02}.yaml")),
            "{warning}"
        );
    }
    assert!(warning.contains("and 1 more"), "{warning}");
    assert!(!warning.contains("bad-09.yaml"), "{warning}");
    assert_eq!(
        warning.matches(".yaml").count(),
        8,
        "the warning stays bounded at eight named definitions: {warning}"
    );
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&runtime, &[], Some(4), 50, &[])
            .unwrap();
    assert_eq!(
        readiness["capacity"]["task_pilot_warning"],
        json!(warning),
        "{readiness:#}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_multi_slot_drain_waits_for_the_pilot_to_prepare_empty_context_work_scenarios,
    a_multi_slot_drain_waits_for_the_pilot_to_prepare_empty_context_work,
    an_enabled_pilot_owned_elsewhere_keeps_the_whole_tree_rule,
    disabling_the_pilot_waives_backlog_readiness,
    a_replica_readiness_carries_no_task_pilot_block,
    a_bad_preparation_catalog_keeps_the_readiness_guards,
    a_catalog_with_nine_bad_definitions_names_eight_and_counts_the_rest,
    comment_hygiene_is_prepared_before_admission,
    an_operator_waiver_admits_unprepared_work_like_ready_work
);
