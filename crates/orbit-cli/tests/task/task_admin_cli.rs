#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use isolated_cli_fixture::Fixture;
use serde_json::{Value, json};
use std::fs;

use crate::isolated_cli_fixture;

#[test]
fn task_update_with_resident_mandate_activates_and_warns() {
    let fixture = Fixture::new();
    let config = fixture.root.join("config.toml");
    let mut settings = fs::read_to_string(&config).unwrap();
    settings.push_str("\n[crews.mandate-fixture]\nprovider = \"codex\"\nmodel = \"gpt-6-sol\"\n");
    fs::write(config, settings).unwrap();
    let routine = fixture.repo.join(".orbit/routines/resident_cycle.yaml");
    fs::create_dir_all(routine.parent().unwrap()).unwrap();
    fs::write(
        routine,
        "schemaVersion: 1\nname: artifact-cycle\nenabled: false\ntrigger:\n  cron: '0 * * * *'\ntarget: job:resident_cycle_pipeline\n",
    )
    .unwrap();
    let mandate = json!({
        "schema": "resident.mandate/v1",
        "goal": "Keep the release branch green",
        "exit_criteria": ["All release checks pass"],
        "workspaces": ["audit-qa"],
        "crew": "mandate-fixture",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    let attachment = format!("resident/mandate.json={mandate}");

    for status in ["proposed", "backlog"] {
        let task = fixture.json(&[
            "task",
            "add",
            "--title",
            "Release resident",
            "--status",
            status,
            "--complexity",
            "low",
            "--tag",
            "resident",
            "--crew",
            "sol",
            "--json",
        ]);
        let id = task["id"].as_str().unwrap();
        assert_eq!(task["status"], status, "{task}");
        assert_eq!(task["crew"], "sol", "{task}");
        let updated = fixture.json(&["task", "update", id, "--artifact", &attachment, "--json"]);
        assert_eq!(updated["crew"], "mandate-fixture", "{updated}");
        assert_eq!(updated["status"], "in-progress", "{updated}");
        let resident = fixture.json(&["resident", "show", id, "--json"]);
        assert_eq!(resident["status"], "in_progress", "{resident}");
        assert_eq!(resident["cycle_routine_disabled"], true, "{resident}");
        assert_eq!(resident["would_wake"]["count"], 0, "{resident}");
        assert_eq!(resident["would_wake"]["recent"], json!([]), "{resident}");
        let routine_name = resident["cycle_routine_name"].as_str().unwrap();
        let warnings = updated["warnings"].as_array().unwrap();
        assert!(
            warnings.iter().any(|warning| {
                warning
                    .as_str()
                    .is_some_and(|text| text.contains(&format!("`{routine_name}` is disabled")))
            }),
            "{updated}"
        );
        assert!(updated.get("cycle_routine_disabled").is_none(), "{updated}");
        assert!(updated.get("cycle_routine_name").is_none(), "{updated}");
        assert!(updated.get("warning").is_none(), "{updated}");
    }
}

fn mandate_fixture() -> (Fixture, String) {
    let fixture = Fixture::new();
    let config = fixture.root.join("config.toml");
    let mut settings = fs::read_to_string(&config).unwrap();
    settings.push_str("\n[crews.mandate-fixture]\nprovider = \"codex\"\nmodel = \"gpt-6-sol\"\n");
    fs::write(config, settings).unwrap();
    let mandate = json!({
        "schema": "resident.mandate/v1",
        "goal": "Keep the release branch green",
        "exit_criteria": ["All release checks pass"],
        "workspaces": ["audit-qa"],
        "crew": "mandate-fixture",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    (fixture, mandate.to_string())
}

fn add_plain_task(fixture: &Fixture, status: &str, tag: &str) -> String {
    let task = fixture.json(&[
        "task",
        "add",
        "--title",
        "Release resident",
        "--status",
        status,
        "--complexity",
        "low",
        "--tag",
        tag,
        "--crew",
        "sol",
        "--json",
    ]);
    task["id"].as_str().unwrap().to_string()
}

#[test]
fn task_update_adding_resident_tag_with_mandate_syncs_crew_and_activates() {
    let (fixture, mandate) = mandate_fixture();
    let attachment = format!("resident/mandate.json={mandate}");
    for status in ["proposed", "backlog"] {
        let id = add_plain_task(&fixture, status, "ordinary");
        let updated = fixture.json(&[
            "task",
            "update",
            &id,
            "--tag",
            "resident",
            "--artifact",
            &attachment,
            "--json",
        ]);
        assert_eq!(updated["crew"], "mandate-fixture", "{updated}");
        assert_eq!(updated["status"], "in-progress", "{updated}");
    }
}

#[test]
fn task_update_removing_resident_tag_with_mandate_keeps_crew() {
    let (fixture, mandate) = mandate_fixture();
    let attachment = format!("resident/mandate.json={mandate}");
    let id = add_plain_task(&fixture, "backlog", "resident");
    let updated = fixture.json(&[
        "task",
        "update",
        &id,
        "--tag",
        "ordinary",
        "--artifact",
        &attachment,
        "--json",
    ]);
    assert_eq!(updated["crew"], "sol", "{updated}");
    assert_ne!(updated["status"], "in-progress", "{updated}");
}

#[test]
fn task_update_with_non_canonical_mandate_path_syncs_crew_and_activates() {
    let (fixture, mandate) = mandate_fixture();
    for path in ["./resident/mandate.json", "resident//mandate.json"] {
        let id = add_plain_task(&fixture, "backlog", "resident");
        let attachment = format!("{path}={mandate}");
        let updated = fixture.json(&["task", "update", &id, "--artifact", &attachment, "--json"]);
        assert_eq!(updated["crew"], "mandate-fixture", "{path}: {updated}");
        assert_eq!(updated["status"], "in-progress", "{path}: {updated}");
    }
}

#[test]
fn task_update_with_canonical_mandate_aliases_syncs_crew_to_stored_artifact() {
    let fixture = Fixture::new();
    let config = fixture.root.join("config.toml");
    let mut settings = fs::read_to_string(&config).unwrap();
    settings.push_str(
        "\n[crews.mandate-first]\nprovider = \"codex\"\nmodel = \"gpt-6-sol\"\n\
         \n[crews.mandate-second]\nprovider = \"codex\"\nmodel = \"gpt-6-sol\"\n",
    );
    fs::write(config, settings).unwrap();
    let first_mandate = json!({
        "schema": "resident.mandate/v1",
        "goal": "Use the first mandate",
        "exit_criteria": ["All release checks pass"],
        "workspaces": ["audit-qa"],
        "crew": "mandate-first",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    })
    .to_string();
    let second_mandate = json!({
        "schema": "resident.mandate/v1",
        "goal": "Use the stored second mandate",
        "exit_criteria": ["All release checks pass"],
        "workspaces": ["audit-qa"],
        "crew": "mandate-second",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    })
    .to_string();
    let id = add_plain_task(&fixture, "backlog", "resident");

    let updated = fixture.json(&[
        "task",
        "update",
        &id,
        "--artifact",
        &format!("./resident/mandate.json={first_mandate}"),
        "--artifact",
        &format!("resident/mandate.json={second_mandate}"),
        "--json",
    ]);
    assert_eq!(updated["crew"], "mandate-second", "{updated}");

    let stored_task = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(stored_task["crew"], "mandate-second", "{stored_task}");
    let stored_mandate = fixture
        .command(&["task", "artifact", "get", &id, "resident/mandate.json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stored_mandate = String::from_utf8(stored_mandate).unwrap();
    assert!(
        stored_mandate.contains("Use the stored second mandate"),
        "{stored_mandate}"
    );
    assert!(
        !stored_mandate.contains("Use the first mandate"),
        "{stored_mandate}"
    );
}

#[test]
fn task_artifact_put_with_non_canonical_mandate_path_matches_control_and_refuses_traversal() {
    let (fixture, mandate) = mandate_fixture();
    let routine = fixture.repo.join(".orbit/routines/resident_cycle.yaml");
    fs::create_dir_all(routine.parent().unwrap()).unwrap();
    fs::write(
        routine,
        "schemaVersion: 1\nname: artifact-cycle\nenabled: false\ntrigger:\n  cron: '0 * * * *'\ntarget: job:resident_cycle_pipeline\n",
    )
    .unwrap();
    let source = fixture.repo.join(".orbit/tmp/mandate.json");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, &mandate).unwrap();
    let source = source.to_str().unwrap();

    let control_id = add_plain_task(&fixture, "backlog", "resident");
    let control = fixture
        .command(&[
            "task",
            "artifact",
            "put",
            &control_id,
            source,
            "--path",
            "resident/mandate.json",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let control: Value = serde_json::from_slice(&control).unwrap();

    let alternate_id = add_plain_task(&fixture, "backlog", "resident");
    let alternate = fixture
        .command(&[
            "task",
            "artifact",
            "put",
            &alternate_id,
            source,
            "--path",
            "./resident/mandate.json",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let alternate: Value = serde_json::from_slice(&alternate).unwrap();
    for result in [&control, &alternate] {
        let stored = result["stored_artifacts"].as_array().unwrap();
        assert_eq!(stored.len(), 1, "{result}");
        assert_eq!(stored[0]["path"], "resident/mandate.json", "{result}");
        assert_eq!(stored[0]["size"], mandate.len(), "{result}");
        assert_eq!(stored[0]["media_type"], "application/json", "{result}");
    }

    let control_task = fixture.json(&["task", "show", &control_id, "--json"]);
    let alternate_task = fixture.json(&["task", "show", &alternate_id, "--json"]);
    let control_resident = fixture.json(&["resident", "show", &control_id, "--json"]);
    let alternate_resident = fixture.json(&["resident", "show", &alternate_id, "--json"]);
    let disabled_warning = |result: &Value| {
        result["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .find(|warning| {
                warning.contains("resident cycle routine") && warning.contains(" is disabled")
            })
            .and_then(|warning| {
                warning
                    .split_once(", but ")
                    .map(|(_, detail)| detail.to_string())
            })
    };
    let metadata = |result: &Value, task: &Value, resident: &Value| {
        json!({
            "crew": task["crew"],
            "task_status": task["status"],
            "resident_status": resident["status"],
            "cycle_routine_disabled": resident["cycle_routine_disabled"],
            "cycle_routine_name": resident["cycle_routine_name"],
            "warning": disabled_warning(result),
        })
    };
    assert_eq!(
        metadata(&alternate, &alternate_task, &alternate_resident),
        metadata(&control, &control_task, &control_resident)
    );
    for (result, task, resident) in [
        (&control, &control_task, &control_resident),
        (&alternate, &alternate_task, &alternate_resident),
    ] {
        assert_eq!(task["crew"], "mandate-fixture", "{task}");
        assert_eq!(task["status"], "in-progress", "{task}");
        assert_eq!(resident["status"], "in_progress", "{resident}");
        assert_eq!(resident["cycle_routine_disabled"], true, "{resident}");
        let routine_name = resident["cycle_routine_name"].as_str().unwrap();
        assert!(
            disabled_warning(result)
                .is_some_and(|warning| warning.contains(&format!("`{routine_name}` is disabled"))),
            "{result}"
        );
        assert!(
            task["artifacts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|artifact| { artifact["path"] == "resident/mandate.json" }),
            "{task}"
        );
    }

    let invalid_id = add_plain_task(&fixture, "backlog", "resident");
    let before = fixture.json(&["task", "show", &invalid_id, "--json"]);
    let before_state = json!({
        "crew": before["crew"],
        "status": before["status"],
        "artifacts": before["artifacts"],
    });
    fixture
        .command(&[
            "task",
            "artifact",
            "put",
            &invalid_id,
            source,
            "--path",
            "../resident/mandate.json",
            "--json",
        ])
        .assert()
        .failure();
    let after = fixture.json(&["task", "show", &invalid_id, "--json"]);
    assert_eq!(
        json!({
            "crew": after["crew"],
            "status": after["status"],
            "artifacts": after["artifacts"],
        }),
        before_state,
        "invalid artifact paths must not write or activate the resident"
    );
    assert_eq!(after["crew"], "sol", "{after}");
    assert_eq!(after["status"], "backlog", "{after}");
}

fn task_updates_and_approval_redact_prose_before_persistence() -> bool {
    let fixture = Fixture::new();
    let token = format!("ghp_{}", "a".repeat(36));
    let text = format!("diagnostic GITHUB_TOKEN={token}");
    let safe = "diagnostic GITHUB_TOKEN=[REDACTED_SECRET]";
    let task = fixture.json(&[
        "task",
        "add",
        "--title",
        "Redaction fixture",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Persist scrubbed prose",
        "--json",
    ]);
    let id = task["id"].as_str().unwrap();
    let updated = fixture.json(&[
        "task",
        "update",
        id,
        "--title",
        &text,
        "--description",
        &text,
        "--plan",
        &text,
        "--execution-summary",
        &text,
        "--acceptance-criteria",
        &text,
        "--acceptance-criteria",
        "ordinary criterion",
        "--comment",
        &text,
        "--json",
    ]);
    for field in ["title", "description", "plan", "execution_summary"] {
        assert_eq!(updated[field], safe, "updated {field}");
    }
    assert_eq!(
        updated["acceptance_criteria"],
        serde_json::json!([safe, "ordinary criterion"])
    );
    let approved = fixture.json(&[
        "task",
        "update",
        id,
        "--approve",
        "--note",
        &text,
        "--comment",
        &text,
        "--json",
    ]);
    assert_eq!(approved["status"], "backlog");
    assert!(
        approved["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| { event["event"] == "proposal_approved" && event["note"] == safe })
    );
    if crate::confined_answer::defer_confined_answer(
        "task_admin_cli::task_admin_persistence_and_conflicts (task_updates_and_approval_redact_prose_before_persistence)",
    ) {
        return false;
    }

    fixture.json_as_operator(&[
        "task",
        "update",
        id,
        "--status",
        "in-progress",
        "--note",
        &text,
        "--comment",
        &text,
        "--json",
    ]);
    let persisted = fixture.json(&["task", "show", id, "--json"]);
    assert!(
        persisted["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event"] == "status_changed" && event["note"] == safe)
    );
    for args in [
        vec!["task", "update", id, "--note", "orphan", "--json"],
        vec![
            "task",
            "update",
            id,
            "--status",
            "in-progress",
            "--note",
            "orphan",
            "--json",
        ],
    ] {
        let output = fixture
            .command(&args)
            .assert()
            .failure()
            .get_output()
            .clone();
        let message = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            message.contains(
                "`note` requires a status change; use `comment` for free-form discussion"
            ),
            "{message}"
        );
    }
    let comments = persisted["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 3);
    assert!(comments.iter().all(|comment| comment["message"] == safe));

    // Inspect bytes in the canonical bundle, rather than trusting a reader
    // that might mask an already-persisted secret.
    let bundle = fs::read_dir(fixture.root.join("tasks/workspaces"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join(id))
        .find(|path| path.is_dir())
        .expect("persisted task bundle");
    for name in [
        "task.yaml",
        "description.md",
        "plan.md",
        "execution-summary.md",
        "acceptance.md",
        "comments.jsonl",
        "events.jsonl",
    ] {
        let content = fs::read_to_string(bundle.join(name)).unwrap();
        assert!(!content.contains(&token), "task secret leaked into {name}");
        assert!(
            content.contains("[REDACTED_SECRET]"),
            "scrubbed prose missing from {name}"
        );
    }
    let audit = fixture.json(&["audit", "list", "--json"]);
    assert!(
        !audit.to_string().contains(&token),
        "task secret leaked into command audit"
    );
    true
}

/// Record a decision request that is open on `id`'s current revision.
fn open_decision(fixture: &Fixture, id: &str) {
    use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::task::{DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest};

    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::composition::from_roots(
        &fixture.root,
        std::path::Path::new(shown["orbit_root"].as_str().unwrap()),
    )
    .unwrap();
    let task = orbit_core::app::task::get_task(runtime.stored(), id).unwrap();
    let answer = |id: &str| DecisionAnswer {
        id: id.into(),
        label: id.into(),
        consequence: id.into(),
        option: None,
        risk_tier: Default::default(),
        acts: Vec::new(),
    };
    let request = DecisionRequest::new(
        id.to_string(),
        DecisionGate::AgentRequest,
        vec![answer("approve"), answer("reject")],
        DecisionBinding::for_task(&task, None),
        "agent_request".into(),
        chrono::Utc::now(),
    );
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            id,
            TaskAutomationUpdate {
                append_history: vec![request.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
}

/// `orbit task update --status backlog` on a proposal is its approval: it is
/// recorded as one, with the caller's note, and returns the pilot's blockers.
/// Forced and human-crew moves keep their own record, as do moves from any
/// other status.
fn status_write_to_backlog_records_the_proposal_approval() -> bool {
    let fixture = Fixture::new();
    let config = fixture.root.join("config.toml");
    let mut settings = fs::read_to_string(&config).unwrap();
    settings.push_str("\n[crews.ops]\nkind = \"human\"\ndescription = \"Operator work\"\n");
    fs::write(config, settings).unwrap();

    let blocker = "Await operator credentials before executing the repair";
    let blocker_warning = format!("Task-pilot blocker: {blocker}");
    let add = |status: &str, blocked: bool| {
        let task = fixture.json(&[
            "task",
            "add",
            "--title",
            "Status write",
            "--complexity",
            "low",
            "--status",
            status,
            "--json",
        ]);
        let id = task["id"].as_str().unwrap().to_string();
        if blocked {
            let receipt = format!(
                "operation_id={}\n{}",
                "a".repeat(64),
                json!({"assessment": {"blocked_by": [blocker]}})
            );
            fixture
                .command(&["task", "update", &id, "--comment", &receipt, "--json"])
                .env("ORBIT_ACTOR", "task-pilot")
                .assert()
                .success();
        }
        id
    };
    let update = |id: &str, extra: &[&str]| {
        let mut args = vec!["task", "update", id, "--json"];
        args.extend_from_slice(extra);
        fixture.json_as_operator(&args)
    };
    let warnings = |task: &Value| -> Vec<String> {
        task["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|warning| warning.as_str().unwrap().to_string())
            .collect()
    };
    let blockers = |task: &Value| -> Vec<String> {
        warnings(task)
            .into_iter()
            .filter(|warning| warning.starts_with("Task-pilot blocker:"))
            .collect()
    };
    let status_events = |task: &Value| -> Vec<Value> {
        task["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| {
                !entry["from_status"].is_null() && entry["from_status"] != entry["to_status"]
            })
            .cloned()
            .collect()
    };
    let last_event = |task: &Value| status_events(task).pop().unwrap();

    if crate::confined_answer::defer_confined_answer(
        "task_admin_cli::task_admin_persistence_and_conflicts (status_write_to_backlog_records_the_proposal_approval)",
    ) {
        return false;
    }

    // The approval takes the caller's note and field edits.
    let id = add("proposed", true);
    let approved = update(
        &id,
        &[
            "--status",
            "backlog",
            "--note",
            "Ship it",
            "--title",
            "Edited on approval",
        ],
    );
    assert_eq!(approved["status"], "backlog", "{approved}");
    assert_eq!(approved["title"], "Edited on approval", "{approved}");
    assert_eq!(
        blockers(&approved),
        [blocker_warning.as_str()],
        "{approved}"
    );
    // The blocker, and the empty footprint once.
    assert_eq!(warnings(&approved).len(), 2, "{approved}");
    let events = status_events(&approved);
    assert_eq!(events.len(), 1, "{approved}");
    assert_eq!(events[0]["event"], "proposal_approved", "{approved}");
    assert_eq!(events[0]["note"], "Ship it", "{approved}");

    let clean = update(&add("proposed", false), &["--status", "backlog"]);
    assert!(blockers(&clean).is_empty(), "{clean}");
    assert_eq!(warnings(&clean).len(), 1, "{clean}");
    assert_eq!(last_event(&clean)["event"], "proposal_approved");

    let forced = update(&add("proposed", true), &["--status", "backlog", "--force"]);
    assert_eq!(last_event(&forced)["event"], "forced", "{forced}");
    assert!(blockers(&forced).is_empty(), "{forced}");

    let human = add("proposed", true);
    update(&human, &["--crew", "ops"]);
    let moved = update(&human, &["--status", "backlog"]);
    let event = last_event(&moved);
    assert_eq!(event["event"], "forced", "{moved}");
    assert!(event["note"].as_str().unwrap().contains("ops"), "{moved}");
    assert!(blockers(&moved).is_empty(), "{moved}");

    // An open decision is the Approve control's refusal, not the status write's.
    let decided = add("proposed", false);
    open_decision(&fixture, &decided);
    let approved = update(&decided, &["--status", "backlog"]);
    assert_eq!(last_event(&approved)["event"], "proposal_approved");

    for from in ["blocked", "someday"] {
        let id = add("proposed", true);
        update(&id, &["--status", from, "--force"]);
        let moved = update(&id, &["--status", "backlog"]);
        assert_eq!(last_event(&moved)["event"], "status_changed", "{moved}");
        assert!(blockers(&moved).is_empty(), "{moved}");
    }

    // The operator's start stays a plain update.
    let started = add("proposed", false);
    update(&started, &["--status", "backlog"]);
    let moved = update(&started, &["--status", "in-progress", "--plan", "Do it."]);
    assert_eq!(last_event(&moved)["event"], "status_changed", "{moved}");
    true
}

fn reservation_cli_conflicts_and_confirmation_preserve_claims() {
    let fixture = Fixture::new();
    fs::write(fixture.repo.join("README.md"), "fixture\n").unwrap();
    let reserve = || {
        let output = fixture
            .command(&[
                "task",
                "locks",
                "reserve",
                "--file",
                "file:README.md",
                "--ttl",
                "1m",
                "--json",
            ])
            .env("ORBIT_OPERATOR", "1")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice::<Value>(&output).unwrap()
    };
    let first = reserve();
    assert_eq!(first["reserved"], true);
    let id = first["reservation_id"].as_str().unwrap();
    let locks = fixture.json(&["task", "locks", "list", "--json"]);
    assert_eq!(locks["by_reservation"][0]["reservation_id"], id);
    let denied = fixture
        .command(&[
            "task",
            "locks",
            "reserve",
            "--file",
            "file:README.md",
            "--json",
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .code(3)
        .get_output()
        .stdout
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&denied).unwrap()["reserved"],
        false
    );
    fixture
        .command(&["task", "locks", "release", id])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .failure();
    assert_eq!(fixture.json(&["task", "locks", "list", "--json"]), locks);
    fixture
        .command(&[
            "task",
            "locks",
            "reserve",
            "--file",
            "file:README.md",
            "--ttl",
            "0s",
            "--json",
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .failure();
    assert_eq!(fixture.json(&["task", "locks", "list", "--json"]), locks);
    fixture
        .command(&["task", "locks", "release", id, "--confirm"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();
    assert!(
        fixture.json(&["task", "locks", "list", "--json"])["by_reservation"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(reserve()["reserved"], true);
}

fn portable_archive_cli_round_trip_and_corrupt_input_preserve_tasks() {
    let fixture = Fixture::new();
    let archive = fixture.repo.join("tasks.tar.zst");
    let archive = archive.to_str().unwrap();
    let exported = fixture.json(&["task", "export", "--output", archive, "--all", "--json"]);
    assert_eq!(exported["count"], 1);
    let id = exported["task_ids"][0].as_str().unwrap();
    let before = fixture.json(&["task", "show", id, "--json"]);
    fixture.json(&[
        "task",
        "update",
        id,
        "--title",
        "Local changed title",
        "--json",
    ]);
    let local = fixture.json(&["task", "show", id, "--json"]);
    fixture
        .command(&["task", "import", archive, "--on-conflict", "fail", "--json"])
        .assert()
        .failure();
    assert_eq!(fixture.json(&["task", "show", id, "--json"]), local);
    let imported = fixture.json(&[
        "task",
        "import",
        archive,
        "--on-conflict",
        "renumber",
        "--json",
    ]);
    let action = imported["tasks"][0]["action"].as_str().unwrap();
    assert_eq!(action, "renumbered");
    assert_ne!(imported["tasks"][0]["final_id"], id);
    let final_id = imported["tasks"][0]["final_id"].as_str().unwrap();
    let restored = fixture.json(&["task", "show", final_id, "--json"]);
    assert_eq!(restored["title"], before["title"]);
    assert_eq!(
        restored["acceptance_criteria"],
        before["acceptance_criteria"]
    );
    assert_eq!(fixture.json(&["task", "show", id, "--json"]), local);
    let skipped = fixture.json(&["task", "import", archive, "--on-conflict", "skip", "--json"]);
    assert!(matches!(
        skipped["tasks"][0]["action"].as_str().unwrap(),
        "already-present" | "skipped"
    ));
    let corrupt = fixture.repo.join("corrupt.tar.zst");
    fs::write(&corrupt, b"invalid archive").unwrap();
    fixture
        .command(&["task", "import", corrupt.to_str().unwrap(), "--json"])
        .assert()
        .failure();
    assert_eq!(fixture.json(&["task", "show", id, "--json"]), local);
}

fn lock_contention_cli_reports_shared_backlog_surface_without_reserving() {
    let fixture = Fixture::new();
    fs::write(fixture.repo.join("README.md"), "contention fixture\n").unwrap();
    let mut ids = Vec::new();
    for title in ["Contending first task", "Contending second task"] {
        let task = fixture.json(&[
            "task",
            "add",
            "--title",
            title,
            "--complexity",
            "low",
            "--status",
            "backlog",
            "--context",
            "file:README.md",
            "--acceptance-criteria",
            "bounded contention",
            "--json",
        ]);
        ids.push(task["id"].as_str().unwrap().to_string());
    }
    let before = fixture.json(&["task", "locks", "list", "--json"]);
    let report = fixture.json(&["task", "locks", "contention", "--limit", "1", "--json"]);
    assert_eq!(report["pending"]["constrained"], 2);
    let hotspots = report["hotspots"].as_array().unwrap();
    assert_eq!(hotspots.len(), 1);
    assert_eq!(hotspots[0]["selector"], "file:README.md");
    assert_eq!(hotspots[0]["tasks"], 2);
    for id in ids {
        assert!(
            hotspots[0]["task_ids"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == &id)
        );
    }
    assert_eq!(
        fixture.json(&["task", "locks", "list", "--json"]),
        before,
        "contention is a diagnostic, not a reservation"
    );
    // The read keeps its invocation row under the operation the run app used.
    let audited: Vec<_> = fixture
        .json(&["audit", "list", "--json"])
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["command"] == "task" && row["subcommand"] == "locks-contention")
        .cloned()
        .collect();
    assert_eq!(audited.len(), 1, "one audit row for the contention read");
    assert_eq!(audited[0]["status"], "success");
}

#[test]
fn unidentified_cli_writes_record_os_user_detail_and_naming_note() {
    const NOTE_PREFIX: &str = "note: caller recorded as unidentified;";
    let fixture = Fixture::new();

    // Non-terminal task filing with no caller name: recorded as unidentified,
    // keeps OS user as detail, and prints the one-line naming note on stderr.
    let add_out = fixture
        .command(&[
            "task",
            "add",
            "--title",
            "Unidentified caller filing",
            "--complexity",
            "low",
            "--acceptance-criteria",
            "Recorded as unidentified",
            "--json",
        ])
        .env("USER", "fixture-user")
        .env("USERNAME", "fixture-user")
        .env("LOGNAME", "fixture-user")
        .output()
        .unwrap();
    assert!(add_out.status.success(), "{add_out:?}");
    let add_stderr = String::from_utf8_lossy(&add_out.stderr);
    assert!(
        add_stderr.contains(NOTE_PREFIX),
        "expected unidentified caller note on stderr: {add_stderr}"
    );
    let created: Value = serde_json::from_slice(&add_out.stdout).unwrap();
    let id = created["id"].as_str().unwrap();
    assert_eq!(created["created_by"], "unidentified", "{created}");
    assert_eq!(created["actor"]["actor_kind"], "unknown", "{created}");
    assert_eq!(created["actor"]["label"], "unidentified", "{created}");
    assert_eq!(created["actor"]["os_user"], "fixture-user", "{created}");

    // Non-terminal task comment and update with no caller name.
    let update_out = fixture
        .command(&[
            "task",
            "update",
            id,
            "--priority",
            "high",
            "--comment",
            "Comment from non-terminal caller",
            "--json",
        ])
        .env("USER", "fixture-user")
        .env("USERNAME", "fixture-user")
        .env("LOGNAME", "fixture-user")
        .output()
        .unwrap();
    assert!(update_out.status.success(), "{update_out:?}");
    let update_stderr = String::from_utf8_lossy(&update_out.stderr);
    assert!(
        update_stderr.contains(NOTE_PREFIX),
        "expected unidentified caller note on stderr: {update_stderr}"
    );
    let updated: Value = serde_json::from_slice(&update_out.stdout).unwrap();
    let comment = updated["comments"].as_array().unwrap().last().unwrap();
    assert_eq!(comment["by"], "unidentified", "{comment}");
    assert_eq!(comment["actor"]["actor_kind"], "unknown", "{comment}");
    assert_eq!(comment["actor"]["label"], "unidentified", "{comment}");
    assert_eq!(comment["actor"]["os_user"], "fixture-user", "{comment}");

    // Human `task show` displays `unidentified · os user fixture-user` and emits
    // no unidentified-write note on reads.
    let show_out = fixture
        .command(&["task", "show", id])
        .env("USER", "fixture-user")
        .output()
        .unwrap();
    assert!(show_out.status.success(), "{show_out:?}");
    let show_stdout = String::from_utf8_lossy(&show_out.stdout);
    let show_stderr = String::from_utf8_lossy(&show_out.stderr);
    assert!(
        show_stdout.contains("unidentified · os user fixture-user"),
        "expected os user detail in task show: {show_stdout}"
    );
    assert!(
        !show_stderr.contains(NOTE_PREFIX),
        "read-only command must not emit unidentified write note: {show_stderr}"
    );

    // Named callers (model flag, ORBIT_ACTOR=program:<name>, ORBIT_ACTOR=<name>,
    // ORBIT_OPERATOR=1) keep their expected attribution and emit no note.
    struct NamedCallerCase<'a> {
        envs: &'a [(&'a str, &'a str)],
        extra_args: &'a [&'a str],
        expected_by: &'a str,
        expected_kind: &'a str,
    }
    let cases = [
        NamedCallerCase {
            envs: &[],
            extra_args: &["--model", "claude-sonnet-5", "--comment", "Named model"],
            expected_by: "claude-sonnet-5",
            expected_kind: "agent_session",
        },
        NamedCallerCase {
            envs: &[("ORBIT_ACTOR", "program:weekly-drain")],
            extra_args: &["--comment", "Named program"],
            expected_by: "program:weekly-drain",
            expected_kind: "routine",
        },
        NamedCallerCase {
            envs: &[("ORBIT_ACTOR", "named-human")],
            extra_args: &["--comment", "Named human"],
            expected_by: "named-human",
            expected_kind: "human",
        },
        NamedCallerCase {
            envs: &[("ORBIT_OPERATOR", "1")],
            extra_args: &["--comment", "Explicit operator"],
            expected_by: "operator",
            expected_kind: "human",
        },
    ];
    for case in &cases {
        let mut args = vec!["task", "update", id];
        args.extend_from_slice(case.extra_args);
        args.push("--json");
        let mut cmd = fixture.command(&args);
        cmd.env("USER", "fixture-user")
            .env("USERNAME", "fixture-user")
            .env("LOGNAME", "fixture-user");
        for (k, v) in case.envs {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{}: {out:?}", case.expected_by);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains(NOTE_PREFIX),
            "{} must not emit unidentified note: {stderr}",
            case.expected_by
        );
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        let last_comment = doc["comments"].as_array().unwrap().last().unwrap();
        assert_eq!(last_comment["by"], case.expected_by, "{last_comment}");
        assert_eq!(
            last_comment["actor"]["actor_kind"], case.expected_kind,
            "{last_comment}"
        );
    }

    // Auto-task update without a terminal or name records `updated_by: unidentified`
    // and prints the note; with `ORBIT_AGENT_MODEL` it records the agent family
    // with no note.
    let at_add = fixture
        .command(&[
            "auto-task",
            "add",
            "--name",
            "attr-check",
            "--description",
            "Check auto-task attribution",
            "--cron",
            "0 0 * * *",
            "--title",
            "Auto attribution",
            "--body",
            "Body",
            "--complexity",
            "low",
            "--json",
        ])
        .env("USER", "fixture-user")
        .output()
        .unwrap();
    assert!(at_add.status.success(), "{at_add:?}");
    assert!(
        String::from_utf8_lossy(&at_add.stderr).contains(NOTE_PREFIX),
        "auto-task add without name must emit note: {}",
        String::from_utf8_lossy(&at_add.stderr)
    );
    let at_upd = fixture
        .command(&[
            "auto-task",
            "update",
            "attr-check",
            "--description",
            "Updated without name",
            "--json",
        ])
        .env("USER", "fixture-user")
        .output()
        .unwrap();
    assert!(at_upd.status.success(), "{at_upd:?}");
    assert!(
        String::from_utf8_lossy(&at_upd.stderr).contains(NOTE_PREFIX),
        "auto-task update without name must emit note: {}",
        String::from_utf8_lossy(&at_upd.stderr)
    );
    let at_doc: Value = serde_json::from_slice(&at_upd.stdout).unwrap();
    assert_eq!(at_doc["updated_by"], "unidentified", "{at_doc}");

    let at_named = fixture
        .command(&[
            "auto-task",
            "update",
            "attr-check",
            "--description",
            "Updated with model env",
            "--json",
        ])
        .env("USER", "fixture-user")
        .env("ORBIT_AGENT_MODEL", "claude-opus-5-6")
        .output()
        .unwrap();
    assert!(at_named.status.success(), "{at_named:?}");
    assert!(
        !String::from_utf8_lossy(&at_named.stderr).contains(NOTE_PREFIX),
        "auto-task update with ORBIT_AGENT_MODEL must not emit note"
    );
    let at_named_doc: Value = serde_json::from_slice(&at_named.stdout).unwrap();
    assert_eq!(at_named_doc["updated_by"], "claude", "{at_named_doc}");

    // `orbit clock tick` carries its own program:clock identity and emits no note.
    let tick_out = fixture
        .command(&["clock", "tick", "--dry-run", "--json"])
        .env("USER", "fixture-user")
        .output()
        .unwrap();
    assert!(tick_out.status.success(), "{tick_out:?}");
    assert!(
        !String::from_utf8_lossy(&tick_out.stderr).contains(NOTE_PREFIX),
        "clock tick must not emit unidentified note: {}",
        String::from_utf8_lossy(&tick_out.stderr)
    );
}

#[test]
fn task_admin_persistence_and_conflicts() {
    for (name, check) in [
        (
            "task_updates_and_approval_redact_prose_before_persistence",
            task_updates_and_approval_redact_prose_before_persistence as fn() -> bool,
        ),
        (
            "status_write_to_backlog_records_the_proposal_approval",
            status_write_to_backlog_records_the_proposal_approval as fn() -> bool,
        ),
        (
            "reservation_cli_conflicts_and_confirmation_preserve_claims",
            (|| {
                reservation_cli_conflicts_and_confirmation_preserve_claims();
                true
            }) as fn() -> bool,
        ),
        (
            "portable_archive_cli_round_trip_and_corrupt_input_preserve_tasks",
            (|| {
                portable_archive_cli_round_trip_and_corrupt_input_preserve_tasks();
                true
            }) as fn() -> bool,
        ),
        (
            "lock_contention_cli_reports_shared_backlog_surface_without_reserving",
            (|| {
                lock_contention_cli_reports_shared_backlog_surface_without_reserving();
                true
            }) as fn() -> bool,
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        if check() {
            orbit_common::test_env::record_scenario_pass(name);
        }
    }
}
