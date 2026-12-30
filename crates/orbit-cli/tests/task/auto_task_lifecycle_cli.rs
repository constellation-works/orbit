#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use isolated_cli_fixture::Fixture;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use crate::confined_answer::defer_confined_answer;
use crate::isolated_cli_fixture;

/// What a contract row reports once it returns. `Passed` means its assertions
/// ran; `Deferred` means a kernel-confined process could not act as the operator,
/// so the row skipped them after its deferral notice. Only `Passed` earns
/// `qa-scenario-pass` credit.
enum RowOutcome {
    Passed,
    Deferred,
}

/// `delete`, `reset` and a waiver are governed `operator`; a fixture is non-interactive.
fn operator(fixture: &Fixture, args: &[&str]) -> assert_cmd::Command {
    let mut command = fixture.command(args);
    command.env("ORBIT_OPERATOR", "1");
    command
}

pub(crate) fn operator_json(fixture: &Fixture, args: &[&str]) -> serde_json::Value {
    let output = operator(fixture, args)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&output).unwrap_or_else(|error| panic!("JSON for {args:?}: {error}"))
}

fn tool_run_auto_task_mint(
    fixture: &Fixture,
    workspace: &str,
    name: &str,
    acknowledge_unconditional: bool,
) -> Output {
    let input = serde_json::json!({
        "action": "mint",
        "workspace": workspace,
        "name": name,
        "acknowledge_unconditional": acknowledge_unconditional,
    })
    .to_string();
    fixture
        .command(&[
            "tool",
            "run",
            "orbit.auto_task",
            "--input",
            &input,
            "--format",
            "json",
        ])
        .env("ORBIT_OPERATOR", "1")
        .output()
        .unwrap()
}

