use orbit_common::OrbitError;

use super::task::{enter_isolated_child, test_runtime};
use crate::adapter::tool_execution::run_tool;
use crate::app::run::set_grant_classification_override;
use crate::app::task;
use crate::app::task::records::FAIL_NEXT_UPDATE;
use crate::app::task::{TaskAddParams, TaskUpdateParams};

/// Fault injection: the crew provenance write after the insert fails once.
/// The insert has committed, so every create must report that task,
/// and no retry may insert a second one.
#[test]
fn creation_provenance_failure_keeps_one_task() {
    if !enter_isolated_child(module_path!(), "creation_provenance_failure_keeps_one_task") {
        return;
    }
    let (_root, runtime) = test_runtime();
    let crew_history = |id: &str| {
        task::get_task_history(runtime.stored(), id)
            .expect("creation history")
            .iter()
            .filter(|entry| entry.event == "crew_assigned")
            .count()
    };
    let fail_next_update = || FAIL_NEXT_UPDATE.with(|fail| fail.set(true));

    for (key, digest) in [
        (None, None),
        (Some("automation-mint"), None),
        (Some("desktop-create"), Some("payload")),
    ] {
        let params = TaskAddParams {
            title: format!("Provenance failure for {key:?}"),
            system_created: true,
            ..Default::default()
        };
        let before = task::list_tasks(runtime.stored()).expect("tasks").len();
        fail_next_update();
        let id = match task::add_task_with_options(
            &runtime,
            params.clone(),
            task::TaskAddOptions {
                action_key: key,
                request_digest: digest,
                ..Default::default()
            },
        ) {
            Ok((task, _)) => task.id,
            Err(OrbitError::DesktopWriteAccepted { task_id, .. }) if digest.is_some() => task_id,
            Err(error) => panic!("{key:?}: the committed create must be reported: {error}"),
        };
        let task = task::get_task(runtime.stored(), &id).expect("the reported task exists");
        assert!(task.crew.is_some(), "{key:?}: the create drew a crew");
        assert_eq!(
            crew_history(&id),
            0,
            "{key:?}: the injected fault hit provenance"
        );
        assert_eq!(
            task::list_tasks(runtime.stored()).expect("tasks").len(),
            before + 1,
            "{key:?}: the failed provenance write leaves exactly one task"
        );

        if key.is_some() {
            let retry = task::add_task_with_options(
                &runtime,
                params,
                task::TaskAddOptions {
                    action_key: key,
                    request_digest: digest,
                    ..Default::default()
                },
            )
            .map(|(task, _)| task)
            .expect("keyed retry replays");
            assert_eq!(retry.id, id, "{key:?}: the retry returns the original task");
            assert_eq!(
                task::list_tasks(runtime.stored()).expect("tasks").len(),
                before + 1
            );
        }
    }
}

// --- ORB-00251: context_files omission / over-inclusion warning helper tests ---

/// Fault injection: the mint's reply is lost, then an operator changes the
/// crew before another retry. The internal keyed admission seam is not
/// exposed by ordinary task-add transports.
#[test]
fn keyed_creation_lost_reply_replays_without_history_changes() {
    if !enter_isolated_child(
        module_path!(),
        "keyed_creation_lost_reply_replays_without_history_changes",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    for (key, digest) in [
        ("automation-mint", None),
        ("desktop-create", Some("payload")),
    ] {
        let params = TaskAddParams {
            title: "Retry a keyed creation".to_string(),
            system_created: true,
            ..Default::default()
        };
        let create = || {
            task::add_task_with_options(
                &runtime,
                params.clone(),
                task::TaskAddOptions {
                    action_key: Some(key),
                    request_digest: digest,
                    ..Default::default()
                },
            )
            .map(|(task, _)| task)
            .expect("keyed creation succeeds")
        };
        let task = create();
        let history = task::get_task_history(runtime.stored(), &task.id).expect("creation history");
        assert_eq!(
            history
                .iter()
                .filter(|entry| entry.event == "crew_assigned")
                .count(),
            1,
            "ORB-14352: creation records crew provenance once"
        );
        let replay = create();
        assert_eq!(replay, task, "replay preserves the task and its revision");
        assert_eq!(
            task::get_task_history(runtime.stored(), &task.id).expect("replayed history"),
            history,
            "ORB-14352: a lost-reply retry appends no history"
        );

        let reassigned = task::update_task(
            &runtime,
            &task.id,
            TaskUpdateParams {
                crew: Some(Some("orchestration".to_string())),
                ..Default::default()
            },
        )
        .expect("operator reassigns crew");
        let history = task::get_task_history(runtime.stored(), &task.id).expect("operator history");
        assert_eq!(
            create(),
            reassigned,
            "replay retains the operator's crew and revision"
        );
        assert_eq!(
            task::get_task_history(runtime.stored(), &task.id).expect("final history"),
            history,
            "replay must not append stale creation provenance"
        );
    }
    assert_eq!(task::list_tasks(runtime.stored()).expect("tasks").len(), 2);
}

fn seed_implement_activity(runtime: &crate::runtime::Run) -> std::path::PathBuf {
    let dir = runtime.base().global_root().join("resources/activities");
    std::fs::create_dir_all(&dir).expect("activity dir");
    let dest = dir.join("agent_implement.yaml");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/activities/agent_implement.yaml"),
        &dest,
    )
    .expect("seed agent_implement");
    dest
}

