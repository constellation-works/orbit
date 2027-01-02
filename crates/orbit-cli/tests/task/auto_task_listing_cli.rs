//! Every auto-task listing reports one decision: the CLI table and records,
//! MCP `orbit.auto_task` action `list` and its bounded view agree on whether a
//! definition fires here and why not.

use chrono::{Duration, Utc};
use orbit_core::app::auto_task::AutoTaskAddParams;
use orbit_core::app::automation::{consumer_key, evaluate_auto_task};
use orbit_core::app::task;
use orbit_types::task::{TaskPriority, TaskStatus, TaskType};
use orbit_types::workflow::automation::{AcceptedCoverage, BatchState};
use orbit_types::workflow::{AutoTaskSchedule, AutoTaskTemplate, DedupePolicy};
use serde_json::{Value, json};
use std::fs;

use crate::auto_task_lifecycle_cli::git;
use crate::isolated_cli_fixture::Fixture;
use crate::review_after_landing_cli::{
    commit, enable_review_crew, in_isolated_child, land_and_evaluate, open_runtime, retarget,
    toggle, trigger,
};

const CONSUMER: &str = "delivery-code-review";

fn named<'a>(rows: &'a Value, name: &str) -> &'a Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("{name} is listed: {rows}"))
}

/// The bounded view is an operator surface.
fn bounded(fixture: &Fixture) -> Value {
    let input =
        json!({"action": "list", "view":"bounded","workspace":"audit-qa","limit":50}).to_string();
    let output = fixture
        .command(&["tool", "run", "orbit.auto_task", "--input", &input])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&output).unwrap()
}

/// [ORB-19112] Plain agent-capability listing exposes only the latest
/// scheduler fire or skip, with the minted task's current status.
#[test]
fn listing_reports_last_fire_outcomes_from_scheduler_cursors() {
    const TEST: &str =
        "auto_task_listing_cli::listing_reports_last_fire_outcomes_from_scheduler_cursors";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = Fixture::new();
    let runtime = open_runtime(&fixture);
    for name in ["fired", "skipped", "never"] {
        orbit_core::app::auto_task::auto_task_add(
            &runtime,
            AutoTaskAddParams {
                name: name.into(),
                description: "last fire listing fixture".into(),
                schedule: AutoTaskSchedule::every_minutes(60),
                template: AutoTaskTemplate {
                    title: format!("Last fire {name}"),
                    description: "Last fire listing fixture".into(),
                    acceptance_criteria: vec![],
                    task_type: TaskType::Chore,
                    tags: vec![],
                    required_tools: vec![],
                    context_files: vec![],
                    priority: TaskPriority::Medium,
                    complexity: None,
                    crew: None,
                    status: TaskStatus::Backlog,
                },
                dedupe: DedupePolicy::Always,
            },
        )
        .unwrap();
    }
    let task = orbit_core::app::auto_task::auto_task_mint(&runtime, "fired").unwrap();
    let task_id = task.id.to_string();
    let cursor_path =
        orbit_core::app::auto_task::cursor_state_path(&runtime.base().paths().state_dir);
    let baseline_at = (Utc::now() - Duration::hours(2)).to_rfc3339();
    let fired_at = (Utc::now() - Duration::hours(1)).to_rfc3339();
    let skipped_at = Utc::now().to_rfc3339();
    fs::create_dir_all(cursor_path.parent().unwrap()).unwrap();
    fs::write(
        cursor_path,
        json!({"definitions": {
            "fired": {
                "baseline_at": baseline_at,
                "last_slot": fired_at,
                "last_fired_at": fired_at,
                "last_task_id": task_id,
            },
            "skipped": {
                "baseline_at": baseline_at,
                "last_skip": {
                    "at": skipped_at,
                    "slot": skipped_at,
                    "reason": "no_blocked_candidates",
                },
            },
            "never": {"baseline_at": baseline_at},
        }})
        .to_string(),
    )
    .unwrap();

    let rows = orbit_core::adapter::tool_execution::run_tool_as_human(
        &runtime,
        "orbit.auto_task",
        json!({"action": "list"}),
    )
    .unwrap();
    let fired = named(&rows, "fired");
    assert_eq!(
        fired["last_fire"],
        json!({
            "kind": "fired",
            "at": fired_at,
            "task_id": task.id,
            "task_status": task.status,
        }),
        "the fired task's current status is read by id"
    );
    let skipped = named(&rows, "skipped");
    assert_eq!(
        skipped["last_fire"],
        json!({
            "kind": "skipped",
            "at": skipped_at,
            "skip_reason": "no_blocked_candidates",
        })
    );
    assert!(named(&rows, "never")["last_fire"].is_null());
    for row in [fired, skipped] {
        assert!(row.get("run_id").is_none(), "{row}");
        assert!(row.get("logs").is_none(), "{row}");
        assert!(row.get("step_output").is_none(), "{row}");
    }
}