fn tool_output_json(output: &Output) -> serde_json::Value {
    for stream in [&output.stdout, &output.stderr] {
        if let Ok(value) = serde_json::from_slice(stream) {
            return value;
        }
    }
    panic!(
        "tool output must be JSON; stdout: {}; stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn task_bundle_count(root: &Path, workspace_id: &str) -> i64 {
    let registry = rusqlite::Connection::open_with_flags(
        root.join("tasks/index.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    registry
        .query_row(
            "SELECT COUNT(*) FROM task_bundle_bindings WHERE workspace_id = ?1",
            [workspace_id],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn tool_run_auto_task_mint_preserves_replica_refusal_precedence() {
    const TEST: &str =
        "auto_task_lifecycle_cli::tool_run_auto_task_mint_preserves_replica_refusal_precedence";
    if crate::isolated_test::run_in_child(TEST) {
        return;
    }

    let owner = Fixture::new();
    let name = "fixture-mint-refusal-precedence";
    owner.json(&[
        "auto-task",
        "add",
        "--name",
        name,
        "--every-minutes",
        "60",
        "--title",
        "Mint refusal precedence",
        "--json",
    ]);
    let owner_selector = owner.repo.to_string_lossy().into_owned();

    let unacknowledged = tool_run_auto_task_mint(&owner, &owner_selector, name, false);
    assert!(!unacknowledged.status.success());
    let refusal = tool_output_json(&unacknowledged);
    assert_eq!(refusal["code"], "invalid_input", "{refusal}");
    assert!(
        refusal["error"]
            .as_str()
            .is_some_and(|message| message.contains(
                "mint requires acknowledgement that schedule, enabled and dedupe are ignored"
            )),
        "{refusal}"
    );

    let minted = tool_run_auto_task_mint(&owner, &owner_selector, name, true);
    assert!(
        minted.status.success(),
        "stdout: {}; stderr: {}",
        String::from_utf8_lossy(&minted.stdout),
        String::from_utf8_lossy(&minted.stderr)
    );
    let receipt = tool_output_json(&minted);
    assert_eq!(receipt["workspace"], owner_selector, "{receipt}");
    assert_eq!(receipt["action"], "mint", "{receipt}");
    assert_eq!(receipt["kind"], "auto_task", "{receipt}");
    assert_eq!(receipt["name"], name, "{receipt}");
    assert_eq!(receipt["schema_version"], 1, "{receipt}");
    let task_id = receipt["task_id"].as_str().expect("guarded task_id");
    owner.json(&["task", "show", task_id, "--json"]);

    let replica = Fixture::new_with_workspace_args(
        &["--role", "replica", "--owner", "hm_fixture_owner"],
        false,
    );
    let workspace = replica.json(&["workspace", "show", "--json"]);
    let replica_id = workspace["workspace"]["id"]
        .as_str()
        .expect("replica workspace id");
    assert!(
        task_bundle_count(&replica.root, replica_id) == 0,
        "replica fixture starts without task records"
    );
    replica.json(&["auto-task", "show", "friction-curation", "--json"]);
    let replica_selector = replica.repo.to_string_lossy().into_owned();

    for acknowledged in [false, true] {
        let output = tool_run_auto_task_mint(
            &replica,
            &replica_selector,
            "friction-curation",
            acknowledged,
        );
        assert!(!output.status.success());
        let refusal = tool_output_json(&output);
        assert_eq!(refusal["code"], "capability_refused", "{refusal}");
        assert!(
            refusal["error"].as_str().is_some_and(|message| {
                message.contains("replica checkout")
                    && message.contains("workspace is owned by machine 'hm_fixture_owner'")
            }),
            "{refusal}"
        );
        assert_eq!(
            task_bundle_count(&replica.root, replica_id),
            0,
            "acknowledged={acknowledged} must not create a task on a replica"
        );
    }
}

/// A padded absolute checkout path is accepted by `orbit tool run`. The acknowledged receipt
/// echoes the selector exactly as sent; blank and missing selectors are refused and create no task.
#[test]
fn tool_run_auto_task_mint_echoes_padded_workspace_selector() {
    const TEST: &str =
        "auto_task_lifecycle_cli::tool_run_auto_task_mint_echoes_padded_workspace_selector";
    if crate::isolated_test::run_in_child(TEST) {
        return;
    }

    let owner = Fixture::new();
    let name = "fixture-mint-padded-selector";
    owner.json(&[
        "auto-task",
        "add",
        "--name",
        name,
        "--every-minutes",
        "60",
        "--title",
        "Mint padded selector",
        "--json",
    ]);
    let padded = format!("  {}  ", owner.repo.to_string_lossy());
    let task_count = || {
        owner
            .json(&["task", "list", "--json"])
            .as_array()
            .unwrap()
            .len()
    };
    let before = task_count();

    let minted = tool_run_auto_task_mint(&owner, &padded, name, true);
    assert!(
        minted.status.success(),
        "stdout: {}; stderr: {}",
        String::from_utf8_lossy(&minted.stdout),
        String::from_utf8_lossy(&minted.stderr)
    );
    let receipt = tool_output_json(&minted);
    assert_eq!(receipt["workspace"], padded, "{receipt}");
    assert_eq!(receipt["action"], "mint", "{receipt}");
    assert_eq!(receipt["kind"], "auto_task", "{receipt}");
    assert_eq!(receipt["name"], name, "{receipt}");
    let task_id = receipt["task_id"].as_str().expect("guarded task_id");
    owner.json(&["task", "show", task_id, "--json"]);
    assert_eq!(
        task_count(),
        before + 1,
        "the padded selector mints one task"
    );

    let blank = tool_run_auto_task_mint(&owner, "   ", name, true);
    assert!(!blank.status.success());
    let refusal = tool_output_json(&blank);
    assert_eq!(refusal["code"], "invalid_input", "{refusal}");
    assert!(
        refusal["error"]
            .as_str()
            .is_some_and(|message| message.contains("`workspace` must not be empty")),
        "{refusal}"
    );
    assert_eq!(task_count(), before + 1, "a blank selector creates no task");

    let missing_input = serde_json::json!({
        "action": "mint",
        "name": name,
        "acknowledge_unconditional": true,
    })
    .to_string();
    let missing = owner
        .command(&[
            "tool",
            "run",
            "orbit.auto_task",
            "--input",
            &missing_input,
            "--format",
            "json",
        ])
        .env("ORBIT_OPERATOR", "1")
        .output()
        .unwrap();
    assert!(!missing.status.success());
    let refusal = tool_output_json(&missing);
    assert!(
        refusal["error"]
            .as_str()
            .is_some_and(|message| message.contains("`workspace`")),
        "{refusal}"
    );
    assert_eq!(
        task_count(),
        before + 1,
        "a missing selector creates no task"
    );
}

/// Settings failures must not publish a definition that blocks a repaired retry.
#[test]
fn auto_task_add_settings_failure_leaves_no_definition_and_allows_retry() {
    if crate::isolated_test::run_in_child(
        "auto_task_lifecycle_cli::auto_task_add_settings_failure_leaves_no_definition_and_allows_retry",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shipped = fixture.json(&["auto-task", "show", "friction-curation", "--json"]);
    let shipped_path = PathBuf::from(shipped["definition_source"]["path"].as_str().unwrap());
    let dir = shipped_path.parent().unwrap();
    // With existing definitions, the loader rejects settings before add can
    // reach its writes. An empty catalog exercises the failing settings drop.
    fs::rename(dir, fixture._temp.path().join("seeded-auto-tasks")).unwrap();
    fs::create_dir(dir).unwrap();
    let settings = dir.join(".orbit-auto-task-settings.json");
    fs::create_dir(&settings).unwrap();
    let args = [
        "auto-task",
        "add",
        "--name",
        "fixture-retry-add",
        "--every-minutes",
        "60",
        "--title",
        "Retryable add",
        "--json",
    ];
    let failure = fixture.command(&args).assert().failure();
    let stderr = String::from_utf8_lossy(&failure.get_output().stderr);
    assert!(stderr.contains("must be a regular file"), "{stderr}");
    let definition = dir.join("fixture-retry-add.yaml");
    assert!(
        !definition.exists(),
        "a failed settings drop must not publish the definition"
    );

    fs::remove_dir(&settings).unwrap();
    let added = fixture.json(&args);
    assert_eq!(added["name"], "fixture-retry-add");
    assert!(definition.is_file());
    assert_eq!(
        fixture.json(&["auto-task", "show", "fixture-retry-add", "--json"])["name"],
        added["name"]
    );
}

/// A manifest failure must leave restore retryable after the manifest is repaired.
#[test]
fn auto_task_restore_manifest_failure_leaves_no_definition_and_allows_retry() {
    if crate::isolated_test::run_in_child(
        "auto_task_lifecycle_cli::auto_task_restore_manifest_failure_leaves_no_definition_and_allows_retry",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shipped = fixture.json(&["auto-task", "show", "friction-curation", "--json"]);
    let path = PathBuf::from(shipped["definition_source"]["path"].as_str().unwrap());
    let original = fs::read(&path).unwrap();
    operator_json(
        &fixture,
        &["auto-task", "remove", "friction-curation", "--json"],
    );
    let manifest = path.parent().unwrap().join(".orbit-managed-assets.json");
    let saved_manifest = fs::read(&manifest).unwrap();
    fs::write(&manifest, "invalid manifest").unwrap();
    let args = ["auto-task", "restore", "friction-curation", "--json"];
    let failure = fixture.command(&args).assert().failure();
    let stderr = String::from_utf8_lossy(&failure.get_output().stderr);
    assert!(
        stderr.contains("managed asset manifest") && stderr.contains("is invalid"),
        "{stderr}"
    );
    assert!(
        !path.exists(),
        "a failed manifest update must not publish the restored definition"
    );

    fs::write(&manifest, saved_manifest).unwrap();
    let restored = fixture.json(&args);
    assert_eq!(restored["name"], "friction-curation");
    assert_eq!(fs::read(&path).unwrap(), original);
    let state: serde_json::Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert!(state["assets"]["friction-curation"].is_string());
    assert!(state.get("optedOut").is_none_or(|names| {
        !names
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("friction-curation"))
    }));
}

fn auto_task_cli_update_preserves_explicit_empty_text_arguments() -> RowOutcome {
    let fixture = Fixture::new();
    let added = fixture.json(&[
        "auto-task",
        "add",
        "--name",
        "fixture-empty-text-update",
        "--description",
        "Original definition description",
        "--every-minutes",
        "60",
        "--title",
        "Original task title",
        "--body",
        "Original task body",
        "--json",
    ]);
    assert_eq!(added["description"], "Original definition description");
    assert_eq!(added["template"]["title"], "Original task title");
    assert_eq!(added["template"]["description"], "Original task body");

    let omitted = fixture.json(&[
        "auto-task",
        "update",
        "fixture-empty-text-update",
        "--dedupe",
        "always",
        "--json",
    ]);
    assert_eq!(omitted["description"], "Original definition description");
    assert_eq!(omitted["template"]["title"], "Original task title");
    assert_eq!(omitted["template"]["description"], "Original task body");

    let cleared = fixture.json(&[
        "auto-task",
        "update",
        "fixture-empty-text-update",
        "--description",
        "",
        "--body",
        "",
        "--json",
    ]);
    assert_eq!(cleared["description"], "");
    assert_eq!(cleared["template"]["description"], "");
    assert_eq!(cleared["template"]["title"], "Original task title");

    fixture
        .command(&[
            "auto-task",
            "update",
            "fixture-empty-text-update",
            "--title",
            "",
            "--json",
        ])
        .assert()
        .failure();
    let after_refusal = fixture.json(&["auto-task", "show", "fixture-empty-text-update", "--json"]);
    assert_eq!(after_refusal["description"], cleared["description"]);
    assert_eq!(
        after_refusal["template"]["description"],
        cleared["template"]["description"]
    );
    assert_eq!(
        after_refusal["template"]["title"], cleared["template"]["title"],
        "a refused empty title must leave the task title unchanged"
    );
    RowOutcome::Passed
}

fn auto_task_cli_delete_opt_out_restore_and_open_task_refusals_persist() -> RowOutcome {
    let fixture = Fixture::new();
    let shipped = fixture.json(&["auto-task", "show", "friction-curation", "--json"]);
    let shipped_path = PathBuf::from(shipped["definition_source"]["path"].as_str().unwrap());
    let original = fs::read(&shipped_path).unwrap();
    let removed = operator_json(
        &fixture,
        &[
            "auto-task",
            "delete",
            "friction-curation",
            "--reason",
            "Disposable fixture opt-out",
            "--json",
        ],
    );
    assert_eq!(removed["opted_out"], true);
    assert!(!shipped_path.exists());
    fixture
        .command(&["auto-task", "show", "friction-curation", "--json"])
        .assert()
        .failure();
    fixture
        .command(&["workspace", "sync", "--json"])
        .assert()
        .success();
    assert!(
        !shipped_path.exists(),
        "sync must honor the recorded opt-out"
    );
    let restored = fixture.json(&["auto-task", "restore", "friction-curation", "--json"]);
    assert_eq!(restored["enabled"], false);
    assert_eq!(fs::read(&shipped_path).unwrap(), original);
    assert_eq!(
        fixture.json(&["auto-task", "show", "friction-curation", "--json"])["enabled"],
        false
    );

    fixture.json(&[
        "auto-task",
        "add",
        "--name",
        "fixture-open-task",
        "--every-minutes",
        "60",
        "--title",
        "Fixture minted task",
        "--json",
    ]);
    let minted = fixture.json(&["auto-task", "mint", "fixture-open-task", "--json"]);
    let id = minted["id"].as_str().unwrap();
    let task_before = fixture.json(&["task", "show", id, "--json"]);
    assert_eq!(
        task_before["origin"], "automation",
        "a task an auto-task definition mints records automation as its origin"
    );
    let definition_before = fixture.json(&["auto-task", "show", "fixture-open-task", "--json"]);
    operator(
        &fixture,
        &[
            "auto-task",
            "delete",
            "fixture-open-task",
            "--reason",
            "Refused while open",
            "--json",
        ],
    )
    .assert()
    .failure();
    assert_eq!(
        fixture.json(&["auto-task", "show", "fixture-open-task", "--json"]),
        definition_before
    );
    assert_eq!(fixture.json(&["task", "show", id, "--json"]), task_before);
    let forced = operator_json(
        &fixture,
        &[
            "auto-task",
            "delete",
            "fixture-open-task",
            "--reason",
            "Explicit disposable force",
            "--force",
            "--json",
        ],
    );
    assert_eq!(forced["opted_out"], false);
    assert!(
        forced["open_tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == id)
    );
    assert_eq!(fixture.json(&["task", "show", id, "--json"]), task_before);
    fixture
        .command(&["auto-task", "restore", "fixture-open-task", "--json"])
        .assert()
        .failure();
    assert_eq!(fixture.json(&["task", "show", id, "--json"]), task_before);
    RowOutcome::Passed
}

fn auto_task_cli_recovery_and_reset_preview_preserve_then_audit_consumer_changes() -> RowOutcome {
    use orbit_core::app::automation::consumer_key;

    let fixture = Fixture::new();
    let mut trigger = serde_json::json!({"branch":"fixture-delivery","threshold":1,"max_wait_minutes":60,"coverage":"landed_code_review_v1","max_items":20,"retries":0});
    let (runtime, definition) = baselined_delivery_consumer(&fixture, &trigger);
    let consumer = consumer_key(runtime.stored(), "auto-task", &definition.name).unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    let original = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))
        .unwrap()
        .unwrap();
    assert_eq!(original.pending.len(), 0);
    assert!(original.active.is_none());
    trigger["max_wait_minutes"] = serde_json::json!(120);
    fixture.json(&[
        "auto-task",
        "update",
        &definition.name,
        "--deliveries-landed",
        &trigger.to_string(),
        "--json",
    ]);
    let preview = fixture.json(&["auto-task", "recover", &definition.name, "--json"]);
    assert!(
        !preview["identity"]["changes"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(preview["applied"].as_array().unwrap().is_empty());
    assert_eq!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap(),
        Some(original.clone())
    );
    fixture
        .command(&[
            "auto-task",
            "recover",
            &definition.name,
            "--adopt-settings",
            "--json",
        ])
        .assert()
        .failure();
    assert_eq!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap(),
        Some(original.clone())
    );
    let recovered = fixture.json(&[
        "auto-task",
        "recover",
        &definition.name,
        "--adopt-settings",
        "--reason",
        "Disposable settings adoption",
        "--json",
    ]);
    assert_eq!(
        recovered["applied"],
        serde_json::json!(["adopted_settings"])
    );
    let after = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))
        .unwrap()
        .unwrap();
    assert_ne!(after.epoch, original.epoch);
    assert_eq!(after.generation, original.generation + 1);
    assert_eq!(after.baseline, original.baseline);
    assert_eq!(after.pending, original.pending);
    let reset_preview = operator_json(
        &fixture,
        &["auto-task", "reset", &definition.name, "--json"],
    );
    assert_eq!(reset_preview["applied"], false);
    assert_eq!(reset_preview["generation"], after.generation);
    assert_eq!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap(),
        Some(after)
    );
    let reset = operator_json(
        &fixture,
        &[
            "auto-task",
            "reset",
            &definition.name,
            "--reason",
            "Disposable reset",
            "--json",
        ],
    );
    assert_eq!(reset["applied"], true);
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .is_none()
    );
    let records = store
        .read()
        .and_then(|snapshot| snapshot.automation().recoveries(&consumer, 10))
        .unwrap();
    assert_eq!(records.len(), 2);
    assert!(
        records
            .iter()
            .any(|record| record.reason == "Disposable settings adoption")
    );
    assert!(
        records
            .iter()
            .any(|record| record.reason == "Disposable reset")
    );
    let tasks = fixture.json(&["task", "list", "--json"]);
    assert_eq!(
        tasks.as_array().unwrap().len(),
        1,
        "consumer operations must not mint or dispatch a task"
    );
    operator(
        &fixture,
        &[
            "auto-task",
            "reset",
            "missing-consumer",
            "--reason",
            "Refused",
            "--json",
        ],
    )
    .assert()
    .failure();
    assert_eq!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().recoveries(&consumer, 10))
            .unwrap()
            .len(),
        2
    );
    RowOutcome::Passed
}

