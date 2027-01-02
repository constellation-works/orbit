//! CLI output must retain audit warnings after a committed tool mutation.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::{Value, json};
use std::path::Path;

use crate::git_repo;

fn fixture_orbit(work: &Path, home: &Path) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(work)
        .env("HOME", home)
        .env("USERPROFILE", home);
    command
}

#[test]
fn audit_warning_survives_cli_field_and_artifact_put_projections() {
    if crate::isolated_test::run_in_child(
        "tool_run_audit_warning::audit_warning_survives_cli_field_and_artifact_put_projections",
    ) {
        return;
    }
    let root = tempfile::tempdir_in(test_env::bulk_write_temp_dir()).expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);

    fixture_orbit(&work, &home)
        .args(["workspace", "init", "--name", "audit-warning-fixture"])
        .assert()
        .success();
    orbit_core::composition::seed_identity(&home.join(".orbit")).expect("machine identity");

    crate::fixture_crew::configure_sol(&home.join(".orbit"));
    let routine_path = work.join(".orbit/routines/resident_cycle.yaml");
    std::fs::create_dir_all(routine_path.parent().unwrap()).unwrap();
    std::fs::write(routine_path,
        "schemaVersion: 1\nname: artifact-cycle\nenabled: false\ntrigger:\n  cron: '0 * * * *'\ntarget: job:resident_cycle_pipeline\n",
    ).unwrap();

    let seed_input = json!({
        "title": "Audit warning artifact target",
        "tags": ["resident"],
        "description": "Target for the artifact.put output projection.",
        "acceptance_criteria": ["Keep the artifact write visible."],
        "complexity": "low",
        "model": "codex",
    })
    .to_string();
    let seed_output = fixture_orbit(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            &seed_input,
            "--format",
            "json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let seed: Value = serde_json::from_slice(&seed_output).expect("seed task JSON");
    let task_id = seed["id"].as_str().expect("seed task ID").to_string();

    let database = orbit_config::resolved_audit_db_path(
        &orbit_common::Env::capture(),
        &orbit_config::ConfigRoots::new(home.join(".orbit"), work.join(".orbit")),
    )
    .expect("audit database path");
    rusqlite::Connection::open(database)
        .expect("open audit database")
        .execute_batch(
            "CREATE TRIGGER injected_tool_audit_failure
             BEFORE INSERT ON audit_events
             WHEN NEW.command = 'tool'
               AND NEW.tool_name IN ('orbit.task.add', 'orbit.task.artifact.put')
             BEGIN
                 SELECT RAISE(ABORT, 'injected audit write failure');
             END;",
        )
        .expect("install audit failure trigger");

    let add_input = json!({
        "title": "Audit warning under fields",
        "description": "The task commits while its audit insert fails.",
        "acceptance_criteria": ["The CLI returns the audit warning."],
        "complexity": "low",
        "model": "codex",
    })
    .to_string();
    let add_output = fixture_orbit(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            &add_input,
            "--fields",
            "id",
            "--format",
            "json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let added: Value = serde_json::from_slice(&add_output).expect("projected task JSON");
    assert!(added["id"].as_str().is_some(), "{added}");
    assert_eq!(
        added["audit_warning"]["code"], "audit_row_unpersisted",
        "{added}"
    );
    assert_eq!(
        added["audit_warning"]["committed"]["tool"], "orbit.task.add",
        "{added}"
    );
    assert!(
        added["audit_warning"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("injected audit write failure")),
        "the output must explain the missing audit row without process logs: {added}"
    );
    assert!(
        added.get("title").is_none(),
        "--fields id still filters fields: {added}"
    );

    let source_path = work.join(".orbit/tmp/audit-warning-source.txt");
    std::fs::create_dir_all(source_path.parent().expect("artifact parent"))
        .expect("artifact source directory");
    std::fs::write(&source_path, "committed artifact").expect("artifact source");
    let put_input = json!({"action": "put",
        "id": task_id,
        "path": "audit-warning.txt",
        "source_path": source_path.to_string_lossy(),
        "model": "codex",
    })
    .to_string();
    let put_output = fixture_orbit(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.task.artifact",
            "--input",
            &put_input,
            "--format",
            "json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let put: Value = serde_json::from_slice(&put_output).expect("artifact put JSON");
    assert_eq!(put["id"], task_id, "{put}");
    assert_eq!(
        put["stored_artifacts"],
        json!([{"path": "audit-warning.txt", "size": 18, "media_type": "text/plain"}]),
        "the default put result must name the stored artifact: {put}"
    );
    assert_eq!(
        put["audit_warning"]["code"], "audit_row_unpersisted",
        "{put}"
    );
    assert_eq!(
        put["audit_warning"]["committed"]["tool"], "orbit.task.artifact.put",
        "{put}"
    );
    assert!(
        put["audit_warning"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("injected audit write failure")),
        "the default projection must explain the missing audit row: {put}"
    );

    let mandate = json!({
        "schema": "resident.mandate/v1",
        "goal": "Keep attachment warnings visible",
        "exit_criteria": ["The warning reaches the caller"],
        "workspaces": ["audit-warning-fixture"],
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    std::fs::write(&source_path, mandate.to_string()).expect("mandate source");
    let mandate_input = json!({"action": "put",
        "id": task_id,
        "path": "resident/mandate.json",
        "source_path": source_path,
        "model": "codex",
    })
    .to_string();
    for flags in [vec!["--full"], vec![], vec!["--fields", "id"]] {
        let output = fixture_orbit(&work, &home)
            .args([
                "tool",
                "run",
                "orbit.task.artifact",
                "--input",
                &mandate_input,
                "--format",
                "json",
            ])
            .args(&flags)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let result: Value = serde_json::from_slice(&output).expect("mandate put JSON");
        assert_eq!(result["id"], task_id, "{result}");
        assert_eq!(
            result["audit_warning"]["code"], "audit_row_unpersisted",
            "{result}"
        );
        if flags.first() == Some(&"--fields") {
            assert_eq!(
                result.as_object().unwrap().len(),
                2,
                "explicit fields stay filtered: {result}"
            );
        } else {
            assert_eq!(result["status"], "in-progress", "{result}");
            assert_eq!(result["cycle_routine_disabled"], true, "{result}");
            let routine_name = result["cycle_routine_name"].as_str().expect("routine name");
            let disabled = format!("`{routine_name}` is disabled");
            assert!(
                result["warning"].as_str().is_some_and(|text| {
                    text.starts_with("Mandate stored, but ") && text.contains(&disabled)
                }),
                "{result}"
            );
            assert!(
                result["warnings"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|warning| {
                        warning
                            .as_str()
                            .is_some_and(|text| text.contains(&disabled))
                    }),
                "{result}"
            );
            assert_eq!(result["redactions_applied"], false, "{result}");
            assert_eq!(result["redactions"], json!([]), "{result}");
            assert_eq!(
                result.get("description").is_some(),
                flags.first() == Some(&"--full"),
                "{result}"
            );
        }
    }

    let native_output = fixture_orbit(&work, &home)
        .args([
            "task",
            "artifact",
            "put",
            &task_id,
            source_path.to_str().expect("UTF-8 fixture path"),
            "--path",
            "resident/mandate.json",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let native: Value = serde_json::from_slice(&native_output).expect("native artifact put JSON");
    assert_eq!(native["status"], "in-progress", "{native}");
    assert!(
        native["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| {
                warning.as_str().is_some_and(|text| {
                    text.contains("resident cycle routine") && text.contains("` is disabled")
                })
            }),
        "{native}"
    );

    let get_input =
        json!({"action": "get", "id": task_id, "path": "audit-warning.txt"}).to_string();
    let stored_output = fixture_orbit(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.task.artifact",
            "--input",
            &get_input,
            "--format",
            "json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stored: Value = serde_json::from_slice(&stored_output).expect("stored artifact JSON");
    assert_eq!(stored["content"], "committed artifact", "{stored}");
}

#[test]
fn artifact_put_accepts_non_canonical_mandate_path_and_refuses_traversal() {
    if crate::isolated_test::run_in_child(
        "tool_run_audit_warning::artifact_put_accepts_non_canonical_mandate_path_and_refuses_traversal",
    ) {
        return;
    }
    let root = tempfile::tempdir_in(test_env::bulk_write_temp_dir()).expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    fixture_orbit(&work, &home)
        .args([
            "init",
            "--non-interactive",
            "--skip-host-prerequisites",
            "--machine-name",
            "artifact-put-host",
            "--task-prefix",
            "ART",
        ])
        .assert()
        .success();
    fixture_orbit(&work, &home)
        .args(["workspace", "init", "--name", "artifact-put-fixture"])
        .assert()
        .success();
    let orbit_home = home.join(".orbit");
    crate::fixture_crew::configure_sol(&orbit_home);
    let config = orbit_home.join("config.toml");
    let mut settings = std::fs::read_to_string(&config).expect("fixture config");
    settings.push_str("\n[crews.mandate-fixture]\nprovider = \"codex\"\nmodel = \"gpt-6-sol\"\n");
    std::fs::write(config, settings).expect("mandate crew config");
    let routine_path = work.join(".orbit/routines/resident_cycle.yaml");
    std::fs::create_dir_all(routine_path.parent().unwrap()).unwrap();
    std::fs::write(
        routine_path,
        "schemaVersion: 1\nname: artifact-cycle\nenabled: false\ntrigger:\n  cron: '0 * * * *'\ntarget: job:resident_cycle_pipeline\n",
    )
    .unwrap();
    let source_path = work.join(".orbit/tmp/mandate.json");
    std::fs::create_dir_all(source_path.parent().expect("artifact source parent"))
        .expect("artifact source directory");
    let mandate = json!({
        "schema": "resident.mandate/v1",
        "goal": "Keep direct artifact writes equivalent",
        "exit_criteria": ["Canonical and prefixed paths behave the same"],
        "workspaces": ["artifact-put-fixture"],
        "crew": "mandate-fixture",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    std::fs::write(&source_path, mandate.to_string()).expect("mandate source");
    let source = source_path.to_str().expect("UTF-8 fixture path");

    let add_resident = || {
        let output = fixture_orbit(&work, &home)
            .args([
                "task",
                "add",
                "--title",
                "Artifact put resident",
                "--status",
                "backlog",
                "--complexity",
                "low",
                "--tag",
                "resident",
                "--crew",
                "sol",
                "--json",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let task: Value = serde_json::from_slice(&output).expect("resident task JSON");
        task["id"].as_str().expect("resident task ID").to_string()
    };
    let tool_put = |id: &str, path: &str| {
        let input = json!({
            "action": "put",
            "id": id,
            "path": path,
            "source_path": source,
            "model": "codex",
        })
        .to_string();
        let output = fixture_orbit(&work, &home)
            .args([
                "tool",
                "run",
                "orbit.task.artifact",
                "--input",
                &input,
                "--format",
                "json",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice::<Value>(&output).expect("artifact put JSON")
    };

    let control_id = add_resident();
    let control = tool_put(&control_id, "resident/mandate.json");
    let alternate_id = add_resident();
    let alternate = tool_put(&alternate_id, "./resident/mandate.json");
    let control_task: Value = serde_json::from_slice(
        &fixture_orbit(&work, &home)
            .args(["task", "show", &control_id, "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .expect("control task JSON");
    let alternate_task: Value = serde_json::from_slice(
        &fixture_orbit(&work, &home)
            .args(["task", "show", &alternate_id, "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .expect("alternate task JSON");
    let control_resident: Value = serde_json::from_slice(
        &fixture_orbit(&work, &home)
            .args(["resident", "show", &control_id, "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .expect("control resident JSON");
    let alternate_resident: Value = serde_json::from_slice(
        &fixture_orbit(&work, &home)
            .args(["resident", "show", &alternate_id, "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .expect("alternate resident JSON");
    let metadata = |result: &Value, task: &Value, resident: &Value| {
        json!({
            "crew": task["crew"],
            "task_status": task["status"],
            "resident_status": resident["status"],
            "cycle_routine_disabled": result["cycle_routine_disabled"],
            "cycle_routine_name": result["cycle_routine_name"],
            "warning": result["warning"],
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
        assert_eq!(result["cycle_routine_disabled"], true, "{result}");
        let routine_name = resident["cycle_routine_name"].as_str().unwrap();
        assert_eq!(result["cycle_routine_name"], routine_name, "{result}");
        assert!(
            result["warning"]
                .as_str()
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

    let invalid_id = add_resident();
    let before_output = fixture_orbit(&work, &home)
        .args(["task", "show", &invalid_id, "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let before: Value = serde_json::from_slice(&before_output).expect("before task JSON");
    let before_state = json!({
        "crew": before["crew"],
        "status": before["status"],
        "artifacts": before["artifacts"],
    });
    let invalid_input = json!({
        "action": "put",
        "id": invalid_id,
        "path": "../resident/mandate.json",
        "source_path": source,
        "model": "codex",
    })
    .to_string();
    fixture_orbit(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.task.artifact",
            "--input",
            &invalid_input,
            "--format",
            "json",
        ])
        .assert()
        .failure();
    let after_output = fixture_orbit(&work, &home)
        .args(["task", "show", &invalid_id, "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let after: Value = serde_json::from_slice(&after_output).expect("after task JSON");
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

/// Consolidated public-boundary contract matrix covering single bare `field`,
/// multi-key `--fields`, requested sidecars, JSON `null`/malformed
/// `field`/`fields`, structured `orbit.task.show` `field: "delivery"`, and
/// task-write audit receipt preservation (guarded conflict receipts and
/// `audit_warning` on unprojected and bare-field answers).
#[test]
fn task_write_cli_fields_contract_matrix() {
    if crate::isolated_test::run_in_child(
        "tool_run_audit_warning::task_write_cli_fields_contract_matrix",
    ) {
        return;
    }
    const BASE: &str = "1111111111111111111111111111111111111111";
    const HEAD: &str = "2222222222222222222222222222222222222222";
    const LANDED: &str = "3333333333333333333333333333333333333333";
    const RUN_ID: &str = "jrun-20261228-0000-mx";
    use orbit_types::workflow::{JobRunState, PipelineState};

    let root = tempfile::tempdir_in(test_env::bulk_write_temp_dir()).expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    fixture_orbit(&work, &home)
        .args(["workspace", "init", "--name", "fields-contract-matrix"])
        .assert()
        .success();
    orbit_core::composition::seed_identity(&home.join(".orbit")).expect("machine identity");

    let run_json = |args: &[&str]| -> Value {
        let stdout = fixture_orbit(&work, &home)
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&stdout).expect("valid JSON output")
    };
    let run_err = |args: &[&str]| -> String {
        let stderr = fixture_orbit(&work, &home)
            .args(args)
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone();
        String::from_utf8_lossy(&stderr).into_owned()
    };

    let parent_id = run_json(&[
        "tool",
        "run",
        "orbit.task.add",
        "--input",
        &json!({
            "title": "Matrix parent",
            "description": "Relation target for fields contract matrix",
            "complexity": "low",
            "acceptance_criteria": ["Provide a relation target"],
            "model": "codex",
        })
        .to_string(),
        "--format",
        "json",
    ])["id"]
        .as_str()
        .expect("parent id")
        .to_string();

    let task_id = run_json(&[
        "tool",
        "run",
        "orbit.task.add",
        "--input",
        &json!({
            "title": "Matrix subject",
            "description": "Subject task for CLI --fields contract matrix",
            "complexity": "low",
            "acceptance_criteria": ["Exercise all projection shapes"],
            "relations": [{"type": "spawned_from", "target": parent_id}],
            "model": "codex",
        })
        .to_string(),
        "--format",
        "json",
    ])["id"]
        .as_str()
        .expect("subject id")
        .to_string();

    let stale_revision = run_json(&[
        "tool",
        "run",
        "orbit.task.show",
        "--input",
        &json!({"workspace": work.to_str().unwrap(), "id": task_id, "snapshot": true}).to_string(),
        "--format",
        "json",
    ])["revision"]
        .clone();

    // (a) Single bare `field` projections: matching preserves under `field`,
    // mismatched drops to `{}`.
    let expected = run_json(&["task", "show", &task_id, "--json"]);
    for field in ["id", "status", "relations", "readiness", "terminal"] {
        let added = run_json(&[
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            &json!({
                "title": format!("Matrix add {field}"),
                "description": "Single bare field check",
                "complexity": "low",
                "acceptance_criteria": ["Keep bare field value"],
                "relations": [{"type": "spawned_from", "target": parent_id}],
                "field": field,
                "model": "codex",
            })
            .to_string(),
            "--fields",
            field,
            "--format",
            "json",
        ]);
        assert!(added.get(field).is_some(), "add {field}: {added}");

        let updated = run_json(&[
            "tool",
            "run",
            "orbit.task.update",
            "--input",
            &json!({"id": task_id, "plan": "Matrix plan", "field": field}).to_string(),
            "--fields",
            field,
            "--format",
            "json",
        ]);
        if field == "readiness" {
            assert_eq!(updated[field]["ready"], expected[field]["ready"]);
            assert_eq!(updated[field]["gaps"], expected[field]["gaps"]);
        } else if field == "terminal" {
            assert_eq!(updated[field], false);
        } else {
            assert_eq!(updated[field], expected[field], "update {field}: {updated}");
        }
    }
    let expected = run_json(&["task", "show", &task_id, "--json"]);
    for field in ["status", "relations", "readiness", "terminal"] {
        let shown = run_json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({"id": task_id, "field": field}).to_string(),
            "--fields",
            field,
            "--format",
            "json",
        ]);
        if field == "terminal" {
            assert_eq!(shown, json!({"terminal": false}), "show terminal: {shown}");
        } else {
            assert_eq!(shown, json!({field: expected[field]}), "show {field}");
        }
    }
    for (tool, input, filter) in [
        (
            "orbit.task.add",
            json!({
                "title": "Matrix mismatch add",
                "description": "Drop mismatched bare value",
                "complexity": "low",
                "acceptance_criteria": ["Drop mismatch"],
                "field": "status",
                "model": "codex",
            }),
            "id",
        ),
        (
            "orbit.task.update",
            json!({"id": task_id, "plan": "Matrix plan", "field": "status"}),
            "id",
        ),
        (
            "orbit.task.show",
            json!({"id": task_id, "field": "readiness"}),
            "title",
        ),
    ] {
        assert_eq!(
            run_json(&[
                "tool",
                "run",
                tool,
                "--input",
                &input.to_string(),
                "--fields",
                filter,
                "--format",
                "json",
            ]),
            json!({}),
            "mismatched --fields must drop bare value: {tool} {input}"
        );
    }

    // (b) Multi-key `--fields` keeps bare value under its name and keeps
    // annotated snapshot responses (`value`, `note`) directly filterable.
    for (tool, input, key) in [
        (
            "orbit.task.show",
            json!({"id": task_id, "field": "relations"}),
            "relations",
        ),
        (
            "orbit.task.update",
            json!({"id": task_id, "plan": "Matrix plan", "field": "status"}),
            "status",
        ),
    ] {
        assert_eq!(
            run_json(&[
                "tool",
                "run",
                tool,
                "--input",
                &input.to_string(),
                "--fields",
                &format!("{key},id"),
                "--format",
                "json",
            ]),
            json!({key: expected[key]}),
            "multi-key --fields on {tool} {key}"
        );
    }
    let current_revision = run_json(&[
        "tool",
        "run",
        "orbit.task.show",
        "--input",
        &json!({"workspace": work.to_str().unwrap(), "id": task_id, "snapshot": true}).to_string(),
        "--format",
        "json",
    ])["revision"]
        .clone();
    assert_ne!(current_revision, stale_revision);
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({
                "workspace": work.to_str().unwrap(),
                "id": task_id,
                "snapshot": true,
                "field": "revision",
                "limit": 1,
            })
            .to_string(),
            "--fields",
            "value,note",
            "--format",
            "json",
        ]),
        json!({"value": current_revision, "note": "limit was ignored for snapshot: true"}),
    );

    // (c) Requested write sidecars (`comments`, `history`) are merged into the
    // tool request and never silently dropped.
    for (tool, base_input, sidecar) in [
        (
            "orbit.task.add",
            json!({
                "title": "Matrix sidecar add",
                "description": "Keep requested sidecar",
                "complexity": "low",
                "acceptance_criteria": ["Return comments"],
                "field": "status",
                "model": "codex",
            }),
            "comments",
        ),
        (
            "orbit.task.update",
            json!({"id": task_id, "plan": "Matrix sidecar plan", "field": "status"}),
            "comments",
        ),
        (
            "orbit.task.update",
            json!({"id": task_id, "plan": "Matrix sidecar plan", "field": "status"}),
            "history",
        ),
    ] {
        let out = run_json(&[
            "tool",
            "run",
            tool,
            "--input",
            &base_input.to_string(),
            "--fields",
            sidecar,
            "--format",
            "json",
        ]);
        assert!(
            out.get(sidecar).is_some_and(Value::is_array),
            "requested sidecar `{sidecar}` must not be dropped on {tool}: {out}"
        );
    }

    // (d) JSON `null` projection keys behave as absent, and malformed
    // `field`/`fields` reach the tool's own validation without pre-refusal.
    let null_add = run_json(&[
        "tool",
        "run",
        "orbit.task.add",
        "--input",
        &json!({
            "title": "Matrix null field add",
            "description": "Null field acts absent",
            "complexity": "low",
            "acceptance_criteria": ["Accept null"],
            "field": null,
            "model": "codex",
        })
        .to_string(),
        "--fields",
        "comments",
        "--format",
        "json",
    ]);
    assert!(null_add.get("comments").is_some(), "{null_add}");
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.update",
            "--input",
            &json!({
                "id": task_id,
                "plan": "Matrix sidecar plan",
                "fields": null,
                "field": "relations",
            })
            .to_string(),
            "--fields",
            "relations",
            "--format",
            "json",
        ]),
        json!({"relations": expected["relations"]}),
    );
    for (tool, input, needle) in [
        (
            "orbit.task.update",
            json!({"id": task_id, "plan": "Bad field", "field": 123}),
            "field",
        ),
        (
            "orbit.task.update",
            json!({"id": task_id, "plan": "Bad fields", "fields": 123}),
            "fields",
        ),
        (
            "orbit.task.add",
            json!({
                "workspace": work.to_str().unwrap(),
                "request_id": "matrix-guarded-null",
                "title": "Guarded null",
                "description": "Guarded write refuses field",
                "acceptance_criteria": ["Refuse field"],
                "model": "codex",
                "field": null,
            }),
            "unknown field 'field'",
        ),
        (
            "orbit.task.update",
            json!({
                "workspace": work.to_str().unwrap(),
                "request_id": "matrix-guarded-malformed",
                "id": task_id,
                "expected_revision": current_revision,
                "title": "Guarded malformed",
                "field": 123,
            }),
            "unknown field 'field'",
        ),
    ] {
        let stderr = run_err(&[
            "tool",
            "run",
            tool,
            "--input",
            &input.to_string(),
            "--fields",
            "status",
        ]);
        assert!(
            stderr.contains(needle),
            "expected `{needle}` from tool validation for {tool} {input}: {stderr}"
        );
    }

    // (e) Structured `orbit.task.show` `field: "delivery"` stays directly
    // filterable (never wrapped under `delivery`).
    let runtime = orbit_core::composition::from_roots(&home.join(".orbit"), &work.join(".orbit"))
        .expect("fixture runtime");
    let workspace_id = runtime.base().workspace_id().expect("workspace identity");
    let job_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../orbit-core/assets/jobs/task_pr_pipeline.yaml");
    let job: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&job_path).expect("read shipped job"))
            .expect("parse shipped job");
    let step_index = |step_id: &str| -> u32 {
        job["spec"]["steps"]
            .as_sequence()
            .expect("job steps")
            .iter()
            .position(|step| step["id"].as_str() == Some(step_id))
            .and_then(|index| u32::try_from(index).ok())
            .unwrap_or_else(|| panic!("task_pr_pipeline has step {step_id}"))
    };
    rusqlite::Connection::open(home.join(".orbit/orbit.db"))
        .expect("open fixture store")
        .execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, input_json,
                 scheduled_at, started_at, finished_at, duration_ms, created_at)
             VALUES (?1, ?2, 'task_pr_pipeline', 1, 'success', ?3,
                 '2026-12-28T01:00:00+00:00', '2026-12-28T01:00:01+00:00',
                 '2026-12-28T01:30:00+00:00', 1799000, '2026-12-28T01:00:00+00:00')",
            rusqlite::params![
                RUN_ID,
                workspace_id,
                json!({ "task_ids": [task_id] }).to_string(),
            ],
        )
        .expect("seed delivery run");
    let mut state = PipelineState::new(RUN_ID.into(), "task_pr_pipeline".into(), json!({}));
    for (step_id, output) in [
        (
            "commit",
            json!({
                "phase": "commit", "decision": "performed", "committed": true,
                "commit_sha": HEAD, "base_sha": BASE, "job_run_id": RUN_ID,
                "task_id": task_id,
            }),
        ),
        (
            "complete_pr",
            json!({
                "phase": "complete",
                "merge": {
                    "merged": true, "pr_number": "4242", "landed_commit": LANDED,
                },
            }),
        ),
    ] {
        let index = step_index(step_id);
        state.record_step(index, JobRunState::Success, Some(output.clone()), None);
        state.record_pipeline_output(step_id, output);
    }
    orbit_core::app::run::write_run_state(runtime.stored(), RUN_ID, &state)
        .expect("write run checkpoints");
    drop(runtime);

    let full_delivery = run_json(&[
        "tool",
        "run",
        "orbit.task.show",
        "--input",
        &json!({"id": task_id, "field": "delivery"}).to_string(),
        "--format",
        "json",
    ]);
    assert_eq!(
        full_delivery["delivery_status"], "landed",
        "{full_delivery}"
    );
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({"id": task_id, "field": "delivery"}).to_string(),
            "--fields",
            "run_id,delivery_status",
            "--format",
            "json",
        ]),
        json!({"run_id": RUN_ID, "delivery_status": "landed"}),
    );
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({"id": task_id, "field": "delivery"}).to_string(),
            "--fields",
            "delivery",
            "--format",
            "json",
        ]),
        json!({}),
    );
    let combined_err = run_err(&[
        "tool",
        "run",
        "orbit.task.show",
        "--input",
        &json!({"id": task_id, "fields": ["delivery", "status"]}).to_string(),
    ]);
    assert!(
        combined_err.contains("cannot be combined"),
        "delivery combined with another field must fail: {combined_err}"
    );

    // (f) Task-write audit receipt preservation:
    // (f1) Guarded-outcome receipt bypasses mismatched `--fields`.
    // `local_tool_session_context` carries no session capabilities, so a guarded
    // `orbit.task.update` edit through CLI `orbit tool run` returns the
    // `mutation_applied: false` refusal receipt, which still bypasses filtering.
    let refused = run_json(&[
        "tool",
        "run",
        "orbit.task.update",
        "--input",
        &json!({
            "workspace": work.to_str().unwrap(),
            "request_id": "matrix-stale-refusal",
            "id": task_id,
            "expected_revision": stale_revision,
            "title": "Guarded edit refusal receipt",
        })
        .to_string(),
        "--fields",
        "id",
        "--format",
        "json",
    ]);
    assert_eq!(
        refused["mutation_applied"], false,
        "guarded refusal receipt must bypass --fields: {refused}"
    );
    assert_eq!(
        refused["refusal"]["code"], "desktop_validation_refused",
        "{refused}"
    );

    // (f2) Unprojected task-write `audit_warning` survives `--fields id`.
    let database = orbit_config::resolved_audit_db_path(
        &orbit_common::Env::capture(),
        &orbit_config::ConfigRoots::new(home.join(".orbit"), work.join(".orbit")),
    )
    .expect("audit database path");
    rusqlite::Connection::open(database)
        .expect("open audit database")
        .execute_batch(
            "CREATE TRIGGER injected_matrix_audit_failure
             BEFORE INSERT ON audit_events
             WHEN NEW.command = 'tool'
               AND NEW.tool_name IN ('orbit.task.add', 'orbit.task.update')
             BEGIN
                 SELECT RAISE(ABORT, 'injected audit write failure');
             END;",
        )
        .expect("install audit failure trigger");
    for (tool, input) in [
        (
            "orbit.task.add",
            json!({
                "title": "Matrix audit warning add",
                "description": "Unprojected add with audit failure",
                "complexity": "low",
                "acceptance_criteria": ["Retain audit_warning"],
                "model": "codex",
            }),
        ),
        (
            "orbit.task.update",
            json!({
                "id": task_id,
                "plan": "Matrix audit warning update",
            }),
        ),
    ] {
        let receipt = run_json(&[
            "tool",
            "run",
            tool,
            "--input",
            &input.to_string(),
            "--fields",
            "id",
            "--format",
            "json",
        ]);
        assert!(receipt["id"].as_str().is_some(), "{tool}: {receipt}");
        assert!(
            receipt.get("title").is_none(),
            "--fields id still filters unselected fields on {tool}: {receipt}"
        );
        assert_eq!(
            receipt["audit_warning"]["code"], "audit_row_unpersisted",
            "{tool}: {receipt}"
        );
        assert_eq!(
            receipt["audit_warning"]["committed"]["tool"], tool,
            "{tool}: {receipt}"
        );
        assert!(
            receipt["audit_warning"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("injected audit write failure")),
            "{tool}: {receipt}"
        );
    }

    // (f3) Bare-field task writes keep the receipt at the top level, beside
    // the selected value in its own JSON type.
    let assert_receipt = |receipt: &Value, tool: &str| {
        let warning = &receipt["audit_warning"];
        assert_eq!(warning["code"], "audit_row_unpersisted", "{receipt}");
        assert_eq!(warning["committed"]["tool"], tool, "{receipt}");
        assert!(
            warning["message"]
                .as_str()
                .is_some_and(|message| message.contains("injected audit write failure")),
            "{receipt}"
        );
    };
    let write = |tool: &str, input: Value, filter: &str| {
        run_json(&[
            "tool",
            "run",
            tool,
            "--input",
            &input.to_string(),
            "--fields",
            filter,
            "--format",
            "json",
        ])
    };
    // Scalar string, scalar bool, array and object values.
    for field in ["status", "terminal", "relations", "readiness"] {
        for (filter, selected) in [
            (field.to_string(), true),
            (format!("{field},id"), true),
            ("id".to_string(), false),
        ] {
            let plan = format!("Matrix bare receipt {field} {filter}");
            let mut receipt = write(
                "orbit.task.update",
                json!({"id": task_id, "plan": plan, "field": field}),
                &filter,
            );
            assert_receipt(&receipt, "orbit.task.update");
            assert_eq!(
                run_json(&["task", "show", &task_id, "--json"])["plan"],
                plan.as_str(),
                "the write must commit"
            );
            receipt
                .as_object_mut()
                .expect("receipt object")
                .remove("audit_warning");
            let kept = if selected {
                let value = run_json(&[
                    "tool",
                    "run",
                    "orbit.task.show",
                    "--input",
                    &json!({"id": task_id, "field": field}).to_string(),
                    "--format",
                    "json",
                ]);
                // Task show keys `terminal` itself; writes answer it bare.
                if field == "terminal" {
                    value
                } else {
                    json!({field: value})
                }
            } else {
                json!({})
            };
            if field == "readiness" && selected {
                // Object write answers also carry the redaction report.
                let object = &receipt[field];
                assert_eq!(object["ready"], kept[field]["ready"], "{receipt}");
                assert_eq!(object["gaps"], kept[field]["gaps"], "{receipt}");
                assert!(object.get("audit_warning").is_none(), "{receipt}");
                assert_eq!(receipt.as_object().map(|map| map.len()), Some(1));
            } else {
                assert_eq!(receipt, kept, "update {field} --fields {filter}");
            }
        }
    }
    let added = write(
        "orbit.task.add",
        json!({
            "title": "Matrix bare receipt add",
            "description": "Bare-field add with audit failure",
            "complexity": "low",
            "acceptance_criteria": ["Retain audit_warning"],
            "field": "id",
            "model": "codex",
        }),
        "id",
    );
    assert_receipt(&added, "orbit.task.add");
    let added_id = added["id"].as_str().expect("bare id stays a string");
    assert_eq!(
        run_json(&["task", "show", added_id, "--json"])["title"],
        "Matrix bare receipt add"
    );
}