/// [ORB-19122] A delivery schedule never writes the time cursor, so its
/// `last_fire` comes from scheduler-owned automation records: the task a
/// real delivery admission minted, not `null`, and not a stale interval-era
/// cursor left behind when the definition was retargeted to deliveries.
#[test]
fn listing_reports_last_fire_from_a_delivery_admission() {
    const TEST: &str = "auto_task_listing_cli::listing_reports_last_fire_from_a_delivery_admission";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = Fixture::new();
    enable_review_crew(&fixture);
    git(&fixture, &["checkout", "-b", "fixture-delivery"]);
    commit(&fixture, "baseline\n");
    retarget(&fixture, &trigger());
    toggle(&fixture, "on");
    let runtime = open_runtime(&fixture);

    // A stale interval-era cursor naming another definition's task.
    orbit_core::app::auto_task::auto_task_add(
        &runtime,
        AutoTaskAddParams {
            name: "stale-source".into(),
            description: "stale cursor fixture".into(),
            schedule: AutoTaskSchedule::every_minutes(60),
            template: AutoTaskTemplate {
                title: "Stale source".into(),
                description: "Stale cursor fixture".into(),
                acceptance_criteria: vec![],
                task_type: TaskType::Chore,
                tags: vec![],
                required_tools: vec![],
                context_files: vec![],
                priority: TaskPriority::Medium,
                complexity: None,
                crew: None,
                status: TaskStatus::Backlog,
            },
            dedupe: DedupePolicy::Always,
        },
    )
    .unwrap();
    let stale_task = orbit_core::app::auto_task::auto_task_mint(&runtime, "stale-source").unwrap();
    let cursor_path =
        orbit_core::app::auto_task::cursor_state_path(&runtime.base().paths().state_dir);
    let baseline_at = (Utc::now() - Duration::hours(3)).to_rfc3339();
    let stale_at = (Utc::now() - Duration::hours(2)).to_rfc3339();
    fs::create_dir_all(cursor_path.parent().unwrap()).unwrap();
    fs::write(
        &cursor_path,
        json!({"definitions": {
            CONSUMER: {
                "baseline_at": baseline_at,
                "last_fired_at": stale_at,
                "last_task_id": stale_task.id,
            },
        }})
        .to_string(),
    )
    .unwrap();

    let rows = orbit_core::adapter::tool_execution::run_tool_as_human(
        &runtime,
        "orbit.auto_task",
        json!({"action": "list"}),
    )
    .unwrap();
    assert!(
        named(&rows, CONSUMER)["last_fire"].is_null(),
        "a delivery definition that has not fired ignores its stale time cursor: {rows}"
    );

    let older_id = land_and_evaluate(&fixture, &runtime, "older delivery\n")
        .expect("the first delivery mints a review task");
    let definition = orbit_core::app::auto_task::auto_task_show(runtime.base(), CONSUMER)
        .unwrap()
        .unwrap();
    let key = consumer_key(runtime.stored(), "auto-task", CONSUMER).unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    let state = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&key))
        .unwrap()
        .unwrap();
    let active = state.active.as_ref().unwrap();
    let mut next = state.clone();
    next.generation += 1;
    next.covered = active.batch.through_inclusive.clone();
    next.pending_commits.drain(..active.batch.commits.len());
    next.pending.retain(|delivery| {
        !delivery
            .commits
            .iter()
            .all(|sha| active.batch.commits.contains(sha))
    });
    next.waived.retain(|delivery| {
        !delivery
            .commits
            .iter()
            .all(|sha| active.batch.commits.contains(sha))
    });
    next.excluded.retain(|excluded| {
        !excluded
            .delivery
            .commits
            .iter()
            .all(|sha| active.batch.commits.contains(sha))
    });
    next.active = None;
    let evidence = b"fixture evidence".to_vec();
    let receipt = AcceptedCoverage {
        batch_id: active.batch.id.clone(),
        action_id: older_id.clone(),
        input_digest: active.input_digest.clone(),
        evidence_digest: orbit_common::security::release::sha256_hex(&evidence),
        evidence,
        evidence_reference: "fixture".into(),
        submitted_by: "fixture".into(),
        accepted_at: Utc::now() - Duration::hours(1),
    };
    assert!(
        store
            .write(
                |tx| orbit_core::test_support::automation_checkpoint::commit_state(
                    tx,
                    &state,
                    &next,
                    Some(&receipt)
                )
            )
            .unwrap()
    );
    if crate::confined_answer::defer_confined_answer(
        "auto_task_listing_cli::listing_reports_last_fire_from_a_delivery_admission",
    ) {
        return;
    }

    fixture.json_as_operator(&[
        "task", "update", &older_id, "--status", "rejected", "--force", "--json",
    ]);
    let minted_id = land_and_evaluate(&fixture, &runtime, "landed delivery\n")
        .expect("the next delivery mints a review task");
    assert_ne!(minted_id, stale_task.id.to_string());
    let minted = task::get_task(runtime.stored(), &minted_id).unwrap();

    let rows = orbit_core::adapter::tool_execution::run_tool_as_human(
        &runtime,
        "orbit.auto_task",
        json!({"action": "list"}),
    )
    .unwrap();
    let consumer = named(&rows, CONSUMER);
    assert_eq!(
        consumer["last_fire"],
        json!({
            "kind": "fired",
            "at": minted.created_at,
            "task_id": minted.id,
            "task_status": minted.status,
        }),
        "the delivery fire reports its minted task and current status: {consumer}"
    );
    fixture.json_as_operator(&[
        "task", "update", &minted_id, "--status", "rejected", "--force", "--json",
    ]);
    let now = Utc::now();
    evaluate_auto_task(&runtime, &definition, false, now).unwrap();
    let active = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&key))
        .unwrap()
        .unwrap()
        .active
        .unwrap();
    assert_eq!(active.state, BatchState::Claimed);
    assert_eq!(active.attempt, 2);
    assert!(active.action_id.is_none());
    let retry_at = active.retry_after.unwrap();
    assert!(retry_at > now);
    let closed = task::get_task(runtime.stored(), &minted_id).unwrap();
    let rows = orbit_core::adapter::tool_execution::run_tool_as_human(
        &runtime,
        "orbit.auto_task",
        json!({"action": "list"}),
    )
    .unwrap();
    assert_eq!(
        named(&rows, CONSUMER)["last_fire"],
        json!({
            "kind": "fired", "at": minted.created_at, "task_id": minted.id,
            "task_status": closed.status,
        }),
        "the closed task remains visible during backoff despite an older receipt"
    );
    evaluate_auto_task(
        &runtime,
        &definition,
        false,
        retry_at + Duration::seconds(1),
    )
    .unwrap();
    let retry_id = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&key))
        .unwrap()
        .unwrap()
        .active
        .unwrap()
        .action_id
        .unwrap();
    assert_ne!(retry_id, minted_id);
    let retry = task::get_task(runtime.stored(), &retry_id).unwrap();
    let rows = orbit_core::adapter::tool_execution::run_tool_as_human(
        &runtime,
        "orbit.auto_task",
        json!({"action": "list"}),
    )
    .unwrap();
    assert_eq!(
        named(&rows, CONSUMER)["last_fire"],
        json!({
            "kind": "fired", "at": retry.created_at, "task_id": retry.id,
            "task_status": retry.status,
        })
    );

    let last_fire = consumer["last_fire"].as_object().unwrap();
    assert_eq!(last_fire.len(), 4, "{last_fire:?}");
    for key in ["run_id", "logs", "step_output"] {
        assert!(consumer.get(key).is_none(), "{consumer}");
        assert!(last_fire.get(key).is_none(), "{last_fire:?}");
    }
}