fn auto_task_cli_reset_and_forced_delete_work_when_origin_branch_is_missing() -> RowOutcome {
    use chrono::Utc;
    use orbit_core::app::automation::{consumer_key, evaluate_auto_task};

    let fixture = Fixture::new();
    git(
        &fixture,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/fixture/origin.git",
        ],
    );
    let trigger = serde_json::json!({"branch":"fixture-delivery","threshold":1,"max_wait_minutes":60,"coverage":"landed_code_review_v1","max_items":20,"retries":0});
    let (runtime, definition) = baselined_delivery_consumer(&fixture, &trigger);
    let consumer = consumer_key(runtime.stored(), "auto-task", &definition.name).unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    let original = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))
        .unwrap()
        .unwrap();

    // The local branch remains available, but origin no longer serves it.
    move_origin_head_off_branch(&fixture);
    git(
        &fixture,
        &["push", "-q", "origin", "--delete", "fixture-delivery"],
    );
    assert_eq!(
        git(&fixture, &["rev-parse", "refs/heads/fixture-delivery"]),
        original.observed.commit
    );

    let preview = operator_json(
        &fixture,
        &["auto-task", "reset", &definition.name, "--json"],
    );
    assert_eq!(preview["applied"], false);
    assert_eq!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap(),
        Some(original)
    );

    let reset = operator_json(
        &fixture,
        &[
            "auto-task",
            "reset",
            &definition.name,
            "--reason",
            "Reset after origin branch deletion",
            "--json",
        ],
    );
    assert_eq!(reset["applied"], true);
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().recoveries(&consumer, 10))
            .unwrap()
            .iter()
            .any(|record| record.reason == "Reset after origin branch deletion")
    );

    // Recreate the origin branch to establish a fresh consumer, then remove
    // it again so forced deletion exercises teardown under the same failure.
    publish_origin_if_configured(&fixture);
    evaluate_auto_task(&runtime, &definition, false, Utc::now()).unwrap();
    move_origin_head_off_branch(&fixture);
    git(
        &fixture,
        &["push", "-q", "origin", "--delete", "fixture-delivery"],
    );
    let removed = operator_json(
        &fixture,
        &[
            "auto-task",
            "delete",
            &definition.name,
            "--reason",
            "Delete after origin branch deletion",
            "--force",
            "--json",
        ],
    );
    assert_eq!(removed["consumer"]["reset"], true);
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().recoveries(&consumer, 10))
            .unwrap()
            .iter()
            .any(|record| record.reason == "Delete after origin branch deletion")
    );
    fixture
        .command(&["auto-task", "show", &definition.name, "--json"])
        .assert()
        .failure();
    RowOutcome::Passed
}