fn assert_unliftable_refusal(message: &str, tool: &str) {
    assert!(message.contains(tool), "{message}");
    assert!(message.contains("agent_implement"), "{message}");
    assert!(message.contains("disallow list"), "{message}");
    assert!(
        message.contains("operator") && message.contains("separate operator-owned task"),
        "{message}"
    );
}

/// An allowed tool is a requirement the implementing activity can call.
#[test]
fn filing_accepts_an_allowed_required_tool() {
    if !enter_isolated_child(module_path!(), "filing_accepts_an_allowed_required_tool") {
        return;
    }
    let (_root, runtime) = test_runtime();
    seed_implement_activity(&runtime);
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Allowed requirement".into(),
            required_tools: vec!["orbit.task.show".into()],
            ..Default::default()
        },
    )
    .expect("an allowed tool is a valid requirement");
    assert_eq!(task.required_tools, ["orbit.task.show"]);
}

/// A disallowed mutating tool cannot be required: no grant would run it live.
#[test]
fn filing_refuses_an_unliftable_disallowed_required_tool() {
    if !enter_isolated_child(
        module_path!(),
        "filing_refuses_an_unliftable_disallowed_required_tool",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    seed_implement_activity(&runtime);
    let error = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Disallowed mutating requirement".into(),
            required_tools: vec!["orbit.auto_task:update".into()],
            ..Default::default()
        },
    )
    .expect_err("a disallowed mutating tool is refused at filing");
    let message = error.to_string();
    assert_unliftable_refusal(&message, "orbit.auto_task:update");
    assert!(message.contains("mutating"), "{message}");
    assert!(
        task::list_tasks(runtime.stored())
            .expect("tasks")
            .is_empty(),
        "a refused requirement is not stored"
    );
}

/// An exact denial of a read/repeat-safe tool can be required, and granted.
#[test]
fn filing_accepts_a_disallowed_read_only_tool_a_grant_can_lift() {
    if !enter_isolated_child(
        module_path!(),
        "filing_accepts_a_disallowed_read_only_tool_a_grant_can_lift",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let activity = seed_implement_activity(&runtime);
    let text = std::fs::read_to_string(&activity).expect("read activity");
    let needle = "  tool_disallow_list:\n";
    assert!(
        text.contains(needle),
        "shipped agent_implement must declare a disallow list"
    );
    std::fs::write(
        &activity,
        text.replacen(needle, "  tool_disallow_list:\n    - orbit.task.show\n", 1),
    )
    .expect("deny orbit.task.show");

    let refused = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Denied until classified read-only".into(),
            required_tools: vec!["orbit.task.show".into()],
            ..Default::default()
        },
    )
    .expect_err("the default classification of an unclassified tool is mutating");
    assert_unliftable_refusal(&refused.to_string(), "orbit.task.show");

    let _classification = set_grant_classification_override(
        "orbit.task.show",
        orbit_common::governance::authorization::ToolGrantClassification {
            grantability: orbit_common::governance::authorization::ToolGrantability::Grantable,
            effect: orbit_common::governance::authorization::GrantedToolEffect::ReadRepeatSafe,
        },
    );
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Liftable read-only requirement".into(),
            required_tools: vec!["orbit.task.show".into()],
            granted_tools: vec!["orbit.task.show".into()],
            ..Default::default()
        },
    )
    .expect("a grant can lift an exact read/repeat-safe denial");
    assert_eq!(task.required_tools, ["orbit.task.show"]);
    assert_eq!(task.granted_tools, ["orbit.task.show"]);
}