/// [ORB-12867] An enabled delivery definition another machine owns never
/// fires here. The CLI already said so; MCP and its bounded view now report
/// the same reason and a non-live state instead of looking live.
#[test]
fn every_listing_reports_a_delivery_definition_owned_elsewhere_as_skipped() {
    const TEST: &str = "auto_task_listing_cli::every_listing_reports_a_delivery_definition_owned_elsewhere_as_skipped";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = Fixture::new();
    git(&fixture, &["checkout", "-b", "fixture-delivery"]);
    commit(&fixture, "baseline\n");
    let mut elsewhere = trigger();
    elsewhere["owner_machine"] = json!("hm_elsewhere");
    retarget(&fixture, &elsewhere);
    toggle(&fixture, "on");

    let records = fixture.json(&["auto-task", "list", "--format", "json"]);
    let record = named(&records, CONSUMER);
    let reason = record["skipped_reason"]
        .as_str()
        .unwrap_or_else(|| panic!("an unadmittable definition names why: {record}"));
    assert!(reason.contains("hm_elsewhere"), "{reason}");
    assert_eq!(record["plugin_inactive"], false, "{record}");
    assert_eq!(record["effective_enabled"], true, "{record}");

    let table = fixture
        .command(&["auto-task", "list", "--format", "plain"])
        .assert()
        .success();
    let output = table.get_output();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let row = stdout
        .lines()
        .find(|line| line.starts_with(CONSUMER))
        .unwrap_or_else(|| panic!("{stdout}"));
    assert_eq!(row.split('\t').nth(1), Some("skipped"), "{row}");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains(&format!("skipped [{CONSUMER}]: {reason}")),
        "the skip notice keeps its wording on stderr: {output:?}"
    );

    let runtime = open_runtime(&fixture);
    let plain = orbit_core::adapter::tool_execution::run_tool_as_human(
        &runtime,
        "orbit.auto_task",
        json!({"action": "list"}),
    )
    .unwrap();
    let listed = named(&plain, CONSUMER);
    assert_eq!(listed["skipped_reason"], reason, "{listed}");
    assert_eq!(listed["effective_enabled"], true, "{listed}");
    assert!(listed.get("plugin_inactive").is_none(), "{listed}");

    let page = bounded(&fixture);
    let item = named(&page["items"], CONSUMER);
    assert_eq!(item["state"], "unavailable", "{item}");
    assert_eq!(item["skip_reason"], reason, "{item}");
    assert!(item["next_due"].is_null(), "{item}");
}