fn auto_task_cli_delete_failing_after_consumer_reset_keeps_definition_and_cursor() -> RowOutcome {
    use orbit_common::security::release::sha256_hex;
    use orbit_core::app::auto_task::{AutoTaskCursor, cursor_state_path, cursor_store};
    use orbit_core::app::automation::consumer_key;
    use orbit_types::workflow::AutoTaskPendingClaim;

    let fixture = Fixture::new();
    let trigger = serde_json::json!({"branch":"fixture-delivery","threshold":1,"max_wait_minutes":60,"coverage":"landed_code_review_v1","max_items":20,"retries":0});
    let (runtime, definition) = baselined_delivery_consumer(&fixture, &trigger);
    let name = definition.name.as_str();
    let consumer = consumer_key(runtime.stored(), "auto-task", name).unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .is_some()
    );

    // A pin whose ref lock is held cannot be deleted, so teardown fails after
    // the consumer reset has already applied.
    let pin = format!(
        "refs/orbit/automation/{}/fixture-pin",
        sha256_hex(consumer.as_bytes())
    );
    git(&fixture, &["update-ref", &pin, "HEAD"]);
    let ref_lock = fixture.repo.join(git(
        &fixture,
        &["rev-parse", "--git-path", &format!("{pin}.lock")],
    ));
    fs::write(&ref_lock, "").unwrap();

    let cursor_path = cursor_state_path(&runtime.base().paths().state_dir);
    let mut cursors = cursor_store(&cursor_path).read().auto_task().get().unwrap();
    cursors.definitions.insert(
        name.to_string(),
        AutoTaskCursor {
            baseline_at: "2026-01-01T00:00:00Z".to_string(),
            last_slot: None,
            last_fired_at: None,
            last_task_id: None,
            pending: Some(AutoTaskPendingClaim {
                slot: "2026-01-01T01:00:00Z".to_string(),
                task_id: None,
            }),
            last_skip: None,
        },
    );
    fs::write(
        &cursor_path,
        serde_json::to_string_pretty(&cursors).unwrap(),
    )
    .unwrap();
    // `automation` reports the consumer state, which the reset drops.
    let show_definition = || {
        let mut shown = fixture.json(&["auto-task", "show", name, "--json"]);
        shown.as_object_mut().unwrap().remove("automation");
        shown
    };
    let definition_before = show_definition();

    operator(
        &fixture,
        &[
            "auto-task",
            "delete",
            name,
            "--reason",
            "Disposable failing delete",
            "--json",
        ],
    )
    .assert()
    .failure();
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .is_none(),
        "the failure must come after teardown applied the consumer reset"
    );
    assert_eq!(
        cursor_store(&cursor_path).read().auto_task().get().unwrap(),
        cursors,
        "a failed delete must leave the scheduler cursor, pending claim included"
    );
    assert_eq!(show_definition(), definition_before);

    fs::remove_file(&ref_lock).unwrap();
    let removed = operator_json(
        &fixture,
        &[
            "auto-task",
            "delete",
            name,
            "--reason",
            "Disposable delete",
            "--json",
        ],
    );
    assert_eq!(removed["cursor_removed"], true);
    assert_eq!(
        removed["consumer"]["released_refs"],
        serde_json::json!([pin])
    );
    assert!(
        !cursor_store(&cursor_path)
            .read()
            .auto_task()
            .get()
            .unwrap()
            .definitions
            .contains_key(name)
    );
    assert!(git(&fixture, &["for-each-ref", &pin]).is_empty());
    RowOutcome::Passed
}

fn auto_task_waive_batch_reports_an_unregistered_required_tool_as_a_warning() -> RowOutcome {
    use chrono::Utc;
    use orbit_core::app::automation::consumer_key;
    use orbit_types::workflow::automation::{
        BatchAttempt, BatchState, CoverageBatch, CoverageClass,
    };

    const UNREGISTERED: &str = "orbit.fixture_unregistered_tool";
    let fixture = Fixture::new();
    let trigger = serde_json::json!({"branch":"fixture-delivery","threshold":1,"max_wait_minutes":60,"coverage":"landed_code_review_v1","max_items":20,"retries":0});
    let (runtime, definition) = baselined_delivery_consumer(&fixture, &trigger);
    let name = definition.name.as_str();
    let consumer = consumer_key(runtime.stored(), "auto-task", name).unwrap();
    let store = runtime.stored().sqlite_store().unwrap();

    // Name a tool the registry does not hold. The definition write is refused
    // by the edit path, so the file is changed directly, as an operator would
    // after a plugin was removed.
    let shown = fixture.json(&["auto-task", "show", name, "--json"]);
    let path = PathBuf::from(shown["definition_source"]["path"].as_str().unwrap());
    let mut edited =
        orbit_common::protocol::yaml::parse_auto_task_yaml(&fs::read_to_string(&path).unwrap())
            .unwrap();
    edited.template.required_tools.push(UNREGISTERED.into());
    fs::write(&path, serde_yaml::to_string(&edited).unwrap()).unwrap();

    // Settle a failed active batch: the only state a waiver can apply to. A
    // real batch needs observed commits, so the consumer row is written
    // directly, as the tick fixtures do.
    let fail_active_batch = |batch_id: &str| {
        let mut state = store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .unwrap();
        state.active = Some(BatchAttempt {
            batch: CoverageBatch {
                schema_version: 1,
                id: batch_id.into(),
                consumer: consumer.clone(),
                epoch: state.epoch.clone(),
                repository: state.repository.clone(),
                branch: "fixture-delivery".into(),
                coverage: CoverageClass::LandedCodeReviewV1,
                from_exclusive: state.baseline.clone(),
                through_inclusive: state.observed.clone(),
                commits: vec![],
                deliveries: vec![],
                exclusions: vec![],
                created_at: Utc::now(),
                max_attempts: 1,
                retry_until: Utc::now(),
                security: None,
            },
            input_digest: format!("{batch_id}-input"),
            attempt: 1,
            action_key: format!("{batch_id}-action"),
            action_id: None,
            state: BatchState::Failed,
            reason: Some("fixture failure".into()),
            retry_after: None,
            reissue: None,
        });
        let raw = serde_json::to_string(&state).unwrap();
        runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .with_transaction(|tx| {
                tx.connection()
                    .execute(
                        "UPDATE automation_consumers SET state_json=?1 WHERE consumer=?2",
                        [raw.as_str(), consumer.as_str()],
                    )
                    .map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
                Ok(())
            })
            .unwrap();
    };
    let assert_waived_with_warning = |output: &serde_json::Value, batch_id: &str| {
        let warnings = output["warnings"]
            .as_array()
            .expect("the unregistered tool is reported as a warning");
        assert!(
            warnings.iter().any(|warning| warning
                .as_str()
                .is_some_and(|text| text.contains(UNREGISTERED))),
            "{warnings:?}"
        );
        let waivers = store
            .read()
            .and_then(|snapshot| snapshot.automation().waivers(&consumer, 100))
            .unwrap();
        assert!(
            waivers.iter().any(|waiver| waiver.batch_id == batch_id),
            "the waiver is recorded even though the command reports a warning"
        );
    };

    // CLI: the waiver exits zero and carries the tool problem as a warning.
    // The deferral names the runnable libtest that replays this row natively,
    // as the other deferrals do: a bare `<module>::<test>` with no annotation.
    fail_active_batch("fixture-failed-batch");
    if defer_confined_answer("auto_task_lifecycle_cli::auto_task_lifecycle_and_recovery") {
        return RowOutcome::Deferred;
    }
    let cli = operator_json(
        &fixture,
        &[
            "auto-task",
            "update",
            name,
            "--waive-batch",
            "fixture-failed-batch",
            "--waiver-reason",
            "Fixture waiver",
            "--json",
        ],
    );
    assert_waived_with_warning(&cli, "fixture-failed-batch");

    // MCP adapter, reached through the same tool host: same behaviour.
    fail_active_batch("fixture-failed-batch-mcp");
    let input = serde_json::json!({
        "action": "update",
        "name": name,
        "waive_batch": {"batch_id": "fixture-failed-batch-mcp", "reason": "Fixture waiver"},
    });
    let mcp = operator_json(
        &fixture,
        &[
            "tool",
            "run",
            "orbit.auto_task",
            "--input",
            &input.to_string(),
            "--format",
            "json",
        ],
    );
    assert_waived_with_warning(&mcp, "fixture-failed-batch-mcp");
    RowOutcome::Passed
}