/// A malformed global activity file must not block filing a task with no
/// `required_tools`, while a task naming a requirement still fails closed
/// with the catalog error and stores nothing. [ORB-23413]
#[test]
fn filing_without_required_tools_survives_a_malformed_global_activity() {
    if !enter_isolated_child(
        module_path!(),
        "filing_without_required_tools_survives_a_malformed_global_activity",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    seed_implement_activity(&runtime);
    let broken = runtime
        .base()
        .global_root()
        .join("resources/activities/malformed-activity.yaml");
    std::fs::write(&broken, "{{{\n  not: [valid, yaml\n").expect("write malformed activity");

    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "No requirements to check".into(),
            ..Default::default()
        },
    )
    .expect("an unreadable catalog must not block filing without required_tools");
    assert!(
        task.required_tools.is_empty(),
        "the filed task carries no requirements"
    );

    let before = task::list_tasks(runtime.stored()).expect("tasks").len();
    let error = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Requirement still needs the catalog".into(),
            required_tools: vec!["orbit.task.show".into()],
            ..Default::default()
        },
    )
    .expect_err("a requirement cannot be checked while the catalog fails to load");
    let message = error.to_string();
    assert!(
        message.contains("malformed-activity.yaml"),
        "the catalog error names the file: {message}"
    );
    assert_eq!(
        task::list_tasks(runtime.stored()).expect("tasks").len(),
        before,
        "a refused requirement is not stored"
    );
}

#[test]
fn parent_warning_distinguishes_missing_from_unreadable() {
    if !enter_isolated_child(
        module_path!(),
        "parent_warning_distinguishes_missing_from_unreadable",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let parent = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Parent".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let add_child = |parent_id: &str| {
        task::add_task_screened(
            &runtime,
            TaskAddParams {
                parent_id: Some(parent_id.into()),
                title: "Child".into(),
                ..Default::default()
            },
            &task::TaskWriteScreen::unbound(true),
            None,
            None,
        )
        .expect("child creation")
        .warnings
    };
    let missing = add_child("ZZZZZ-99999");
    assert!(
        missing
            .iter()
            .any(|warning| warning.contains("was not found")),
        "{missing:?}"
    );
    let path = runtime
        .base()
        .global_root()
        .join("tasks/workspaces")
        .join(runtime.base().workspace_id().unwrap())
        .join(parent.id.as_str())
        .join("task.yaml");
    std::fs::write(path, ": [invalid parent envelope").unwrap();
    let error = task::get_task(runtime.stored(), &parent.id)
        .unwrap_err()
        .to_string();
    let unreadable = add_child(&parent.id);
    assert!(
        unreadable
            .iter()
            .any(|warning| warning.contains("could not be read") && warning.contains(&error)),
        "{unreadable:?}"
    );
    assert!(
        !unreadable
            .iter()
            .any(|warning| warning.contains("was not found")),
        "{unreadable:?}"
    );
}

#[test]
fn canonical_complexity_names_are_case_insensitive() {
    if !enter_isolated_child(
        module_path!(),
        "canonical_complexity_names_are_case_insensitive",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    for (raw, expected) in [
        (" LOW ", "low"),
        ("Medium", "medium"),
        ("HARD", "hard"),
        ("XHard", "xhard"),
        ("EaSy", "low"),
    ] {
        let result = run_tool(
            &runtime,
            "orbit.task.add",
            serde_json::json!({
                "title": format!("Complexity {raw}"),
                "description": "Assess the work",
                "complexity": raw,
                "acceptance_criteria": ["Done"],
                "workspace": runtime.base().paths().repo_root.to_string_lossy(),
                "model": "codex"
            }),
        )
        .unwrap();
        assert_eq!(result["complexity"], expected, "{result}");
    }
}