/// The bounded view degrades per row as the dashboard does: an unreadable
/// host cursor or a schedule that cannot be projected marks only the rows it
/// affects unavailable, instead of failing the whole read.
#[test]
fn bounded_listing_marks_unprojectable_rows_unavailable_without_failing() {
    const TEST: &str = "auto_task_listing_cli::bounded_listing_marks_unprojectable_rows_unavailable_without_failing";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = Fixture::new();
    retarget(&fixture, &trigger());
    toggle(&fixture, "on");
    let runtime = open_runtime(&fixture);
    for (name, schedule) in [
        ("hourly", AutoTaskSchedule::every_minutes(60)),
        (
            // Parses, yet no 30 February ever arrives.
            "never",
            AutoTaskSchedule::cron("0 0 30 2 *"),
        ),
    ] {
        orbit_core::app::auto_task::auto_task_add(
            &runtime,
            AutoTaskAddParams {
                name: name.into(),
                description: "listing fixture".into(),
                schedule,
                template: AutoTaskTemplate {
                    title: format!("Listing {name}"),
                    description: "Bounded listing fixture".into(),
                    acceptance_criteria: vec![],
                    task_type: TaskType::Chore,
                    tags: vec![],
                    required_tools: vec![],
                    context_files: vec![],
                    priority: TaskPriority::Medium,
                    complexity: None,
                    crew: None,
                    status: TaskStatus::Backlog,
                },
                dedupe: DedupePolicy::SkipIfOpen,
            },
        )
        .unwrap();
    }
    let cursor = orbit_core::app::auto_task::cursor_state_path(&runtime.base().paths().state_dir);
    let baseline = (Utc::now() - Duration::minutes(10)).to_rfc3339();
    fs::create_dir_all(cursor.parent().unwrap()).unwrap();
    fs::write(
        &cursor,
        json!({"definitions":{
            "hourly":{"baseline_at":baseline},
            "never":{"baseline_at":baseline},
        }})
        .to_string(),
    )
    .unwrap();

    let page = bounded(&fixture);
    assert!(page["cursor_state_error"].is_null(), "{page}");
    let hourly = named(&page["items"], "hourly");
    assert_eq!(hourly["state"], "scheduled", "{hourly}");
    assert!(hourly["next_due"].is_string(), "{hourly}");
    let never = named(&page["items"], "never");
    assert_eq!(never["state"], "unavailable", "{never}");
    assert!(never["next_due"].is_null(), "{never}");

    fs::write(&cursor, "{broken").unwrap();
    let page = bounded(&fixture);
    assert!(page["cursor_state_error"].is_string(), "{page}");
    let delivery = named(&page["items"], CONSUMER);
    assert_eq!(delivery["state"], "waiting", "{delivery}");
    assert!(delivery["next_due"].is_null(), "{delivery}");
    assert!(delivery["skip_reason"].is_null(), "{delivery}");
    // Plain MCP and CLI records read the same effective state and skip decision.
    let plain = orbit_core::adapter::tool_execution::run_tool_as_human(
        &runtime,
        "orbit.auto_task",
        json!({"action": "list"}),
    )
    .unwrap();
    let records = fixture.json(&["auto-task", "list", "--format", "json"]);
    for rows in [&plain, &records] {
        let delivery = named(rows, CONSUMER);
        assert_eq!(delivery["effective_enabled"], true, "{delivery}");
        assert!(delivery["skipped_reason"].is_null(), "{delivery}");
    }
    let hourly = named(&page["items"], "hourly");
    assert_eq!(
        hourly["state"], "unavailable",
        "a corrupt cursor is not silently never observed: {hourly}"
    );
    assert!(hourly["next_due"].is_null(), "{hourly}");
    assert_eq!(named(&page["items"], "never")["state"], "unavailable");
    let mut elsewhere = trigger();
    elsewhere["owner_machine"] = json!("hm_elsewhere");
    retarget(&fixture, &elsewhere);
    assert_eq!(
        named(&bounded(&fixture)["items"], CONSUMER)["state"],
        "unavailable"
    );
    toggle(&fixture, "off");
    assert_eq!(
        named(&bounded(&fixture)["items"], CONSUMER)["state"],
        "disabled"
    );
    assert_eq!(fs::read_to_string(&cursor).unwrap(), "{broken");
}