/// Run one git command in the fixture repository, isolated from the caller's
/// configuration, and return its trimmed stdout.
pub(crate) fn git(fixture: &Fixture, args: &[&str]) -> String {
    let result = crate::git_repo::command()
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .current_dir(&fixture.repo)
        .env("HOME", &fixture.home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_CONFIG_GLOBAL")
        .env_remove("GIT_CONFIG_SYSTEM")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "git fixture: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8_lossy(&result.stdout).trim().to_string()
}

// Also re-executed by the decoy regression: avoid opening an in-process runtime
// so the hostile environment reaches only these fixture command builders.
#[test]
#[ignore = "child entry point for the Git authority decoy regression"]
fn fixture_git_commits_and_refs_stay_in_the_fixture() {
    let fixture = Fixture::new();
    fs::write(fixture.repo.join("fixture.txt"), "initial\n").unwrap();
    git(&fixture, &["add", "fixture.txt"]);
    git(&fixture, &["commit", "-m", "Fixture initial"]);
    let initial = git(&fixture, &["rev-parse", "HEAD"]);
    let pin = "refs/fixture/pin";
    git(&fixture, &["update-ref", pin, "HEAD"]);
    assert_eq!(git(&fixture, &["rev-parse", pin]), initial);
    fs::write(fixture.repo.join("fixture.txt"), "updated\n").unwrap();
    git(&fixture, &["commit", "-am", "Fixture update"]);
    assert_ne!(git(&fixture, &["rev-parse", "HEAD"]), initial);
    assert_eq!(git(&fixture, &["show", "HEAD:fixture.txt"]), "updated");
    assert_eq!(git(&fixture, &["rev-parse", pin]), initial);
    assert_eq!(
        git(&fixture, &["for-each-ref", "--format=%(refname)", pin]),
        pin
    );
}

fn auto_task_add_and_schedule_update_reject_retired_integrated_qa_coverage() {
    let fixture = Fixture::new();
    let retired = r#"{"branch":"fixture-delivery","threshold":1,"max_wait_minutes":60,"coverage":"integrated_qa_v1","max_items":20,"retries":0}"#;
    let review = r#"{"branch":"fixture-delivery","threshold":1,"max_wait_minutes":60,"coverage":"landed_code_review_v1","max_items":20,"retries":0}"#;
    fixture
        .command(&[
            "auto-task",
            "add",
            "--name",
            "retired-coverage",
            "--deliveries-landed",
            retired,
            "--title",
            "Must not persist",
            "--json",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "coverage `integrated_qa_v1` is retired",
        ));
    assert!(
        !fixture
            .repo
            .join(".orbit/auto_tasks/retired-coverage.yaml")
            .exists()
    );
    fixture.json(&[
        "auto-task",
        "add",
        "--name",
        "review-coverage",
        "--deliveries-landed",
        review,
        "--title",
        "Review coverage still adds",
        "--json",
    ]);
    fixture
        .command(&[
            "auto-task",
            "update",
            "review-coverage",
            "--deliveries-landed",
            retired,
            "--json",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "coverage `integrated_qa_v1` is retired",
        ));
    let shown = fixture.json(&["auto-task", "show", "review-coverage", "--json"]);
    assert_eq!(
        shown["schedule"]["deliveries_landed"]["coverage"], "landed_code_review_v1",
        "a refused schedule update must leave the review consumer unchanged"
    );
}

/// An enabled delivery auto-task over a disposable `fixture-delivery` branch,
/// baselined by one public evaluation. No landing, obligation, provider
/// process, or action is introduced.
pub(crate) fn baselined_delivery_consumer(
    fixture: &Fixture,
    trigger: &serde_json::Value,
) -> (
    orbit_core::runtime::Run,
    orbit_types::workflow::AutoTaskDefinition,
) {
    use chrono::Utc;
    use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
    use orbit_core::app::automation::evaluate_auto_task;
    use orbit_core::runtime::context::ActorIdentity;

    git(fixture, &["checkout", "-b", "fixture-delivery"]);
    fs::write(fixture.repo.join("fixture.txt"), "baseline\n").unwrap();
    git(fixture, &["add", "fixture.txt"]);
    git(fixture, &["commit", "-m", "Disposable baseline"]);
    fixture.json(&[
        "auto-task",
        "add",
        "--name",
        "fixture-delivery-consumer",
        "--deliveries-landed",
        &trigger.to_string(),
        "--title",
        "Never dispatch in this fixture",
        "--json",
    ]);
    fixture.json(&[
        "auto-task",
        "toggle",
        "fixture-delivery-consumer",
        "on",
        "--json",
    ]);
    let roots = RegisteredRuntimeFactory::resolve_roots_for_cwd(
        &orbit_common::Env::capture(),
        &fixture.repo,
        Some(&fixture.root),
    )
    .unwrap();
    assert!(roots.global_root.starts_with(fixture._temp.path()));
    assert!(roots.shared_root.starts_with(fixture._temp.path()));
    let runtime = orbit_core::runtime::with_actor(
        orbit_cmd::test_support::open_resolved_roots(roots)
            .and_then(orbit_core::composition::Opening::into_run)
            .unwrap(),
        ActorIdentity::human("fixture"),
    );
    let definition =
        orbit_core::app::auto_task::auto_task_show(runtime.base(), "fixture-delivery-consumer")
            .unwrap()
            .unwrap();
    // A configured origin is observed by fetching it. Publish the branch first
    // so the baseline is that remote head rather than a fetch failure.
    publish_origin_if_configured(fixture);
    evaluate_auto_task(&runtime, &definition, false, Utc::now()).unwrap();
    (runtime, definition)
}

/// Mirror `origin` at a bare repo beside the fixture and push `HEAD` there.
///
/// The origin URL is left as configured. Fetch and push follow
/// `url.<bare>.insteadOf`, which is how a GitHub identity stays intact while
/// the objects live on disk.
pub(crate) fn publish_origin_if_configured(fixture: &Fixture) {
    let remotes = git(fixture, &["remote"]);
    if !remotes.split_whitespace().any(|name| name == "origin") {
        return;
    }
    let url = git(fixture, &["config", "--get", "remote.origin.url"]);
    let bare = fixture.repo.with_file_name("origin.git");
    let bare_path = bare.display().to_string();
    if !bare.join("HEAD").exists() {
        git(fixture, &["init", "--bare", "-q", &bare_path]);
    }
    let branch = git(fixture, &["branch", "--show-current"]);
    git(
        fixture,
        &[
            "--git-dir",
            &bare_path,
            "symbolic-ref",
            "HEAD",
            &format!("refs/heads/{branch}"),
        ],
    );
    let key = format!("url.{bare_path}.insteadOf");
    git(fixture, &["config", &key, &url]);
    git(
        fixture,
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")],
    );
}

/// Keep the bare origin's HEAD on a different branch so it permits deletion
/// of the watched branch in lifecycle fixtures.
fn move_origin_head_off_branch(fixture: &Fixture) {
    let bare = fixture.repo.with_file_name("origin.git");
    let bare_path = bare.display().to_string();
    git(
        fixture,
        &["push", "-q", "origin", "HEAD:refs/heads/fixture-keep"],
    );
    git(
        fixture,
        &[
            "--git-dir",
            &bare_path,
            "symbolic-ref",
            "HEAD",
            "refs/heads/fixture-keep",
        ],
    );
}

#[test]
fn doctor_scans_all_consumer_pages_and_warns_on_a_later_read_failure() {
    use orbit_core::app::automation::{consumer_key, stalled_consumers};
    use orbit_types::workflow::automation::recovery::AutomationStall;

    // Runtime writes, as well as CLI writes, belong in an isolated child.
    const TEST: &str = "auto_task_lifecycle_cli::doctor_scans_all_consumer_pages_and_warns_on_a_later_read_failure";
    const CHILD: &str = "ORBIT_TEST_CONSUMER_SCAN_CHILD";
    if std::env::var(CHILD).ok().as_deref() != Some(TEST) {
        let home = tempfile::tempdir().unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        orbit_common::test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD, TEST)
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .current_dir(home.path());
        let output = orbit_common::test_env::run_child_test(&mut command, TEST, home.path());
        orbit_common::test_env::assert_child_test_passed(
            TEST,
            output.status,
            &output.stdout,
            &output.stderr,
        );
        return;
    }

    let fixture = Fixture::new();
    let trigger = serde_json::json!({"branch":"fixture-delivery","threshold":1,"max_wait_minutes":60,"coverage":"landed_code_review_v1","max_items":20,"retries":0});
    let (runtime, definition) = baselined_delivery_consumer(&fixture, &trigger);
    let consumer = consumer_key(runtime.stored(), "auto-task", &definition.name).unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    let baseline = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))
        .unwrap()
        .unwrap();
    let doctor_row = || {
        let output = fixture.command(&["doctor", "--json"]).output().unwrap();
        let rows: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["check"] == "automation-consumers")
            .cloned()
            .unwrap()
    };

    // The original consumer sorts after these 200 healthy states.
    for index in 0..200 {
        let mut healthy = baseline.clone();
        healthy.consumer =
            consumer_key(runtime.stored(), "auto-task", &format!("aaa-{index:03}")).unwrap();
        assert!(
            store
                .write(
                    |tx| orbit_core::test_support::automation_checkpoint::initialize(tx, &healthy)
                )
                .unwrap()
        );
    }
    assert!(stalled_consumers(runtime.stored()).unwrap().is_empty());
    assert_eq!(doctor_row()["status"], "ok");

    let mut stalled = baseline.clone();
    stalled.generation += 1;
    stalled.stall = Some(AutomationStall {
        reason: "history_diverged".into(),
        since: chrono::Utc::now(),
        escalated_at: None,
        friction_id: None,
        divergence: None,
        crew_hold: None,
    });
    assert!(
        store
            .write(|tx| orbit_core::test_support::automation_checkpoint::stall(
                tx, &baseline, &stalled
            ))
            .unwrap()
    );
    let listed = stalled_consumers(runtime.stored()).unwrap();
    assert_eq!(
        listed.len(),
        1,
        "a stall beyond two full pages must be listed"
    );
    assert_eq!(listed[0].consumer, consumer);
    let row = doctor_row();
    assert_eq!(row["status"], "warning");
    assert!(row["message"].as_str().unwrap().contains(&definition.name));

    // A malformed later page must fail the scan rather than return the
    // healthy prefix or a partial list of stalls.
    let conn = rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
    assert_eq!(
        conn.execute(
            "UPDATE automation_consumers SET state_json='invalid JSON' WHERE consumer=?1",
            [&consumer],
        )
        .unwrap(),
        1
    );
    let error = stalled_consumers(runtime.stored()).unwrap_err().to_string();
    let row = doctor_row();
    assert_eq!(row["status"], "warning");
    assert!(row["message"].as_str().unwrap().contains(&error));
}

