//! Grants must be usable by an agent before either task write persists them.

use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_engine::Recovery;
use orbit_types::tool::StoredTool;

fn granted_tool_writes_reject_unusable_tools_atomically() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        runtime.run(),
        TaskAddParams {
            title: "Grant update target".into(),
            ..Default::default()
        },
    )
    .unwrap();

    let mut failures = Vec::new();
    for tool in [
        "orbit.command.exec",
        "orbit.pipeline.invoke",
        "orbit.run:resume",
        "orbit.workflow:ship",
        "orbit.task.locks.release",
    ] {
        let before = task::get_task(runtime.stored(), &task.id).unwrap();
        let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
        let tasks_before = task::list_tasks(runtime.stored()).unwrap();
        let add = task::add_task(
            runtime.run(),
            TaskAddParams {
                title: "Unusable grant".into(),
                granted_tools: vec![tool.into()],
                ..Default::default()
            },
        );
        assert_eq!(
            task::list_tasks(runtime.stored()).unwrap(),
            tasks_before,
            "refused add persisted a task: {tool}"
        );
        let update = task::update_task_with_identity(
            runtime.run(),
            &task.id,
            TaskUpdateParams {
                granted_tools: Some(vec![tool.into()]),
                ..Default::default()
            },
            None,
            None,
        );
        for (write, error) in [("add", add.err()), ("update", update.err())] {
            match error {
                Some(error) => {
                    let message = error.to_string();
                    assert!(message.contains("governed"), "{write}: {message}");
                    assert!(message.contains(tool), "{write}: {message}");
                    assert!(message.contains("agent"), "{write}: {message}");
                }
                None => failures.push(format!("{write} accepted operator-only {tool}")),
            }
        }
        if failures.is_empty() {
            assert_eq!(task::get_task(runtime.stored(), &task.id).unwrap(), before);
            assert_eq!(
                task::get_task_history(runtime.stored(), &task.id).unwrap(),
                history
            );
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));

    let usable = "orbit.auto_task:update";
    let granted = task::add_task(
        runtime.run(),
        TaskAddParams {
            title: "Usable grant".into(),
            granted_tools: vec![usable.into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        task::get_task(runtime.stored(), &granted.id)
            .unwrap()
            .granted_tools,
        [usable]
    );
    task::update_task_with_identity(
        runtime.run(),
        &task.id,
        TaskUpdateParams {
            granted_tools: Some(vec![usable.into()]),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .unwrap()
            .granted_tools,
        [usable]
    );

    runtime
        .stores()
        .host_store()
        .write(|tx| {
            tx.tool().put(&StoredTool {
                // A family action is disabled with its family.
                name: "orbit.auto_task".into(),
                path: String::new(),
                description: String::new(),
                enabled: false,
                builtin: true,
                parameters: Vec::new(),
            })
        })
        .unwrap();
    // A disabled tool the implementer may still require stays a warning.
    // `usable` is on the implementing activity's disallow list and is
    // classified mutating, so requiring it is a filing error once that
    // catalog is present; this fixture has no catalog, and the warning is
    // checked on a tool the activity allows.
    let warning_only = "orbit.task.show";
    runtime
        .stores()
        .host_store()
        .write(|tx| {
            tx.tool().put(&StoredTool {
                name: warning_only.into(),
                path: String::new(),
                description: String::new(),
                enabled: false,
                builtin: true,
                parameters: Vec::new(),
            })
        })
        .unwrap();
    assert_eq!(
        task::validate_required_tools(runtime.run(), &[warning_only.into()])
            .unwrap()
            .len(),
        1
    );
    for (tool, reason) in [
        (usable, "inactive"),
        ("orbit.auto_task.*", "wildcard"),
        ("orbit_auto_task_update", "canonical"),
        ("Orbit.auto_task:update", "canonical"),
        (" orbit.auto_task:update", "canonical"),
        ("orbit.auto_task.update", "not a tool"),
        ("orbit.auto_task:remove", "unknown tool family action"),
        ("orbit.missing.tool", "unknown"),
        ("orbit.friction.show", "agent-facing"),
    ] {
        let before = task::get_task(runtime.stored(), &task.id).unwrap();
        let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
        let add_error = task::add_task(
            runtime.run(),
            TaskAddParams {
                title: "Invalid grant".into(),
                granted_tools: vec![tool.into()],
                ..Default::default()
            },
        )
        .expect_err("creation must refuse an unavailable grant");
        let update_error = task::update_task_with_identity(
            runtime.run(),
            &task.id,
            TaskUpdateParams {
                granted_tools: Some(vec![tool.into()]),
                ..Default::default()
            },
            None,
            None,
        )
        .expect_err("replacement, including an unchanged disabled grant, must be refused");
        for error in [add_error, update_error] {
            let message = error.to_string();
            assert!(message.contains(reason), "{tool}: {message}");
            assert!(message.contains(tool), "{tool}: {message}");
        }
        assert_eq!(task::get_task(runtime.stored(), &task.id).unwrap(), before);
        assert_eq!(
            task::get_task_history(runtime.stored(), &task.id).unwrap(),
            history
        );
    }
    task::update_task_with_identity(
        runtime.run(),
        &task.id,
        TaskUpdateParams {
            granted_tools: Some(Vec::new()),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("an unusable grant can still be revoked before dispatch");
}

fn wildcard_covered_grant_refuses_admission_case() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        runtime.run(),
        TaskAddParams {
            title: "Wildcard-covered grant".into(),
            granted_tools: vec!["orbit.auto_task:update".into()],
            ..Default::default()
        },
    )
    .unwrap();

    let error = orbit_core::test_support::EngineHost::new(runtime.run())
        .resolve_activity_tool_denials(
            None,
            std::slice::from_ref(&task.id),
            "agent_implement",
            &["orbit.auto_task.*".into()],
        )
        .expect_err("a grant cannot lift a wildcard denial");
    let message = error.to_string();
    assert!(message.contains("orbit.auto_task:update"), "{message}");
    assert!(message.contains("exact disallow entry"), "{message}");
    assert!(message.contains("orbit.auto_task.*"), "{message}");
}

crate::scenario_table!(
    granted_tool_write_scenarios,
    granted_tool_writes_reject_unusable_tools_atomically
);

crate::scenario_table!(
    a_grant_still_covered_by_a_wildcard_denial_refuses_admission,
    wildcard_covered_grant_refuses_admission_case
);