#[test]
fn bounded_listing_reports_malformed_definition() {
    const TEST: &str = "auto_task_listing_cli::bounded_listing_reports_malformed_definition";
    if !in_isolated_child(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let runtime = open_runtime(&fixture);
    let dir = runtime.base().paths().orbit_dir.join("auto_tasks");
    fs::write(dir.join("malformed.yaml"), "name: [broken\n").unwrap();
    let page = bounded(&fixture);
    assert!(page["total"].as_u64().unwrap() > 0, "{page}");
    assert!(
        page["items"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        "a valid sibling remains visible beside a malformed definition: {page}"
    );
    let errors = page["load_errors"].as_array().expect("load errors");
    assert_eq!(errors.len(), 1, "{page}");
    assert!(
        errors[0]["path"]
            .as_str()
            .unwrap()
            .contains("malformed.yaml")
    );
    assert!(!errors[0]["message"].as_str().unwrap().is_empty());
    assert_eq!(page["load_errors_total"], 1);
    assert_eq!(page["load_errors_truncated"], false);
    assert!(
        orbit_core::adapter::tool_execution::run_tool_as_human(
            &runtime,
            "orbit.auto_task",
            json!({"action": "list"})
        )
        .unwrap()
        .is_array()
    );

    // More failures than the response budget do not change the catalog page.
    let secret = format!("ghp_{}", "a".repeat(36));
    fs::write(dir.join(format!("00-{secret}.yaml")), "name: [broken\n").unwrap();
    for index in 0..21 {
        fs::write(
            dir.join(format!("broken-{index:02}.yaml")),
            "name: [broken\n",
        )
        .unwrap();
    }
    let cursor = orbit_core::app::auto_task::cursor_state_path(&runtime.base().paths().state_dir);
    fs::create_dir_all(cursor.parent().unwrap()).unwrap();
    fs::write(cursor, "{broken").unwrap();
    let input =
        json!({"action": "list", "view":"bounded","workspace":"audit-qa","offset":1,"limit":1})
            .to_string();
    let output = fixture
        .command(&["tool", "run", "orbit.auto_task", "--input", &input])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let paged: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(paged["total"], page["total"]);
    assert_eq!(paged["items"].as_array().unwrap().len(), 1);
    assert_eq!(paged["items"][0]["name"], page["items"][1]["name"]);
    assert_eq!(paged["pagination"]["offset"], 1);
    assert_eq!(paged["load_errors_total"], 23);
    assert_eq!(paged["load_errors_truncated"], true);
    assert_eq!(paged["load_errors"].as_array().unwrap().len(), 20);
    assert!(paged["cursor_state_error"].is_string());
    // A credential in a diagnostic path must not escape even when included.
    let full = bounded(&fixture);
    assert!(!full.to_string().contains(&secret));
    assert!(
        full["load_errors"]
            .to_string()
            .contains("[REDACTED_SECRET]")
    );
    let names = |value: &Value| {
        value["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| (item["name"].clone(), item["state"] == "plugin_inactive"))
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&full), names(&page));

    // Remove every valid definition from this isolated fixture by corrupting it.
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "yaml") {
            fs::write(path, "name: [broken\n").unwrap();
        }
    }
    fixture
        .command(&["tool", "run", "orbit.auto_task", "--input", &input])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .failure();
}