/// A review task that closed without accepted coverage once left its consumer
/// `admitted` forever: reset and recover refused it as executing and nothing
/// reported it. Its task being terminal is what makes it not executing.
fn auto_task_cli_reset_recover_and_doctor_treat_a_closed_action_as_settled() -> bool {
    use chrono::Utc;
    use orbit_core::app::automation::consumer_key;
    use orbit_types::workflow::automation::{
        BatchAttempt, BatchState, CoverageBatch, SourceRevision,
    };

    let fixture = Fixture::new();
    let trigger = serde_json::json!({"branch":"fixture-delivery","threshold":1,"max_wait_minutes":60,"coverage":"landed_code_review_v1","max_items":20,"retries":1});
    let (runtime, definition) = baselined_delivery_consumer(&fixture, &trigger);
    let consumer = consumer_key(runtime.stored(), "auto-task", &definition.name).unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    let baselined = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))
        .unwrap()
        .unwrap();

    // One landed commit, frozen into a batch and admitted to a review task.
    fs::write(fixture.repo.join("fixture.txt"), "landed\n").unwrap();
    git(&fixture, &["commit", "-am", "Disposable landing"]);
    let landed = SourceRevision {
        commit: git(&fixture, &["rev-parse", "HEAD"]),
        tree: git(&fixture, &["rev-parse", "HEAD^{tree}"]),
    };
    let review = fixture.json(&[
        "task",
        "add",
        "--title",
        "Review the frozen batch",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Attach coverage evidence",
        "--json",
    ]);
    let action_id = review["id"].as_str().unwrap().to_string();
    let now = Utc::now();
    let batch = CoverageBatch {
        schema_version: 1,
        id: "fixture-batch".into(),
        consumer: consumer.clone(),
        epoch: baselined.epoch.clone(),
        repository: baselined.repository.clone(),
        branch: baselined.branch.clone(),
        coverage: baselined.trigger.as_ref().unwrap().coverage,
        from_exclusive: baselined.covered.clone(),
        through_inclusive: landed.clone(),
        commits: vec![landed.commit.clone()],
        deliveries: vec![],
        exclusions: vec![],
        created_at: now,
        max_attempts: 2,
        retry_until: now + chrono::Duration::hours(24),
        security: None,
    };
    let mut admitted = baselined.clone();
    admitted.generation += 1;
    admitted.observed = landed;
    admitted.pending_commits = batch.commits.clone();
    admitted.active = Some(BatchAttempt {
        action_key: "automation:fixture-batch:1".into(),
        batch,
        input_digest: "fixture-input".into(),
        attempt: 1,
        action_id: Some(action_id.clone()),
        state: BatchState::Admitted,
        reason: None,
        retry_after: None,
        reissue: None,
    });
    assert!(
        store
            .write(
                |tx| orbit_core::test_support::automation_checkpoint::commit_state(
                    tx, &baselined, &admitted, None
                )
            )
            .unwrap()
    );

    let doctor_row = || {
        let output = fixture.command(&["doctor", "--json"]).output().unwrap();
        let rows: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["check"] == "automation-consumers")
            .cloned()
            .unwrap()
    };

    // While the task is open its executor may still submit evidence.
    let preview = operator_json(
        &fixture,
        &["auto-task", "reset", &definition.name, "--json"],
    );
    assert!(
        preview["refusals"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("action_executing"))
    );
    assert!(
        !doctor_row()["message"].as_str().unwrap().contains("wedged"),
        "an open action is not wedged"
    );

    if crate::confined_answer::defer_confined_answer(
        "auto_task_lifecycle_cli::retired_coverage_and_closed_actions",
    ) {
        return false;
    }

    fixture.json_as_operator(&[
        "task", "update", &action_id, "--status", "rejected", "--force", "--json",
    ]);

    let row = doctor_row();
    assert_eq!(row["status"], "warning");
    let message = row["message"].as_str().unwrap();
    assert!(
        message.contains("wedged") && message.contains(&definition.name),
        "{message}"
    );

    let recover = fixture.json(&["auto-task", "recover", &definition.name, "--json"]);
    assert_eq!(recover["reason"], "needs_attention");
    assert_eq!(recover["action"]["reissuable"], true);
    assert!(
        !recover["refusals"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("active_execution"))
    );

    let reset = operator_json(
        &fixture,
        &[
            "auto-task",
            "reset",
            &definition.name,
            "--reason",
            "The review task closed without coverage evidence",
            "--json",
        ],
    );
    assert_eq!(reset["applied"], true);
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .is_none()
    );

    // Recreate the closed action's checkpoint, then deterministically admit a
    // live replacement after Core's liveness probe and before reset applies.
    // This exercises the public runtime boundary including real retained refs.
    assert!(
        store
            .write(|tx| orbit_core::test_support::automation_checkpoint::initialize(tx, &baselined))
            .unwrap()
    );
    assert!(
        store
            .write(
                |tx| orbit_core::test_support::automation_checkpoint::commit_state(
                    tx, &baselined, &admitted, None
                )
            )
            .unwrap()
    );
    let live = fixture.json(&[
        "task",
        "add",
        "--title",
        "Live replacement review",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Attach coverage evidence",
        "--json",
    ]);
    let mut replacement = admitted.clone();
    replacement.generation += 1;
    let active = replacement.active.as_mut().unwrap();
    active.attempt += 1;
    active.action_key = format!("automation:{}:{}", active.batch.id, active.attempt);
    active.action_id = Some(live["id"].as_str().unwrap().to_string());
    let pin = format!(
        "refs/orbit/automation/{}/fixture-batch/through",
        orbit_common::security::release::sha256_hex(consumer.as_bytes()),
    );
    git(&fixture, &["update-ref", &pin, "HEAD"]);
    let pinned = git(&fixture, &["rev-parse", &pin]);
    let history = store
        .read()
        .and_then(|snapshot| snapshot.automation().recoveries(&consumer, 10))
        .unwrap();
    let request = orbit_types::workflow::automation::recovery::ResetRequest {
        reason: "discard the closed review's debt".into(),
        force: false,
    };
    let error = orbit_core::test_support::with_reset_probe_hook(
        {
            let store = store.clone();
            let previous = admitted.clone();
            let next = replacement.clone();
            move || {
                assert!(
                    store
                        .write(
                            |tx| orbit_core::test_support::automation_checkpoint::commit_state(
                                tx, &previous, &next, None
                            )
                        )
                        .unwrap()
                )
            }
        },
        || {
            orbit_core::app::automation::reset_auto_task(
                &runtime,
                &definition,
                &request,
                Utc::now(),
            )
        },
    )
    .expect_err("a live replacement cannot inherit the closed review's terminal proof");
    assert!(
        error.to_string().contains("concurrent_evaluation"),
        "{error}"
    );
    assert_eq!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap(),
        Some(replacement)
    );
    assert_eq!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().recoveries(&consumer, 10))
            .unwrap(),
        history
    );
    assert_eq!(git(&fixture, &["rev-parse", &pin]), pinned);

    let preview = operator_json(
        &fixture,
        &["auto-task", "reset", &definition.name, "--json"],
    );
    assert!(
        preview["refusals"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("action_executing"))
    );
    let forced = operator_json(
        &fixture,
        &[
            "auto-task",
            "reset",
            &definition.name,
            "--force",
            "--reason",
            "Explicitly abandon the live replacement",
            "--json",
        ],
    );
    assert_eq!(forced["applied"], true);
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().recoveries(&consumer, 10))
            .unwrap()
            .len(),
        history.len() + 1
    );
    assert!(git(&fixture, &["for-each-ref", "--format=%(refname)", &pin]).is_empty());
    true
}

/// The auto-task defaults seeded into every workspace stay inert, declare a
/// complexity, render the workspace's own base branch, and instruct only tool
/// calls and run reads an agent can make without side effects.
#[test]
fn seeded_auto_task_defaults_are_inert_portable_and_name_only_callable_tools() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let root = temp.path().join("state");
    let fixture = Fixture {
        _temp: temp,
        home,
        repo,
        root,
    };
    fs::create_dir_all(&fixture.home).unwrap();
    fs::create_dir_all(&fixture.repo).unwrap();
    let output = crate::git_repo::command()
        .args(["init", "--quiet"])
        .current_dir(&fixture.repo)
        .output()
        .unwrap();
    assert!(output.status.success());
    fixture
        .command(&[
            "init",
            "--non-interactive",
            "--machine-name",
            "shipped-qa",
            "--task-prefix",
            "SQ",
        ])
        .assert()
        .success();
    // A base branch no shipped asset could name by accident.
    fixture
        .command(&[
            "workspace",
            "init",
            "--name",
            "shipped-qa",
            "--base-branch",
            "trunk",
        ])
        .assert()
        .success();

    let tools: BTreeSet<String> = fixture
        .json(&["tool", "list", "--json"])
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect();
    let listed = fixture.json(&["auto-task", "list", "--format", "json"]);
    let names: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|definition| definition["name"].as_str().unwrap())
        .collect();
    assert!(!names.is_empty(), "workspace init must seed the defaults");

    let (mut deliveries, mut preconditions, mut tool_calls, mut run_reads) = (0, 0, 0, 0);
    for name in names {
        let definition = fixture.json(&["auto-task", "show", name, "--json"]);
        // No shipped default seeds enabled.
        assert_eq!(
            definition["enabled"], false,
            "[ORB-10549] seeding must not opt the workspace into {name}"
        );
        assert!(
            definition["template"]["complexity"].is_string(),
            "[ORB-12463] {name} must declare an explicit complexity"
        );
        if let Some(delivery) = definition["schedule"].get("deliveries_landed") {
            assert_eq!(
                delivery["branch"], "trunk",
                "{name} watches the base branch"
            );
            deliveries += 1;
        }
        if let Some(precondition) = definition
            .get("skip_if_unchanged")
            .filter(|value| !value.is_null())
        {
            assert_eq!(
                precondition["ref"], "trunk",
                "[ORB-12698] {name} compares the workspace's own base branch"
            );
            preconditions += 1;
        }

        let yaml =
            fs::read_to_string(definition["definition_source"]["path"].as_str().unwrap()).unwrap();
        for tool in tool_run_mentions(&yaml) {
            assert!(
                tools.contains(&tool),
                "[ORB-12248] {name} instructs `orbit tool run {tool}`, which `orbit tool list` \
                 does not offer"
            );
            tool_calls += 1;
        }
        for command in yaml.split('`').skip(1).step_by(2) {
            let mut words = command.split_whitespace();
            if words.next() == Some("orbit")
                && words.next() == Some("run")
                && matches!(words.next(), Some("history" | "show" | "logs" | "events"))
            {
                assert!(
                    words.any(|arg| arg == "--no-reconcile"),
                    "[ORB-12943] {name} names a run read that can reconcile stale runs: {command}"
                );
                run_reads += 1;
            }
        }
    }
    assert!(
        deliveries > 0 && preconditions > 0 && tool_calls > 0 && run_reads > 0,
        "the seeded defaults must exercise every check: {deliveries} deliveries, \
         {preconditions} preconditions, {tool_calls} tool calls, {run_reads} run reads"
    );
}