/// ORB-21174 explicitly requires all profile differences to remain covered at
/// the surface boundary while the four existing projections are consolidated.
#[test]
fn listing_profiles_preserve_documents_and_bounded_text() {
    const TEST: &str =
        "auto_task_listing_cli::listing_profiles_preserve_documents_and_bounded_text";
    if !in_isolated_child(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let runtime = open_runtime(&fixture);
    let secret = format!("ghp_{}", "a".repeat(36));
    let long = format!("  {secret} {}", "π".repeat(2200));
    let mut definitions = Vec::new();
    for (name, text, schedule) in [
        (
            "profile-long",
            long.as_str(),
            AutoTaskSchedule::every_minutes(60),
        ),
        (
            "profile-short",
            "  unchanged  ",
            AutoTaskSchedule::cron("0 * * * *"),
        ),
        (
            "profile-condition",
            "Condition profile",
            serde_json::from_value(
                json!({"condition":{"scope":"task","when":"'profile-fixture' in task.tags"}}),
            )
            .unwrap(),
        ),
    ] {
        definitions.push(
            orbit_core::app::auto_task::auto_task_add(
                &runtime,
                AutoTaskAddParams {
                    name: name.into(),
                    description: text.into(),
                    schedule,
                    template: AutoTaskTemplate {
                        title: text.into(),
                        description: "Full template body".into(),
                        acceptance_criteria: vec!["Profile preserved".into()],
                        task_type: TaskType::Chore,
                        tags: vec!["profile".into()],
                        required_tools: vec![],
                        context_files: vec![],
                        priority: TaskPriority::High,
                        complexity: Some(orbit_types::task::TaskComplexity::Low),
                        crew: None,
                        status: TaskStatus::Proposed,
                    },
                    dedupe: DedupePolicy::Always,
                },
            )
            .unwrap(),
        );
    }
    let plain = orbit_core::adapter::tool_execution::run_tool_as_human(
        &runtime,
        "orbit.auto_task",
        json!({"action": "list"}),
    )
    .unwrap();
    let cli = fixture.json(&["auto-task", "list", "--format", "json"]);
    let bounded = bounded(&fixture);
    for definition in definitions {
        let compact = named(&plain, &definition.name);
        let mut expected_compact = json!({
            "name": definition.name,
            "title": definition.template.title,
            "schedule": definition.schedule,
            "enabled": definition.enabled,
            "effective_enabled": definition.enabled,
            "last_fire": Value::Null,
        });
        if definition.name == "profile-condition" {
            assert!(compact["condition"].is_object(), "{compact}");
            expected_compact["condition"] = compact["condition"].clone();
        } else {
            assert!(compact.get("condition").is_none());
        }
        assert_eq!(compact, &expected_compact);
        assert!(compact.get("template").is_none(), "{compact}");

        let single = orbit_core::adapter::tool_execution::run_tool_as_human(
            &runtime,
            "orbit.auto_task",
            json!({"action": "list", "name": definition.name}),
        )
        .unwrap();
        let mut stored = serde_json::to_value(&definition).unwrap();
        stored["effective_enabled"] = json!(definition.enabled);
        stored["last_fire"] = Value::Null;
        if definition.name == "profile-condition" {
            assert!(single["condition"].is_object(), "{single}");
            stored["condition"] = single["condition"].clone();
        } else {
            assert!(single.get("condition").is_none());
        }
        assert_eq!(single, stored);
        stored["plugin_inactive"] = json!(false);
        stored["skipped_reason"] = Value::Null;
        assert_eq!(named(&cli, &definition.name), &stored);
        let row = named(&bounded["items"], &definition.name);
        let mut keys = row
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "control_reason",
                "dedupe",
                "description",
                "effective_enabled",
                "enabled",
                "mint_available",
                "name",
                "next_due",
                "schedule",
                "skip_reason",
                "state",
                "target",
                "toggle_available",
                "updated_at"
            ]
        );
        assert_eq!(row["schedule"], json!(definition.schedule));
        assert_eq!(row["dedupe"], json!(definition.dedupe));
        assert_eq!(row["updated_at"], json!(definition.updated_at));
        assert_eq!(row["enabled"], definition.enabled);
        assert_eq!(row["effective_enabled"], definition.enabled);
        assert_eq!(row["toggle_available"], true);
        assert_eq!(row["mint_available"], true);
        assert!(row["control_reason"].is_null());
        assert!(row["skip_reason"].is_null());
        assert!(row["next_due"].is_null());
        for field in ["description", "target"] {
            if definition.name == "profile-long" {
                let text = row[field].as_str().unwrap();
                assert!(text.starts_with("  [REDACTED_SECRET] "));
                assert!(!text.contains(&secret));
                let prefix = text.strip_suffix(" [display truncated]").unwrap();
                assert!(
                    (4095..=4096).contains(&prefix.len()),
                    "UTF-8 cap: {}",
                    prefix.len()
                );
                assert!(prefix.ends_with('π'));
            } else {
                assert_eq!(row[field], definition.description);
            }
        }
    }
}