/// Every tool name immediately following an `orbit tool run ` mention.
fn tool_run_mentions(text: &str) -> Vec<String> {
    const MARKER: &str = "orbit tool run ";
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(index) = rest.find(MARKER) {
        let after = &rest[index + MARKER.len()..];
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_'))
            .unwrap_or(after.len());
        names.push(after[..end].to_string());
        rest = &after[end..];
    }
    names
}

/// Every frozen review delivery once carried empty `task_ids`, so a reviewer
/// could attribute a finding only from merge-commit text. A PR landing now
/// names the tasks whose landing record holds the PR — one task, every member
/// of a bundle — and a PR no task records says so explicitly.
#[cfg(unix)]
#[test]
fn provider_landings_carry_the_tasks_that_recorded_the_pull_request() {
    use std::os::unix::fs::PermissionsExt;

    const TEST: &str =
        "auto_task_lifecycle_cli::provider_landings_carry_the_tasks_that_recorded_the_pull_request";
    const CHILD: &str = "ORBIT_TEST_DELIVERY_ATTRIBUTION_CHILD";
    if std::env::var(CHILD).ok().as_deref() != Some(TEST) {
        let home = tempfile::tempdir().unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        orbit_common::test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD, TEST)
            // Attribution requires every stubbed lookup, independent of the
            // shared host's two-second command budget.
            .env(orbit_core::test_support::SOURCE_ELAPSED_ENV, "0")
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .current_dir(home.path());
        let output = orbit_common::test_env::run_child_test(&mut command, TEST, home.path());
        orbit_common::test_env::assert_child_test_passed(
            TEST,
            output.status,
            &output.stdout,
            &output.stderr,
        );
        return;
    }

    const REPOSITORY: &str = "fixture-owner/fixture-repo";
    let fixture = Fixture::new();
    git(
        &fixture,
        &[
            "remote",
            "add",
            "origin",
            &format!("https://github.com/{REPOSITORY}.git"),
        ],
    );
    let trigger = serde_json::json!({"branch":"fixture-delivery","threshold":1,"max_wait_minutes":60,"coverage":"landed_code_review_v1","max_items":20,"retries":0});
    let (_runtime, definition) = baselined_delivery_consumer(&fixture, &trigger);

    // Promotion stamps the PR on every task it delivers.
    let task = |title: &str, pr: u64| {
        fixture.json(&[
            "task",
            "add",
            "--title",
            title,
            "--complexity",
            "low",
            "--acceptance-criteria",
            "Lands through a pull request",
            "--ref",
            &format!("github-pr:{pr}"),
            "--json",
        ])["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let single = task("Single-task delivery", 7);
    let mut bundle = vec![task("Bundle member one", 8), task("Bundle member two", 8)];
    bundle.sort();

    // Each PR squash-merges as one first-parent commit; the stand-in `gh`
    // answers the provider's commit-to-PR lookup from these records.
    let bin = fixture._temp.path().join("bin");
    let pulls = bin.join("pulls");
    fs::create_dir_all(&pulls).unwrap();
    for pr in [7_u64, 8, 9] {
        fs::write(
            fixture.repo.join("fixture.txt"),
            format!("landed by #{pr}\n"),
        )
        .unwrap();
        git(&fixture, &["commit", "-am", &format!("Squash-merge #{pr}")]);
        let sha = git(&fixture, &["rev-parse", "HEAD"]);
        let response = serde_json::json!([{
            "number": pr,
            "html_url": format!("https://github.com/{REPOSITORY}/pull/{pr}"),
            "merge_commit_sha": sha,
            "merged_at": "2026-10-04T00:00:00Z",
            "base": {"ref": "fixture-delivery", "repo": {"full_name": REPOSITORY}},
        }]);
        fs::write(pulls.join(format!("{sha}.json")), response.to_string()).unwrap();
    }
    let gh = bin.join("gh");
    fs::write(
        &gh,
        "#!/bin/sh\nsha=${2#*/commits/}\nexec cat \"$(dirname \"$0\")/pulls/${sha%%/*}.json\"\n",
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    publish_origin_if_configured(&fixture);
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();

    let output = fixture
        .command(&["auto-task", "show", &definition.name, "--preview", "--json"])
        .env("PATH", path)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let shown: serde_json::Value = serde_json::from_slice(&output).unwrap();
    let pending = shown["automation"]["state"]["pending"]
        .as_array()
        .unwrap_or_else(|| panic!("no pending deliveries: {shown}"));
    let delivery = |pr: u64| {
        let key = format!("pr:{REPOSITORY}:fixture-delivery:{pr}");
        pending
            .iter()
            .find(|delivery| delivery["key"] == key.as_str())
            .unwrap_or_else(|| panic!("no delivery {key}: {shown}"))
    };

    assert_eq!(delivery(7)["task_ids"], serde_json::json!([single]));
    assert!(delivery(7).get("unattributed").is_none());
    assert_eq!(
        delivery(8)["task_ids"],
        serde_json::json!(bundle),
        "a bundle's delivery lists every member task"
    );
    assert_eq!(delivery(9)["task_ids"], serde_json::json!([]));
    assert_eq!(
        delivery(9)["unattributed"],
        orbit_types::workflow::automation::UNATTRIBUTED_NO_LANDING_TASK
    );
}

#[test]
fn auto_task_lifecycle_and_recovery() {
    if crate::isolated_test::run_in_child(
        "auto_task_lifecycle_cli::auto_task_lifecycle_and_recovery",
    ) {
        return;
    }
    for (name, check) in [
        (
            "auto_task_cli_update_preserves_explicit_empty_text_arguments",
            auto_task_cli_update_preserves_explicit_empty_text_arguments as fn() -> RowOutcome,
        ),
        (
            "auto_task_cli_delete_opt_out_restore_and_open_task_refusals_persist",
            auto_task_cli_delete_opt_out_restore_and_open_task_refusals_persist
                as fn() -> RowOutcome,
        ),
        (
            "auto_task_cli_recovery_and_reset_preview_preserve_then_audit_consumer_changes",
            auto_task_cli_recovery_and_reset_preview_preserve_then_audit_consumer_changes
                as fn() -> RowOutcome,
        ),
        (
            "auto_task_cli_reset_and_forced_delete_work_when_origin_branch_is_missing",
            auto_task_cli_reset_and_forced_delete_work_when_origin_branch_is_missing
                as fn() -> RowOutcome,
        ),
        (
            "auto_task_cli_delete_failing_after_consumer_reset_keeps_definition_and_cursor",
            auto_task_cli_delete_failing_after_consumer_reset_keeps_definition_and_cursor
                as fn() -> RowOutcome,
        ),
        (
            "auto_task_waive_batch_reports_an_unregistered_required_tool_as_a_warning",
            auto_task_waive_batch_reports_an_unregistered_required_tool_as_a_warning
                as fn() -> RowOutcome,
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        match check() {
            RowOutcome::Passed => orbit_common::test_env::record_scenario_pass(name),
            RowOutcome::Deferred => {}
        }
    }
}

#[test]
fn retired_coverage_and_closed_actions() {
    if crate::isolated_test::run_in_child(
        "auto_task_lifecycle_cli::retired_coverage_and_closed_actions",
    ) {
        return;
    }
    for (name, check) in [
        (
            "auto_task_add_and_schedule_update_reject_retired_integrated_qa_coverage",
            (|| {
                auto_task_add_and_schedule_update_reject_retired_integrated_qa_coverage();
                true
            }) as fn() -> bool,
        ),
        (
            "auto_task_cli_reset_recover_and_doctor_treat_a_closed_action_as_settled",
            auto_task_cli_reset_recover_and_doctor_treat_a_closed_action_as_settled as fn() -> bool,
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        if check() {
            orbit_common::test_env::record_scenario_pass(name);
        }
    }
}