/// An enabled delivery definition another machine owns is a doctor
/// remediation that is one Orbit call: the checked toggle that turns it off.
/// The rows carry that call beside their text, and the call runs as written.
#[test]
fn doctor_names_the_checked_toggle_off_for_a_delivery_definition_owned_elsewhere() {
    const TEST: &str = concat!(
        "auto_task_listing_cli::",
        "doctor_names_the_checked_toggle_off_for_a_delivery_definition_owned_elsewhere"
    );
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = Fixture::new();
    git(&fixture, &["checkout", "-b", "fixture-delivery"]);
    commit(&fixture, "baseline\n");
    let mut elsewhere = trigger();
    elsewhere["owner_machine"] = json!("hm_elsewhere");
    retarget(&fixture, &elsewhere);
    toggle(&fixture, "on");

    let doctor = |check: &str| -> Value {
        let output = fixture.command(&["doctor", "--json"]).output().unwrap();
        let rows: Value = serde_json::from_slice(&output.stdout).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["check"] == check)
            .unwrap_or_else(|| panic!("no {check} row: {rows}"))
            .clone()
    };
    let row = doctor("automation-consumers");
    let call = &row["call"];
    let command = format!("orbit auto-task disable {CONSUMER}");
    assert_eq!(call["command"], command, "{row}");
    assert!(
        row["remediation"]
            .as_str()
            .unwrap()
            .contains(&format!("`{command}`")),
        "{row}"
    );
    assert_eq!(call["tool"], "orbit.auto_task", "{row}");
    let input = &call["input"];
    assert_eq!(input["action"], "update");
    assert_eq!(input["name"], CONSUMER);
    assert_eq!(input["enabled"], false);
    assert_eq!(input["expected_enabled"], true);
    assert!(input["workspace"].as_str().is_some_and(|id| !id.is_empty()));

    if crate::confined_answer::defer_confined_answer(
        "auto_task_listing_cli::doctor_names_the_checked_toggle_off_for_a_delivery_definition_owned_elsewhere",
    ) {
        return;
    }

    // The call runs as written and leaves nothing to remediate.
    fixture
        .command(&[
            "tool",
            "run",
            "orbit.auto_task",
            "--input",
            &input.to_string(),
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();
    let records = fixture.json(&["auto-task", "list", "--format", "json"]);
    assert_eq!(named(&records, CONSUMER)["effective_enabled"], false);
    let after = doctor("automation-consumers");
    assert!(after["call"].is_null(), "{after}");
}

/// Default `orbit.auto_task` `list` on a workspace seeded with the shipped
/// auto-tasks carries no template body and stays under 20 KB; passing `name`
/// returns one full definition, and an unknown name fails.
#[test]
fn default_list_is_compact_under_20kb_and_name_reads_one_definition() {
    const TEST: &str =
        "auto_task_listing_cli::default_list_is_compact_under_20kb_and_name_reads_one_definition";
    if !in_isolated_child(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let runtime = open_runtime(&fixture);
    let compact = orbit_core::adapter::tool_execution::run_tool_as_human(
        &runtime,
        "orbit.auto_task",
        json!({"action": "list"}),
    )
    .unwrap();
    let compact_bytes = serde_json::to_vec(&compact).unwrap().len();
    let rows = compact.as_array().expect("compact list array");
    assert!(!rows.is_empty(), "shipped auto-tasks seeded");
    for row in rows {
        assert!(row.get("template").is_none(), "no template body: {row}");
        assert!(row["name"].is_string(), "{row}");
        assert!(row["title"].is_string(), "{row}");
        assert!(row["schedule"].is_object(), "{row}");
        assert!(row["enabled"].is_boolean(), "{row}");
        assert!(row["effective_enabled"].is_boolean(), "{row}");
        assert!(row.get("last_fire").is_some(), "{row}");
    }
    assert!(
        compact_bytes < 20_000,
        "compact list must stay under 20 KB, got {compact_bytes} bytes"
    );

    let full_cli = fixture.json(&["auto-task", "list", "--format", "json"]);
    let full_bytes = serde_json::to_vec(&full_cli).unwrap().len();
    assert!(
        full_bytes > compact_bytes,
        "CLI list keeps full definitions ({full_bytes} vs {compact_bytes})"
    );
    let single = orbit_core::adapter::tool_execution::run_tool_as_human(
        &runtime,
        "orbit.auto_task",
        json!({"action": "list", "name": "escape-to-guard"}),
    )
    .unwrap();
    assert_eq!(single["name"], "escape-to-guard");
    assert!(single["template"]["description"].is_string(), "{single}");

    let err = orbit_core::adapter::tool_execution::run_tool_as_human(
        &runtime,
        "orbit.auto_task",
        json!({"action": "list", "name": "no-such-auto-task"}),
    )
    .unwrap_err();
    assert!(
        matches!(err, orbit_common::OrbitError::InvalidInput(_)),
        "missing definition error: {err:?}"
    );
}
