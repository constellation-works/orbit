//! Standing resident seats and the shift keeper (ORB-32069):
//! - `resident.seats` and `resident.shift_start` admission
//! - one live mandate per seat, while non-seat mandates behave as today
//! - keeper disabled/enabled, staggered start time, deadline, `default_rights`,
//!   `resident.keeper.open` audit, stopped seat staying stopped until resumed,
//!   seat `pause`/`resume`, `list`/`show` reporting, and `resident_stalled`
//!   attention for an unfilled seat.
//! - an opening interrupted after the mandate is attached is finished on the
//!   next tick, or stays stalled when the authorization witness is gone,
//!   without a second mandate, including after a deadline narrowing rewrote
//!   the mandate.

use chrono::{DateTime, Duration, FixedOffset, Local, TimeZone, Timelike, Utc};
use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::config::{self, ConfigScope, ConfigWriteInit};
use orbit_core::app::resident::{
    self, ResidentShiftKeeperDecision, create_resident_mandate_for_test,
    resident_seat_status_in_tz_for_test, run_resident_shift_keeper_tick_in_tz_for_test,
    with_next_keeper_opening_audit_interrupt, with_next_keeper_rights_grant_failure,
    with_next_seat_mandate_control_failure, with_resident_activation_signal_for_test,
    with_seat_admission_arrival_hook_for_test, with_seat_admission_arrival_signal_for_test,
    with_seat_admission_for_test, with_seat_admission_probe_for_test,
    with_seat_control_gap_hook_for_test,
};
use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::OrbitRuntime;
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_registry::workspace_registry::{registry_path_for, save_registry_to};
use orbit_store::contract::AuditEventFilter;
use orbit_types::task::{TaskArtifact, TaskHistoryEntry};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::{RESIDENT_MANDATE_ARTIFACT, RESIDENT_TAG, ResidentRight};
use orbit_types::workspace::{
    WORKSPACE_REGISTRY_SCHEMA_VERSION, Workspace, WorkspaceCheckout, WorkspaceCheckoutRole,
    WorkspaceRegistry, WorkspaceStatus,
};
use serde_json::{Value, json};
use std::path::Path;

const CONFIG: &str = "\
[workflow]
default_crew = \"sol\"

[crews.sol]
provider = \"codex\"
model = \"gpt-5.4\"
";

/// The deadline an operator shortens a keeper shift to.
const SHORTENED_DEADLINE: &str = "2026-12-06T06:00:00Z";

fn runtime_at(root: &Path, workspace_name: &str) -> OrbitRuntime {
    crate::scenarios::require_isolated_mutable_fixture("resident_seat::runtime_at");
    let global = root.join("home/.orbit");
    let orbit = root.join(workspace_name).join(".orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(
        global.join("config.toml"),
        "[machine]\nid = \"hm_local000000001\"\nname = \"local\"\ntask_prefix = \"ORB\"\n",
    )
    .unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    let _env = orbit_common::test_env::scoped([
        ("ORBIT_OPERATOR", Some("1")),
        ("ORBIT_ACTOR", Some("human:daniel")),
        ("ORBIT_AGENT_NAME", None::<&str>),
        ("ORBIT_AGENT_CREW", None::<&str>),
        ("ORBIT_AGENT_MODEL", None::<&str>),
        ("ORBIT_TASK_ID", None::<&str>),
        ("ORBIT_RUN_ID", None::<&str>),
        ("ORBIT_JOB_ID", None::<&str>),
        ("ORBIT_IS_AGENT", None::<&str>),
        ("CLAUDECODE", None::<&str>),
        ("CODEX_THREAD_ID", None::<&str>),
        ("GEMINI_CLI", None::<&str>),
    ]);
    OrbitRuntime::from_roots(&global, &orbit).unwrap()
}

fn operator_session() -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    }
}

fn call(runtime: &OrbitRuntime, tool: &str, input: Value) -> Result<Value, String> {
    runtime
        .execute_tool_command_dispatch_with_session_context(
            tool,
            input,
            None,
            None,
            ToolEntryPoint::Mcp,
            operator_session(),
        )
        .map(|outcome| outcome.value)
        .map_err(|error| error.to_string())
}

fn attach_mandate(
    runtime: &OrbitRuntime,
    seat: Option<&str>,
    workspaces: &[&str],
    deadline: &str,
) -> Result<String, String> {
    let task = task::add_task(
        runtime,
        TaskAddParams {
            title: match seat {
                Some(seat) => format!("Seat shift {seat}"),
                None => "Hand-opened resident".into(),
            },
            tags: vec![RESIDENT_TAG.into()],
            ..Default::default()
        },
    )
    .map_err(|error| error.to_string())?;
    let mut body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Keep the workspace delivering.",
        "exit_criteria": ["Hand off open work."],
        "deadline": deadline,
        "workspaces": workspaces,
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 60}
    });
    if let Some(seat) = seat {
        body["seat"] = json!(seat);
    }
    task::update_task_as_human(
        runtime,
        &task.id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                RESIDENT_MANDATE_ARTIFACT,
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .map_err(|error| error.to_string())?;
    Ok(task.id)
}

fn one_mandate_per_seat_and_hand_opened_mandate_unchanged() {
    let temp = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(temp.path(), "alpha");

    // `resident.seats` accepts an owned workspace and accepted crew reference (with effort).
    config::set_key(
        &runtime,
        "resident.seats",
        &json!({ "alpha": "sol@high" }),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();

    // Refuses a workspace this host does not own (unregistered and replica).
    let unowned = config::set_key(
        &runtime,
        "resident.seats",
        &json!({ "foreign": "sol" }),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .expect_err("unowned workspace must be refused");
    assert!(unowned.to_string().contains("not owned"), "{unowned}");

    // Register owned workspaces `alpha` and `beta` plus replica `gamma`, and
    // confirm replica refusal and 1-hour workspace-name stagger for `beta`.
    let now = Utc::now();
    let alpha_root = temp.path().join("alpha");
    let beta_root = temp.path().join("beta");
    let gamma_root = temp.path().join("gamma");
    std::fs::create_dir_all(beta_root.join(".orbit")).unwrap();
    std::fs::create_dir_all(gamma_root.join(".orbit")).unwrap();
    let registry = WorkspaceRegistry {
        schema_version: WORKSPACE_REGISTRY_SCHEMA_VERSION,
        workspaces: vec![
            Workspace {
                id: "ws_alpha".into(),
                name: "alpha".into(),
                retired_names: Vec::new(),
                owner_machine_id: Some("hm_local000000001".into()),
                git_remote: None,
                ship_mode: None,
                base_branch: "main".into(),
                status: WorkspaceStatus::Active,
                created_at: now,
                updated_at: now,
            },
            Workspace {
                id: "ws_beta".into(),
                name: "beta".into(),
                retired_names: Vec::new(),
                owner_machine_id: Some("hm_local000000001".into()),
                git_remote: None,
                ship_mode: None,
                base_branch: "main".into(),
                status: WorkspaceStatus::Active,
                created_at: now,
                updated_at: now,
            },
            Workspace {
                id: "ws_gamma".into(),
                name: "gamma".into(),
                retired_names: Vec::new(),
                owner_machine_id: Some("hm_remote00000001".into()),
                git_remote: None,
                ship_mode: None,
                base_branch: "main".into(),
                status: WorkspaceStatus::Active,
                created_at: now,
                updated_at: now,
            },
        ],
        checkouts: vec![
            WorkspaceCheckout::owner(
                "ws_alpha".into(),
                alpha_root.clone(),
                alpha_root.join(".orbit"),
            ),
            WorkspaceCheckout::owner(
                "ws_beta".into(),
                beta_root.clone(),
                beta_root.join(".orbit"),
            ),
            WorkspaceCheckout {
                workspace_id: "ws_gamma".into(),
                repo_root: gamma_root.clone(),
                orbit_dir: gamma_root.join(".orbit"),
                role: Some(WorkspaceCheckoutRole::Replica),
                owner_machine_id: Some("hm_remote00000001".into()),
                path_overrides: Vec::new(),
            },
        ],
        ..WorkspaceRegistry::default()
    };
    save_registry_to(&registry, &registry_path_for(&runtime.global_root())).unwrap();
    let replica_err = config::set_key(
        &runtime,
        "resident.seats",
        &json!({ "alpha": "sol", "gamma": "sol" }),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .expect_err("replica workspace must be refused");
    assert!(
        replica_err.to_string().contains("not owned"),
        "{replica_err}"
    );
    config::set_key(
        &runtime,
        "resident.seats",
        &json!({ "beta": "sol@high", "alpha": "sol" }),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    config::set_key(
        &runtime,
        "resident.shift_start",
        &json!("07:00"),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    // Copy seats and shift_start into beta's config and verify +1h stagger.
    std::fs::copy(
        alpha_root.join(".orbit/config.toml"),
        beta_root.join(".orbit/config.toml"),
    )
    .unwrap();
    let beta_runtime =
        OrbitRuntime::from_roots(&runtime.global_root(), &beta_root.join(".orbit")).unwrap();
    let beta_core = orbit_core::composition::core_for_command(beta_runtime.clone());
    config::set_key(
        &beta_runtime,
        "resident.keeper.enabled",
        &json!(true),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let utc = FixedOffset::east_opt(0).unwrap();
    // At 07:30, `beta` (index 1 after `alpha`) has not reached its 08:00 staggered start.
    assert_eq!(
        run_resident_shift_keeper_tick_in_tz_for_test(
            &beta_core,
            Utc.with_ymd_and_hms(2026, 12, 5, 7, 30, 0).unwrap(),
            &utc,
        )
        .unwrap(),
        Some(ResidentShiftKeeperDecision::Skipped {
            seat: "beta".into(),
            reason: "before_shift_start",
        })
    );
    // At 08:05, `beta` opens with deadline at tomorrow 08:00.
    let beta_open = run_resident_shift_keeper_tick_in_tz_for_test(
        &beta_core,
        Utc.with_ymd_and_hms(2026, 12, 5, 8, 5, 0).unwrap(),
        &utc,
    )
    .unwrap()
    .expect("beta opens at 08:05");
    let ResidentShiftKeeperDecision::Opened {
        task_id: beta_shift,
        ..
    } = beta_open
    else {
        panic!("expected beta Opened, got {beta_open:?}");
    };
    let beta_shown = call(
        &beta_runtime,
        "orbit.resident.show",
        json!({"task_id": beta_shift}),
    )
    .unwrap();
    assert_eq!(beta_shown["mandate"]["deadline"], "2026-12-06T08:00:00Z");

    // Refuses an unaccepted crew reference.
    let bad_crew = config::set_key(
        &runtime,
        "resident.seats",
        &json!({ "alpha": "sol@bogus" }),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .expect_err("invalid crew effort must be refused");
    assert!(
        bad_crew.to_string().contains("resident.seats"),
        "{bad_crew}"
    );

    // `resident.shift_start` accepts HH:MM and refuses invalid times of day.
    config::set_key(
        &runtime,
        "resident.shift_start",
        &json!("07:30"),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let bad_time = config::set_key(
        &runtime,
        "resident.shift_start",
        &json!("25:00"),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .expect_err("invalid shift_start must be refused");
    assert!(
        bad_time.to_string().contains("resident.shift_start"),
        "{bad_time}"
    );

    // First live mandate for seat `alpha` succeeds.
    let first = attach_mandate(&runtime, Some("alpha"), &["alpha"], "2030-01-02T07:30:00Z")
        .expect("first seat mandate succeeds");

    // Second live mandate for filled seat `alpha` is refused.
    let second = attach_mandate(&runtime, Some("alpha"), &["alpha"], "2030-01-03T07:30:00Z")
        .expect_err("second live mandate for filled seat must be refused");
    assert!(
        second.contains("already has a live mandate") && second.contains(&first),
        "{second}"
    );

    // A hand-opened mandate with no `seat` succeeds alongside the filled seat.
    let hand_opened = attach_mandate(&runtime, None, &["alpha"], "2030-01-02T07:30:00Z")
        .expect("non-seat mandate behaves as today");
    let shown_hand = resident::show_resident_mandate(&runtime, &hand_opened).unwrap();
    assert!(shown_hand["seat"].is_null());
    assert!(shown_hand["mandate"].get("seat").is_none());

    // Once the first seat mandate expires at its deadline, another seat mandate is allowed.
    let expired = resident::expire_resident_mandates_past_deadline(
        &runtime,
        Utc.with_ymd_and_hms(2030, 1, 2, 7, 30, 0).unwrap(),
    )
    .unwrap();
    assert!(expired.contains(&first));
    let replacement = attach_mandate(&runtime, Some("alpha"), &["alpha"], "2030-01-03T07:30:00Z")
        .expect("ended seat accepts a replacement mandate");
    assert_ne!(replacement, first);
}

/// A create and an attach that arrive while another writer holds the seat's
/// admission boundary (as a keeper tick does between its scan and its
/// publication) wait for it, then see the mandate it published and are
/// refused, instead of both observing an empty seat.
fn competing_seat_writes_wait_for_admission_and_admit_one_live_mandate() {
    use std::sync::mpsc;
    use std::time::Duration;

    let temp = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(temp.path(), "alpha");
    config::set_key(
        &runtime,
        "resident.seats",
        &json!({ "alpha": "sol" }),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let draft = json!({
        "schema": "resident.mandate/v1",
        "seat": "alpha",
        "goal": "Keep the workspace delivering.",
        "exit_criteria": ["Hand off open work."],
        "deadline": "2030-01-02T07:30:00Z",
        "workspaces": ["alpha"],
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 60}
    });

    let core = orbit_core::composition::core_for_command(runtime.clone());
    let (created_tx, created_rx) = mpsc::channel();
    let (attached_tx, attached_rx) = mpsc::channel();
    let (arrived_tx, arrived_rx) = mpsc::channel();
    let bound = Duration::from_secs(60);
    let holder_id = std::thread::scope(|scope| {
        with_seat_admission_for_test(&core, || {
            // Installed once the holder owns the boundary, so only the
            // competitors' arrivals are signalled.
            with_seat_admission_arrival_signal_for_test(&core, arrived_tx, || {
                let runtime = &runtime;
                let core = &core;
                let draft = draft.clone();
                scope.spawn(move || {
                    created_tx
                        .send(
                            create_resident_mandate_for_test(core, draft)
                                .map_err(|e| e.to_string()),
                        )
                        .unwrap();
                });
                scope.spawn(move || {
                    attached_tx
                        .send(attach_mandate(
                            runtime,
                            Some("alpha"),
                            &["alpha"],
                            "2030-01-03T07:30:00Z",
                        ))
                        .unwrap();
                });
                // Both competitors reach the admission boundary before the
                // holder publishes, so each one's check comes after it.
                for _ in 0..2 {
                    arrived_rx
                        .recv_timeout(bound)
                        .expect("a competitor reaches seat admission");
                }
                // Neither competitor can decide while the boundary is held.
                assert!(created_rx.recv_timeout(Duration::from_millis(300)).is_err());
                assert!(
                    attached_rx
                        .recv_timeout(Duration::from_millis(300))
                        .is_err()
                );
                // The holder publishes its mandate under the same boundary.
                Ok(
                    attach_mandate(runtime, Some("alpha"), &["alpha"], "2030-01-04T07:30:00Z")
                        .expect("holder publishes the seat's mandate"),
                )
            })
        })
        .unwrap()
    });

    for outcome in [
        created_rx
            .recv_timeout(bound)
            .unwrap()
            .map(|created| created.to_string()),
        attached_rx.recv_timeout(bound).unwrap(),
    ] {
        let error = outcome.expect_err("a competitor must see the published mandate");
        assert!(
            error.contains("already has a live mandate") && error.contains(&holder_id),
            "{error}"
        );
    }
}

fn stopped_seat_stays_stopped_and_keeper_shift_lifecycle() {
    let temp = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(temp.path(), "alpha");
    let core = orbit_core::composition::core_for_command(runtime.clone());
    let utc = FixedOffset::east_opt(0).unwrap();

    config::set_key(
        &runtime,
        "resident.seats",
        &json!({ "alpha": "sol@high" }),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    config::set_key(
        &runtime,
        "resident.shift_start",
        &json!("07:00"),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    config::set_key(
        &runtime,
        "resident.default_rights",
        &json!(["dispatch", "recover"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();

    // With `resident.keeper.enabled` unset, the keeper opens nothing.
    let at_start = Utc.with_ymd_and_hms(2026, 12, 5, 7, 5, 0).unwrap();
    assert!(
        run_resident_shift_keeper_tick_in_tz_for_test(&core, at_start, &utc)
            .unwrap()
            .is_none()
    );

    // Enable the keeper.
    config::set_key(
        &runtime,
        "resident.keeper.enabled",
        &json!(true),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();

    // Before start time, keeper skips and `list`/`show` report between shifts.
    let before_start = Utc.with_ymd_and_hms(2026, 12, 5, 6, 30, 0).unwrap();
    assert_eq!(
        run_resident_shift_keeper_tick_in_tz_for_test(&core, before_start, &utc).unwrap(),
        Some(ResidentShiftKeeperDecision::Skipped {
            seat: "alpha".into(),
            reason: "before_shift_start",
        })
    );
    let listed_empty = call(&runtime, "orbit.resident.list", json!({})).unwrap();
    assert_eq!(listed_empty["seats"][0]["seat"], "alpha");
    assert_eq!(listed_empty["seats"][0]["status"], "between_shifts");
    let shown_empty = call(&runtime, "orbit.resident.show", json!({"task_id": "alpha"})).unwrap();
    assert_eq!(shown_empty["seat"], "alpha");
    assert_eq!(shown_empty["state"], "between_shifts");

    // At/after start time, keeper opens a shift with seat, crew, next-start deadline,
    // default_rights, and a `resident.keeper.open` audit event.
    let opened = run_resident_shift_keeper_tick_in_tz_for_test(&core, at_start, &utc)
        .unwrap()
        .expect("keeper decision");
    let ResidentShiftKeeperDecision::Opened {
        seat,
        task_id: first_shift,
        rights,
    } = opened
    else {
        panic!("expected Opened, got {opened:?}");
    };
    assert_eq!(seat, "alpha");
    assert_eq!(
        rights,
        vec![ResidentRight::Dispatch, ResidentRight::Recover]
    );

    let shown = call(
        &runtime,
        "orbit.resident.show",
        json!({"task_id": first_shift}),
    )
    .unwrap();
    assert_eq!(shown["seat"], "alpha");
    assert_eq!(shown["mandate"]["seat"], "alpha");
    assert_eq!(shown["mandate"]["crew"], "sol@high");
    assert_eq!(shown["mandate"]["deadline"], "2026-12-06T07:00:00Z");
    assert_eq!(
        shown["effective_authority"]["rights"],
        json!(["dispatch", "recover"])
    );
    assert_eq!(shown["authority"]["granted"][0]["via"], "default_rights");

    // Verify `resident.keeper.open` audit event.
    let audit_rows = runtime
        .stores()
        .host_store()
        .read()
        .unwrap()
        .audit_event()
        .list(&AuditEventFilter {
            tool_name: Some("resident.keeper.open".into()),
            limit: 5,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(audit_rows.len(), 1);
    let audit_args: Value =
        serde_json::from_str(audit_rows[0].arguments_json.as_deref().unwrap()).unwrap();
    assert_eq!(audit_args["seat"], "alpha");
    assert_eq!(audit_args["mandate"], first_shift);
    assert_eq!(audit_args["rights"], json!(["dispatch", "recover"]));

    // Stop the seat's mandate through `orbit.resident.control`.
    call(
        &runtime,
        "orbit.resident.control",
        json!({
            "task_id": first_shift,
            "action": "stop",
            "reason": "operator maintenance"
        }),
    )
    .unwrap();

    // Stopped seat stays stopped across ticks until resumed.
    let next_day = Utc.with_ymd_and_hms(2026, 12, 6, 7, 5, 0).unwrap();
    assert_eq!(
        run_resident_shift_keeper_tick_in_tz_for_test(&core, next_day, &utc).unwrap(),
        Some(ResidentShiftKeeperDecision::Skipped {
            seat: "alpha".into(),
            reason: "seat_stopped",
        })
    );
    let shown_stopped = call(&runtime, "orbit.resident.show", json!({"task_id": "alpha"})).unwrap();
    assert_eq!(shown_stopped["state"], "stopped");
    let listed_stopped = call(&runtime, "orbit.resident.list", json!({})).unwrap();
    assert_eq!(listed_stopped["seats"][0]["status"], "stopped");

    // Pause a seat directly, then resume it.
    let paused = call(
        &runtime,
        "orbit.resident.control",
        json!({
            "task_id": "alpha",
            "action": "pause",
            "reason": "holding seat"
        }),
    )
    .unwrap();
    assert_eq!(paused["seat"], "alpha");
    assert_eq!(paused["state"], "paused");
    assert_eq!(
        run_resident_shift_keeper_tick_in_tz_for_test(&core, next_day, &utc).unwrap(),
        Some(ResidentShiftKeeperDecision::Skipped {
            seat: "alpha".into(),
            reason: "seat_paused",
        })
    );
    assert_eq!(
        call(&runtime, "orbit.resident.show", json!({"task_id": "alpha"})).unwrap()["state"],
        "paused"
    );

    // Resuming the seat clears both pause and the prior human stop so the keeper opens a new shift.
    let resumed = call(
        &runtime,
        "orbit.resident.control",
        json!({
            "task_id": "alpha",
            "action": "resume",
            "reason": "back online"
        }),
    )
    .unwrap();
    assert_eq!(resumed["seat"], "alpha");
    assert_eq!(resumed["state"], "active");

    let reopened = run_resident_shift_keeper_tick_in_tz_for_test(&core, next_day, &utc)
        .unwrap()
        .expect("reopened shift");
    let ResidentShiftKeeperDecision::Opened {
        task_id: second_shift,
        ..
    } = reopened
    else {
        panic!("expected reopened shift, got {reopened:?}");
    };
    assert_ne!(second_shift, first_shift);

    // Expire second shift at its deadline, then corrupt default_rights authorization
    // (hand-edited config without witness record) so the keeper cannot fill the seat.
    let after_second = Utc.with_ymd_and_hms(2026, 12, 7, 7, 5, 0).unwrap();
    resident::expire_resident_mandates_past_deadline(&runtime, after_second).unwrap();
    std::fs::remove_file(runtime.shared_root().join("resident-default-rights.json")).unwrap();

    let failed = run_resident_shift_keeper_tick_in_tz_for_test(&core, after_second, &utc)
        .unwrap()
        .expect("failed fill decision");
    assert!(
        matches!(failed, ResidentShiftKeeperDecision::Failed { .. }),
        "expected Failed, got {failed:?}"
    );

    // `resident_stalled` attention covers the unfilled seat.
    let attention = call(
        &runtime,
        "orbit.attention",
        json!({"kind": ["resident_stalled"]}),
    )
    .unwrap();
    let items = attention["items"].as_array().expect("attention items");
    assert!(
        items.iter().any(|item| {
            item["kind"] == "resident_stalled"
                && item["refs"]["seat"] == "alpha"
                && item["detail"]["kind"] == "seat_unfilled"
        }),
        "expected resident_stalled for unfilled seat, got: {attention}"
    );
}

fn keeper_shift_fixture() -> (tempfile::TempDir, OrbitRuntime) {
    let temp = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(temp.path(), "alpha");
    for (key, value) in [
        ("resident.seats", json!({ "alpha": "sol@high" })),
        ("resident.shift_start", json!("07:00")),
        ("resident.default_rights", json!(["dispatch", "recover"])),
        ("resident.keeper.enabled", json!(true)),
    ] {
        config::set_key(
            &runtime,
            key,
            &value,
            ConfigScope::Workspace,
            ConfigWriteInit::RequireExisting,
        )
        .unwrap();
    }
    (temp, runtime)
}

/// A due start is clamped to the current local day so the public readers, which
/// project at the real date, never see it as tomorrow's; a future start needs
/// room left in the day. Near a date rollover the fixed-instant scenario
/// `status_is_stable_around_local_midnight` covers the same projections.
fn due_empty_seat_reports_keeper_tick_and_future_start() {
    let (_temp, runtime) = keeper_shift_fixture();
    let now = Local::now();
    let day_start = now.with_hour(0).unwrap().with_minute(0).unwrap();
    let due = (now - Duration::minutes(2)).max(day_start);
    set_shift_start(&runtime, &due.format("%H:%M").to_string());

    let listed_due = seat_list_row(&runtime);
    assert_eq!(listed_due["status"], "between_shifts");
    assert!(listed_due["next_start"].is_null(), "{listed_due}");
    assert_eq!(
        listed_due["reason"],
        "between shifts (waiting for next keeper tick)"
    );
    let shown_due = call(&runtime, "orbit.resident.show", json!({"task_id": "alpha"})).unwrap();
    assert_eq!(shown_due["state"], "between_shifts");
    assert!(shown_due["next_start"].is_null(), "{shown_due}");
    assert_eq!(
        shown_due["state_reason"],
        "between shifts (waiting for next keeper tick)"
    );

    // The middle of what is left of today, so a start later today exists.
    let now = Local::now();
    let end_of_day = now.with_hour(23).unwrap().with_minute(59).unwrap();
    let remaining = end_of_day - now;
    if remaining < Duration::minutes(4) {
        // Too close to the date rollover for any later start today; the
        // fixed-instant scenario covers the future start there.
        return;
    }
    let scheduled = (now + remaining / 2)
        .with_second(0)
        .unwrap()
        .with_nanosecond(0)
        .unwrap();
    set_shift_start(&runtime, &scheduled.format("%H:%M").to_string());

    let listed_future = seat_list_row(&runtime);
    let shown_future = call(&runtime, "orbit.resident.show", json!({"task_id": "alpha"})).unwrap();
    let expected = scheduled.with_timezone(&Utc);
    for next_start in [
        listed_future["next_start"]
            .as_str()
            .expect("listed future start"),
        shown_future["next_start"]
            .as_str()
            .expect("shown future start"),
    ] {
        assert_eq!(
            next_start.parse::<chrono::DateTime<Utc>>().unwrap(),
            expected
        );
    }
}

/// An ended shift whose assignment has not settled keeps the keeper from
/// opening the seat, and the status `list` and `show` project names that wait
/// instead of a tick. Read at a fixed instant, like the other keeper scenarios.
fn unsettled_outgoing_shift_is_reported_as_the_wait_before_the_next_tick() {
    let (_temp, runtime) = keeper_shift_fixture();
    let core = orbit_core::composition::core_for_command(runtime.clone());
    let utc = FixedOffset::east_opt(0).unwrap();
    let opened = shift_tick(&runtime);
    let ResidentShiftKeeperDecision::Opened {
        task_id: outgoing, ..
    } = opened
    else {
        panic!("expected Opened, got {opened:?}");
    };

    // The deadline passes and the owner records the ended mandate, but its
    // assignment is still settling, as when a live cycle defers the handoff to
    // its finalizer.
    let next_day = Utc.with_ymd_and_hms(2026, 12, 6, 7, 5, 0).unwrap();
    let stop = json!({
        "action": "stop",
        "state": "ended",
        "reason": "deadline: the mandate deadline has passed",
        "by": "system",
    });
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &outgoing,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(next_day, "system", "resident_control")
                        .with_note(Some(stop.to_string())),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    let waiting = format!("between shifts (waiting for shift {outgoing} to hand off)");
    let status_at = |now: DateTime<Utc>| {
        resident_seat_status_in_tz_for_test(&core, now, &utc)
            .unwrap()
            .expect("seat status")
    };
    let pending = status_at(next_day);
    assert_eq!(pending["status"], "between_shifts");
    assert!(pending["next_start"].is_null(), "{pending}");
    assert_eq!(pending["reason"], json!(waiting));
    assert_eq!(
        run_resident_shift_keeper_tick_in_tz_for_test(&core, next_day, &utc).unwrap(),
        Some(ResidentShiftKeeperDecision::Skipped {
            seat: "alpha".into(),
            reason: "handoff_pending",
        })
    );

    // Once the sweep settles the outgoing assignment, the seat is eligible again.
    resident::expire_resident_mandates_past_deadline(&runtime, next_day).unwrap();
    let settled = status_at(next_day);
    assert!(settled["next_start"].is_null(), "{settled}");
    assert_eq!(
        settled["reason"],
        "between shifts (waiting for next keeper tick)"
    );
    assert!(matches!(
        run_resident_shift_keeper_tick_in_tz_for_test(&core, next_day, &utc)
            .unwrap()
            .expect("keeper decision"),
        ResidentShiftKeeperDecision::Opened { .. }
    ));
}

fn set_shift_start(runtime: &OrbitRuntime, start: &str) {
    config::set_key(
        runtime,
        "resident.shift_start",
        &json!(start),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
}

/// The status projection at fixed instants on both sides of a date rollover, in
/// a fixed-offset zone: a start shortly before midnight is due just after it
/// only on the day it belongs to, and a start shortly after midnight is still
/// ahead before it.
fn status_is_stable_around_local_midnight() {
    let (_temp, runtime) = keeper_shift_fixture();
    let core = orbit_core::composition::core_for_command(runtime.clone());
    let tz = FixedOffset::east_opt(2 * 3600).unwrap();
    let status_at = |now: DateTime<Utc>| {
        resident_seat_status_in_tz_for_test(&core, now, &tz)
            .unwrap()
            .expect("seat status")
    };

    // 00:01 local on Dec 6 is 22:01 UTC on Dec 5.
    let just_after_midnight = Utc.with_ymd_and_hms(2026, 12, 5, 22, 1, 0).unwrap();
    set_shift_start(&runtime, "23:59");
    let ahead = status_at(just_after_midnight);
    assert_eq!(
        ahead["next_start"],
        json!("2026-12-06T21:59:00Z"),
        "23:59 applies to the current local day: {ahead}"
    );
    set_shift_start(&runtime, "00:00");
    let due = status_at(just_after_midnight);
    assert_eq!(due["status"], "between_shifts");
    assert!(due["next_start"].is_null(), "{due}");
    assert_eq!(
        due["reason"],
        "between shifts (waiting for next keeper tick)"
    );

    // 22:30 local on Dec 5: today's 00:30 already passed, so it is due, and
    // tomorrow's 00:30 is not reported as the next start.
    let late_evening = Utc.with_ymd_and_hms(2026, 12, 5, 20, 30, 0).unwrap();
    set_shift_start(&runtime, "00:30");
    let late = status_at(late_evening);
    assert!(late["next_start"].is_null(), "{late}");
    set_shift_start(&runtime, "23:30");
    let evening = status_at(late_evening);
    assert_eq!(evening["next_start"], json!("2026-12-05T21:30:00Z"));

    // The keeper reads the same window: 23:59 is still ahead at 00:01 local,
    // and a 00:00 start is open at 00:01 and records its mandate.
    let tick = |now: DateTime<Utc>| {
        run_resident_shift_keeper_tick_in_tz_for_test(&core, now, &tz)
            .unwrap()
            .expect("keeper decision")
    };
    set_shift_start(&runtime, "23:59");
    assert_eq!(
        tick(just_after_midnight),
        ResidentShiftKeeperDecision::Skipped {
            seat: "alpha".into(),
            reason: "before_shift_start",
        }
    );
    assert!(resident_ids(&runtime).is_empty());
    set_shift_start(&runtime, "00:00");
    assert!(matches!(
        tick(just_after_midnight),
        ResidentShiftKeeperDecision::Opened { .. }
    ));
}

fn shift_tick(runtime: &OrbitRuntime) -> ResidentShiftKeeperDecision {
    let at_start = Utc.with_ymd_and_hms(2026, 12, 5, 7, 5, 0).unwrap();
    shift_tick_at(runtime, at_start)
}

fn shift_tick_at(runtime: &OrbitRuntime, at: DateTime<Utc>) -> ResidentShiftKeeperDecision {
    let core = orbit_core::composition::core_for_command(runtime.clone());
    run_resident_shift_keeper_tick_in_tz_for_test(&core, at, &FixedOffset::east_opt(0).unwrap())
        .unwrap()
        .expect("keeper decision")
}

fn resident_ids(runtime: &OrbitRuntime) -> Vec<String> {
    task::list_tasks_by_tags(runtime, &[RESIDENT_TAG.to_string()])
        .unwrap()
        .into_iter()
        .map(|task| task.id)
        .collect()
}

fn assert_no_default_rights(runtime: &OrbitRuntime, task_id: &str) {
    let shown = call(runtime, "orbit.resident.show", json!({"task_id": task_id})).unwrap();
    assert_eq!(shown["effective_authority"]["rights"], json!([]), "{shown}");
    assert_eq!(shown["authority"]["granted"], json!([]), "{shown}");
}

fn assert_granted_default_rights(runtime: &OrbitRuntime, task_id: &str) {
    let shown = call(runtime, "orbit.resident.show", json!({"task_id": task_id})).unwrap();
    assert_eq!(
        shown["effective_authority"]["rights"],
        json!(["dispatch", "recover"]),
        "{shown}"
    );
    assert_eq!(
        shown["authority"]["granted"].as_array().map(Vec::len),
        Some(1),
        "{shown}"
    );
    assert_eq!(shown["authority"]["granted"][0]["via"], "default_rights");
}

fn seat_list_row(runtime: &OrbitRuntime) -> Value {
    call(runtime, "orbit.resident.list", json!({})).unwrap()["seats"][0].clone()
}

fn unfilled_stalls(runtime: &OrbitRuntime) -> Vec<Value> {
    let attention = call(
        runtime,
        "orbit.attention",
        json!({"kind": ["resident_stalled"]}),
    )
    .unwrap();
    attention["items"]
        .as_array()
        .expect("attention items")
        .iter()
        .filter(|item| {
            item["kind"] == "resident_stalled"
                && item["refs"]["seat"] == "alpha"
                && item["detail"]["kind"] == "seat_unfilled"
        })
        .cloned()
        .collect()
}

fn successful_open_audits(runtime: &OrbitRuntime, task_id: &str) -> Vec<Value> {
    runtime
        .stores()
        .host_store()
        .read()
        .unwrap()
        .audit_event()
        .list(&AuditEventFilter {
            tool_name: Some("resident.keeper.open".into()),
            target_id: Some(task_id.to_string()),
            limit: 20,
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .filter(|row| row.error_message.is_none())
        .filter_map(|row| {
            let args: Value = serde_json::from_str(row.arguments_json.as_deref()?).ok()?;
            (args["mandate"] == task_id).then_some(args)
        })
        .collect()
}

/// The grant fails after the mandate is attached. The next tick finishes that
/// same opening, and a later tick does not publish another mandate or audit.
fn interrupted_opening_is_finished_on_the_next_tick() {
    let (_temp, runtime) = keeper_shift_fixture();
    let failed = with_next_keeper_rights_grant_failure(|| shift_tick(&runtime));
    let ResidentShiftKeeperDecision::Failed { seat, error } = failed else {
        panic!("expected Failed, got {failed:?}");
    };
    assert_eq!(seat, "alpha");
    assert!(error.contains("injected failure"), "{error}");

    let ids = resident_ids(&runtime);
    assert_eq!(ids.len(), 1, "{ids:?}");
    let task_id = ids[0].clone();
    assert_no_default_rights(&runtime, &task_id);
    let listed = seat_list_row(&runtime);
    assert_eq!(listed["status"], "fill_failed");
    assert_eq!(listed["stalled"], json!(true));
    assert!(listed["next_start"].is_null(), "{listed}");
    assert!(
        listed["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("retry pending next keeper tick"),
        "{listed}"
    );
    let shown = call(&runtime, "orbit.resident.show", json!({"task_id": task_id})).unwrap();
    assert_eq!(shown["seat_status"]["status"], "fill_failed");
    assert!(shown["seat_status"]["next_start"].is_null(), "{shown}");
    assert!(
        shown["seat_status"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("retry pending next keeper tick"),
        "{shown}"
    );
    let stalls = unfilled_stalls(&runtime);
    assert_eq!(stalls.len(), 1, "{stalls:?}");
    assert!(
        stalls[0]["detail"]["stall"]
            .as_str()
            .unwrap_or_default()
            .contains("injected failure"),
        "{stalls:?}"
    );

    let opened = shift_tick(&runtime);
    let ResidentShiftKeeperDecision::Opened {
        seat,
        task_id: opened_id,
        rights,
    } = opened
    else {
        panic!("expected the same opening to finish, got {opened:?}");
    };
    assert_eq!(seat, "alpha");
    assert_eq!(opened_id, task_id);
    assert_eq!(
        rights,
        vec![ResidentRight::Dispatch, ResidentRight::Recover]
    );
    assert_eq!(resident_ids(&runtime), vec![task_id.clone()]);
    assert_granted_default_rights(&runtime, &task_id);
    let audits = successful_open_audits(&runtime, &task_id);
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0]["rights"], json!(["dispatch", "recover"]));
    assert_eq!(audits[0]["seat"], "alpha");

    assert_eq!(
        shift_tick(&runtime),
        ResidentShiftKeeperDecision::Skipped {
            seat: "alpha".into(),
            reason: "seat_filled",
        }
    );
    assert_eq!(resident_ids(&runtime), vec![task_id.clone()]);
    assert_eq!(successful_open_audits(&runtime, &task_id).len(), 1);
    assert!(unfilled_stalls(&runtime).is_empty());
    let filled = seat_list_row(&runtime);
    assert_eq!(filled["status"], "filled");
    assert_eq!(filled["stalled"], json!(false));
}

/// The same interruption stays incomplete while the witness is gone, and the
/// restored witness grants the original mandate rather than a second one.
fn interrupted_opening_waits_when_the_witness_is_gone() {
    let (_temp, runtime) = keeper_shift_fixture();
    let failed = with_next_keeper_rights_grant_failure(|| shift_tick(&runtime));
    assert!(
        matches!(failed, ResidentShiftKeeperDecision::Failed { .. }),
        "expected Failed, got {failed:?}"
    );
    let ids = resident_ids(&runtime);
    assert_eq!(ids.len(), 1, "{ids:?}");
    let task_id = ids[0].clone();

    let witness = runtime.shared_root().join("resident-default-rights.json");
    let witness_bytes = std::fs::read(&witness).unwrap();
    std::fs::remove_file(&witness).unwrap();

    let refused = shift_tick(&runtime);
    let ResidentShiftKeeperDecision::Failed { error, .. } = refused else {
        panic!("expected the retry to refuse the grant, got {refused:?}");
    };
    assert!(error.contains("resident.default_rights"), "{error}");
    assert_eq!(resident_ids(&runtime), vec![task_id.clone()]);
    assert_no_default_rights(&runtime, &task_id);
    let listed = seat_list_row(&runtime);
    assert_eq!(listed["status"], "fill_failed");
    assert_eq!(listed["stalled"], json!(true));
    let stalls = unfilled_stalls(&runtime);
    assert_eq!(stalls.len(), 1, "{stalls:?}");
    assert!(
        stalls[0]["detail"]["stall"]
            .as_str()
            .unwrap_or_default()
            .contains("resident.default_rights"),
        "{stalls:?}"
    );
    assert!(successful_open_audits(&runtime, &task_id).is_empty());

    std::fs::write(&witness, witness_bytes).unwrap();
    let opened = shift_tick(&runtime);
    let ResidentShiftKeeperDecision::Opened {
        task_id: opened_id,
        rights,
        ..
    } = opened
    else {
        panic!("expected the restored witness to finish the opening, got {opened:?}");
    };
    assert_eq!(opened_id, task_id);
    assert_eq!(
        rights,
        vec![ResidentRight::Dispatch, ResidentRight::Recover]
    );
    assert_eq!(resident_ids(&runtime), vec![task_id.clone()]);
    assert_granted_default_rights(&runtime, &task_id);
    let audits = successful_open_audits(&runtime, &task_id);
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0]["mandate"], task_id);
    assert_eq!(audits[0]["rights"], json!(["dispatch", "recover"]));
}

/// A failed success-audit insert leaves both fresh and recovered openings
/// stalled until the same mandate's audit can be written.
fn opening_audit_failure_is_retried_without_another_grant() {
    for interrupted in [false, true] {
        let (temp, runtime) = keeper_shift_fixture();
        if interrupted {
            assert!(matches!(
                with_next_keeper_rights_grant_failure(|| shift_tick(&runtime)),
                ResidentShiftKeeperDecision::Failed { .. }
            ));
        }
        let connection = fail_opening_audits(&temp);
        let ResidentShiftKeeperDecision::Failed { error, .. } = shift_tick(&runtime) else {
            panic!("the opening audit failure must leave the opening incomplete");
        };
        assert!(error.contains("opening audit"), "{error}");
        let ids = resident_ids(&runtime);
        assert_eq!(ids.len(), 1);
        let task_id = &ids[0];
        assert_granted_default_rights(&runtime, task_id);
        assert_eq!(seat_list_row(&runtime)["status"], "fill_failed");
        assert!(
            unfilled_stalls(&runtime)[0]["detail"]["stall"]
                .as_str()
                .unwrap()
                .contains("opening audit")
        );
        assert!(successful_open_audits(&runtime, task_id).is_empty());

        connection
            .execute_batch("DROP TRIGGER fail_keeper_open_audit;")
            .unwrap();
        let narrowed = call(
            &runtime,
            "orbit.resident.grant",
            json!({"task_id": task_id, "remove": ["dispatch"]}),
        )
        .unwrap();
        assert_eq!(narrowed["outcome"], "narrowed");
        config::set_key(
            &runtime,
            "resident.seats",
            &json!({"alpha": "sol@low"}),
            ConfigScope::Workspace,
            ConfigWriteInit::RequireExisting,
        )
        .unwrap();
        let history = task::get_task_history(&runtime, task_id).unwrap();
        std::fs::remove_file(runtime.shared_root().join("resident-default-rights.json")).unwrap();
        let ResidentShiftKeeperDecision::Opened { task_id: id, .. } = shift_tick(&runtime) else {
            panic!("the same opening must finish after audit recovery");
        };
        assert_eq!(&id, task_id);
        assert_eq!(resident_ids(&runtime), ids);
        assert_eq!(task::get_task_history(&runtime, task_id).unwrap(), history);
        let shown = call(&runtime, "orbit.resident.show", json!({"task_id": task_id})).unwrap();
        assert_eq!(shown["effective_authority"]["rights"], json!(["recover"]));
        assert_eq!(shown["authority"]["revision"], 2);
        assert_eq!(shown["authority"]["granted"].as_array().unwrap().len(), 1);
        let audits = successful_open_audits(&runtime, task_id);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0]["rights"], json!(["dispatch", "recover"]));
        assert_eq!(audits[0]["authority_revision"], 1);
        assert_eq!(audits[0]["crew"], "sol@high");
        assert!(matches!(
            shift_tick(&runtime),
            ResidentShiftKeeperDecision::Skipped { .. }
        ));
        assert_eq!(successful_open_audits(&runtime, task_id).len(), 1);
        assert!(unfilled_stalls(&runtime).is_empty());
    }
}

/// Make every success opening audit insert fail until the trigger is dropped.
fn fail_opening_audits(temp: &tempfile::TempDir) -> rusqlite::Connection {
    let database = orbit_config::resolved_audit_db_path(
        &orbit_common::Env::capture(),
        &orbit_config::ConfigRoots::new(
            temp.path().join("home/.orbit"),
            temp.path().join("alpha/.orbit"),
        ),
    )
    .unwrap();
    let connection = rusqlite::Connection::open(database).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER fail_keeper_open_audit BEFORE INSERT ON audit_events
             WHEN NEW.tool_name = 'resident.keeper.open' AND NEW.status = 'success'
             BEGIN SELECT RAISE(ABORT, 'injected opening audit failure'); END;",
        )
        .unwrap();
    connection
}

fn set_default_rights(runtime: &OrbitRuntime, rights: Value) {
    config::set_key(
        runtime,
        "resident.default_rights",
        &rights,
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
}

/// A failed seat-state publication must not cause a completed empty grant
/// to be repeated using later defaults, including when the grant was retried.
fn observe_only_opening_survives_seat_publication_failure() {
    for interrupted in [false, true] {
        let (_temp, runtime) = keeper_shift_fixture();
        set_default_rights(&runtime, json!([]));
        if interrupted {
            assert!(matches!(
                with_next_keeper_rights_grant_failure(|| shift_tick(&runtime)),
                ResidentShiftKeeperDecision::Failed { .. }
            ));
        }
        arm_seat_publication_failure(&runtime);
        let core = orbit_core::composition::core_for_command(runtime.clone());
        let now = Utc.with_ymd_and_hms(2026, 12, 5, 7, 5, 0).unwrap();
        assert!(
            run_resident_shift_keeper_tick_in_tz_for_test(
                &core,
                now,
                &FixedOffset::east_opt(0).unwrap(),
            )
            .is_err()
        );
        let ids = resident_ids(&runtime);
        assert_eq!(ids.len(), 1);
        let task_id = &ids[0];
        assert_no_default_rights(&runtime, task_id);
        set_default_rights(&runtime, json!(["dispatch", "recover"]));
        assert!(matches!(
            shift_tick(&runtime),
            ResidentShiftKeeperDecision::Skipped { .. }
        ));
        assert_eq!(resident_ids(&runtime), ids);
        assert_no_default_rights(&runtime, task_id);
        let shown = call(&runtime, "orbit.resident.show", json!({"task_id": task_id})).unwrap();
        assert_eq!(shown["authority"]["revision"], 0);
        let audits = successful_open_audits(&runtime, task_id);
        assert_eq!(audits.len(), 1, "{audits:?}");
        assert_eq!(audits[0]["rights"], json!([]));
        assert_eq!(audits[0]["authority_revision"], 0);
    }
}

/// A keeper that exits during the success audit, after an empty grant
/// completed, must not repeat the grant with later defaults, for both a fresh
/// opening and a retried one.
fn observe_only_opening_survives_audit_interruption() {
    for retried in [false, true] {
        let (_temp, runtime) = keeper_shift_fixture();
        set_default_rights(&runtime, json!([]));
        if retried {
            assert!(matches!(
                with_next_keeper_rights_grant_failure(|| shift_tick(&runtime)),
                ResidentShiftKeeperDecision::Failed { .. }
            ));
        }
        let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_next_keeper_opening_audit_interrupt(|| shift_tick(&runtime))
        }));
        assert!(interrupted.is_err(), "the audit must be interrupted");
        let ids = resident_ids(&runtime);
        assert_eq!(ids.len(), 1);
        let task_id = &ids[0];
        assert_no_default_rights(&runtime, task_id);
        assert!(successful_open_audits(&runtime, task_id).is_empty());

        set_default_rights(&runtime, json!(["dispatch", "recover"]));
        let ResidentShiftKeeperDecision::Opened {
            task_id: id,
            rights,
            ..
        } = shift_tick(&runtime)
        else {
            panic!("the same opening must finish after the interruption");
        };
        assert_eq!(&id, task_id);
        assert!(rights.is_empty(), "{rights:?}");
        assert_eq!(resident_ids(&runtime), ids);
        assert_no_default_rights(&runtime, task_id);
        let shown = call(&runtime, "orbit.resident.show", json!({"task_id": task_id})).unwrap();
        assert_eq!(shown["authority"]["revision"], 0, "{shown}");
        let audits = successful_open_audits(&runtime, task_id);
        assert_eq!(audits.len(), 1, "{audits:?}");
        assert_eq!(audits[0]["rights"], json!([]));
        assert_eq!(audits[0]["authority_revision"], 0);
        assert!(matches!(
            shift_tick(&runtime),
            ResidentShiftKeeperDecision::Skipped { .. }
        ));
        assert_eq!(successful_open_audits(&runtime, task_id).len(), 1);
    }
}

/// An opening whose default-rights step succeeded without widening stays
/// observe-only through audit recovery, even after the operator configures
/// defaults. An opening whose step never completed still takes the current
/// verified defaults when it finishes.
fn observe_only_opening_survives_audit_retry_after_defaults_change() {
    let (temp, runtime) = keeper_shift_fixture();
    set_default_rights(&runtime, json!([]));
    let connection = fail_opening_audits(&temp);
    let ResidentShiftKeeperDecision::Failed { error, .. } = shift_tick(&runtime) else {
        panic!("the opening audit failure must leave the opening incomplete");
    };
    assert!(error.contains("opening audit"), "{error}");
    let ids = resident_ids(&runtime);
    assert_eq!(ids.len(), 1);
    let task_id = &ids[0];
    assert_no_default_rights(&runtime, task_id);
    assert!(successful_open_audits(&runtime, task_id).is_empty());

    connection
        .execute_batch("DROP TRIGGER fail_keeper_open_audit;")
        .unwrap();
    set_default_rights(&runtime, json!(["dispatch", "recover"]));
    let ResidentShiftKeeperDecision::Opened {
        task_id: id,
        rights,
        ..
    } = shift_tick(&runtime)
    else {
        panic!("the same opening must finish after audit recovery");
    };
    assert_eq!(&id, task_id);
    assert!(rights.is_empty(), "{rights:?}");
    assert_eq!(resident_ids(&runtime), ids);
    assert_no_default_rights(&runtime, task_id);
    let shown = call(&runtime, "orbit.resident.show", json!({"task_id": task_id})).unwrap();
    assert_eq!(shown["authority"]["revision"], 0, "{shown}");
    let audits = successful_open_audits(&runtime, task_id);
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0]["rights"], json!([]));
    assert_eq!(audits[0]["authority_revision"], 0);
    assert!(matches!(
        shift_tick(&runtime),
        ResidentShiftKeeperDecision::Skipped { .. }
    ));
    assert_eq!(successful_open_audits(&runtime, task_id).len(), 1);
    assert!(unfilled_stalls(&runtime).is_empty());

    // The grant step itself failed before completing: the retry is the first
    // grant, so it applies the defaults configured by then.
    let (_temp, runtime) = keeper_shift_fixture();
    set_default_rights(&runtime, json!([]));
    assert!(matches!(
        with_next_keeper_rights_grant_failure(|| shift_tick(&runtime)),
        ResidentShiftKeeperDecision::Failed { .. }
    ));
    let task_id = resident_ids(&runtime).remove(0);
    set_default_rights(&runtime, json!(["dispatch", "recover"]));
    let ResidentShiftKeeperDecision::Opened {
        task_id: id,
        rights,
        ..
    } = shift_tick(&runtime)
    else {
        panic!("the interrupted opening must finish");
    };
    assert_eq!(id, task_id);
    assert_eq!(
        rights,
        vec![ResidentRight::Dispatch, ResidentRight::Recover]
    );
    assert_eq!(resident_ids(&runtime), vec![task_id.clone()]);
    assert_granted_default_rights(&runtime, &task_id);
    let audits = successful_open_audits(&runtime, &task_id);
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert_eq!(audits[0]["rights"], json!(["dispatch", "recover"]));
    assert_eq!(audits[0]["authority_revision"], 1);
}

fn seat_state_path(runtime: &OrbitRuntime) -> std::path::PathBuf {
    runtime
        .shared_root()
        .join("state")
        .join("resident-seats.json")
}

fn set_keeper_enabled(runtime: &OrbitRuntime, enabled: bool) {
    config::set_key(
        runtime,
        "resident.keeper.enabled",
        &json!(enabled),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
}

/// Drop the completion marker a pre-upgrade seat state never had.
fn strip_opening_marker(runtime: &OrbitRuntime) {
    let path = seat_state_path(runtime);
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let record = doc["seats"]["alpha"].as_object_mut().expect("seat record");
    assert!(record.remove("opened_task_id").is_some(), "{record:?}");
    std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
}

/// A finished opening whose seat state predates the completion marker stays
/// filled and unstalled with the keeper on or off, and reads write nothing. An
/// opening that never recorded its audit still reports its grant, also unwritten.
fn pre_upgrade_finished_opening_stays_filled() {
    let (_temp, runtime) = keeper_shift_fixture();
    assert!(matches!(
        shift_tick(&runtime),
        ResidentShiftKeeperDecision::Opened { .. }
    ));
    strip_opening_marker(&runtime);
    let before = std::fs::read(seat_state_path(&runtime)).unwrap();

    for enabled in [true, false] {
        set_keeper_enabled(&runtime, enabled);
        let listed = seat_list_row(&runtime);
        assert_eq!(listed["status"], "filled", "{listed}");
        assert_eq!(listed["stalled"], json!(false), "{listed}");
        let task_id = listed["task_id"].as_str().expect("task id").to_string();
        let shown = call(&runtime, "orbit.resident.show", json!({"task_id": task_id})).unwrap();
        assert_eq!(shown["seat_status"]["status"], "filled", "{shown}");
        assert_eq!(shown["seat_status"]["stalled"], json!(false), "{shown}");
        assert!(unfilled_stalls(&runtime).is_empty());
    }
    assert_eq!(std::fs::read(seat_state_path(&runtime)).unwrap(), before);

    // The first post-upgrade tick leaves the finished opening alone.
    set_keeper_enabled(&runtime, true);
    assert_eq!(
        shift_tick(&runtime),
        ResidentShiftKeeperDecision::Skipped {
            seat: "alpha".into(),
            reason: "seat_filled",
        }
    );

    let (_temp, runtime) = keeper_shift_fixture();
    assert!(matches!(
        with_next_keeper_rights_grant_failure(|| shift_tick(&runtime)),
        ResidentShiftKeeperDecision::Failed { .. }
    ));
    let task_id = resident_ids(&runtime).remove(0);
    let before = std::fs::read(seat_state_path(&runtime)).unwrap();
    let listed = seat_list_row(&runtime);
    assert_eq!(listed["status"], "fill_failed", "{listed}");
    assert_eq!(unfilled_stalls(&runtime).len(), 1);
    set_keeper_enabled(&runtime, false);
    let listed = seat_list_row(&runtime);
    assert_eq!(listed["status"], "fill_failed", "{listed}");
    assert_eq!(listed["stalled"], json!(true), "{listed}");
    assert_no_default_rights(&runtime, &task_id);
    assert!(successful_open_audits(&runtime, &task_id).is_empty());
    assert_eq!(std::fs::read(seat_state_path(&runtime)).unwrap(), before);
}

fn narrow_deadline(runtime: &OrbitRuntime, task_id: &str) {
    let narrowed = call(
        runtime,
        "orbit.resident.grant",
        json!({"task_id": task_id, "deadline": SHORTENED_DEADLINE}),
    )
    .unwrap();
    assert_eq!(narrowed["outcome"], "narrowed", "{narrowed}");
}

fn mandate_deadline(runtime: &OrbitRuntime, task_id: &str) -> DateTime<Utc> {
    let artifact = task::get_task_artifact(runtime, task_id, RESIDENT_MANDATE_ARTIFACT)
        .unwrap()
        .expect("mandate artifact");
    let mandate: Value = serde_json::from_slice(&artifact.content).unwrap();
    mandate["deadline"].as_str().unwrap().parse().unwrap()
}

/// An operator shortens the deadline of an interrupted keeper opening. The
/// rewritten mandate is still that opening: the next tick finishes it on the
/// same task with the shortened deadline, or stays stalled when the default
/// rights are no longer authorized, and publishes no second mandate.
fn interrupted_opening_survives_a_deadline_narrowing() {
    let shortened: DateTime<Utc> = SHORTENED_DEADLINE.parse().unwrap();

    let (_temp, runtime) = keeper_shift_fixture();
    assert!(matches!(
        with_next_keeper_rights_grant_failure(|| shift_tick(&runtime)),
        ResidentShiftKeeperDecision::Failed { .. }
    ));
    let ids = resident_ids(&runtime);
    assert_eq!(ids.len(), 1, "{ids:?}");
    let task_id = ids[0].clone();
    narrow_deadline(&runtime, &task_id);
    assert_eq!(mandate_deadline(&runtime, &task_id), shortened);
    assert_eq!(seat_list_row(&runtime)["status"], "fill_failed");
    assert_eq!(unfilled_stalls(&runtime).len(), 1);

    let opened = shift_tick(&runtime);
    let ResidentShiftKeeperDecision::Opened {
        task_id: opened_id,
        rights,
        ..
    } = opened
    else {
        panic!("expected the narrowed opening to finish, got {opened:?}");
    };
    assert_eq!(opened_id, task_id);
    assert_eq!(
        rights,
        vec![ResidentRight::Dispatch, ResidentRight::Recover]
    );
    assert_eq!(resident_ids(&runtime), vec![task_id.clone()]);
    assert_eq!(mandate_deadline(&runtime, &task_id), shortened);
    assert_granted_default_rights(&runtime, &task_id);
    assert_eq!(successful_open_audits(&runtime, &task_id).len(), 1);
    assert!(unfilled_stalls(&runtime).is_empty());
    assert_eq!(seat_list_row(&runtime)["status"], "filled");

    let (_temp, runtime) = keeper_shift_fixture();
    assert!(matches!(
        with_next_keeper_rights_grant_failure(|| shift_tick(&runtime)),
        ResidentShiftKeeperDecision::Failed { .. }
    ));
    let task_id = resident_ids(&runtime).remove(0);
    narrow_deadline(&runtime, &task_id);
    std::fs::remove_file(runtime.shared_root().join("resident-default-rights.json")).unwrap();
    let refused = shift_tick(&runtime);
    let ResidentShiftKeeperDecision::Failed { error, .. } = refused else {
        panic!("expected the unauthorized retry to fail, got {refused:?}");
    };
    assert!(error.contains("resident.default_rights"), "{error}");
    assert_eq!(resident_ids(&runtime), vec![task_id.clone()]);
    assert_eq!(mandate_deadline(&runtime, &task_id), shortened);
    assert_no_default_rights(&runtime, &task_id);
    assert_eq!(seat_list_row(&runtime)["status"], "fill_failed");
    let stalls = unfilled_stalls(&runtime);
    assert_eq!(stalls.len(), 1, "{stalls:?}");
    assert!(
        stalls[0]["detail"]["stall"]
            .as_str()
            .unwrap_or_default()
            .contains("resident.default_rights"),
        "{stalls:?}"
    );
}

/// A mandate an operator opened for the seat is not a keeper opening, before
/// or after its deadline is shortened: the keeper leaves it alone and grants
/// it nothing.
fn narrowed_hand_opened_mandate_is_not_a_keeper_opening() {
    let (_temp, runtime) = keeper_shift_fixture();
    let task_id = attach_mandate(&runtime, Some("alpha"), &["alpha"], "2026-12-06T07:30:00Z")
        .expect("hand-opened seat mandate");
    narrow_deadline(&runtime, &task_id);
    assert_eq!(
        shift_tick(&runtime),
        ResidentShiftKeeperDecision::Skipped {
            seat: "alpha".into(),
            reason: "seat_filled",
        }
    );
    assert_eq!(resident_ids(&runtime), vec![task_id.clone()]);
    assert_no_default_rights(&runtime, &task_id);
    assert!(successful_open_audits(&runtime, &task_id).is_empty());
    assert!(unfilled_stalls(&runtime).is_empty());
}

fn seat_control(runtime: &OrbitRuntime, action: &str) -> Result<Value, String> {
    call(
        runtime,
        "orbit.resident.control",
        json!({"task_id": "alpha", "action": action, "reason": "testing"}),
    )
}

/// The seat row and the live mandate's state, which a seat control must keep
/// agreeing: a paused seat pairs with a paused mandate, an unpaused one with
/// an active mandate.
fn seat_and_mandate_state(runtime: &OrbitRuntime, task_id: &str) -> (bool, String) {
    let row = seat_list_row(runtime);
    let shown = call(runtime, "orbit.resident.show", json!({"task_id": task_id})).unwrap();
    let mandate = shown["state"].as_str().unwrap_or_default().to_string();
    (row["paused"] == json!(true), mandate)
}

fn assert_seat_and_mandate_agree(runtime: &OrbitRuntime, task_id: &str) -> bool {
    let (seat_paused, mandate) = seat_and_mandate_state(runtime, task_id);
    assert_eq!(
        seat_paused,
        mandate == "paused",
        "seat paused={seat_paused} but mandate is {mandate}"
    );
    seat_paused
}

/// Park `holder` between its mandate write and its seat write, start `rival`
/// through the same dispatch, and prove the rival does not run until the
/// holder finishes. Every wait is bounded. Returns the settled seat paused flag
/// and mandate state after both controls succeed.
fn race_seat_controls_in_the_gap(
    runtime: &OrbitRuntime,
    core: &orbit_core::Core,
    holder: &str,
    rival: &str,
) -> (bool, String) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    let bound = Duration::from_secs(60);
    let task_id = resident_ids(runtime).remove(0);
    let (gap_tx, gap_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (arrived_tx, arrived_rx) = mpsc::channel();
    let (holder_tx, holder_rx) = mpsc::channel();
    let (rival_tx, rival_rx) = mpsc::channel();
    let (contended_tx, contended_rx) = mpsc::channel();
    let (proceed_tx, proceed_rx) = mpsc::channel::<()>();
    let proceed_rx = Mutex::new(proceed_rx);
    let release_rx = Mutex::new(release_rx);
    let parked = AtomicBool::new(false);
    let hook = move || {
        if !parked.swap(true, Ordering::SeqCst) {
            gap_tx.send(()).unwrap();
            let _ = release_rx.lock().unwrap().recv_timeout(bound);
        }
    };
    std::thread::scope(|scope| {
        with_seat_control_gap_hook_for_test(core, hook, || {
            scope.spawn(|| holder_tx.send(seat_control(runtime, holder)).unwrap());
            gap_rx
                .recv_timeout(bound)
                .expect("the holder reaches the gap between its two writes");
            with_seat_admission_probe_for_test(
                core,
                move |contended| {
                    contended_tx.send(contended).unwrap();
                },
                || {
                    with_seat_admission_arrival_signal_for_test(core, arrived_tx, || {
                        with_seat_admission_arrival_hook_for_test(
                            core,
                            move || {
                                proceed_rx
                                    .lock()
                                    .unwrap()
                                    .recv_timeout(bound)
                                    .expect("release rival");
                            },
                            || {
                                scope
                                    .spawn(|| rival_tx.send(seat_control(runtime, rival)).unwrap());
                                arrived_rx
                                    .recv_timeout(bound)
                                    .expect("the rival reaches seat admission");
                                // Defer the rival after arrival while the holder is parked.
                                proceed_tx.send(()).unwrap();
                                let contended = contended_rx
                                    .recv_timeout(bound)
                                    .expect("the rival attempts the seat lock");
                                assert!(
                                    contended,
                                    "the rival did not encounter the holder's seat lock"
                                );
                            },
                        );
                    });
                },
            );
            // Dropping the sender releases the parked holder, on a failed
            // assertion above too.
            drop(release_tx);
        });
    });
    holder_rx
        .recv_timeout(bound)
        .unwrap()
        .expect("holder control");
    rival_rx
        .recv_timeout(bound)
        .unwrap()
        .expect("rival control");
    let (paused, mandate) = seat_and_mandate_state(runtime, &task_id);
    assert_eq!(paused, mandate == "paused", "{paused} vs {mandate}");
    (paused, mandate)
}

/// With a live mandate, pausing and resuming the seat moves the seat record
/// and the mandate together. A control that arrives mid-control waits and
/// never sees them split, and a mandate write that fails leaves the seat
/// unchanged so a retry completes.
fn seat_pause_and_resume_keep_the_live_mandate_consistent() {
    let (_temp, runtime) = keeper_shift_fixture();
    let ResidentShiftKeeperDecision::Opened { task_id, .. } = shift_tick(&runtime) else {
        panic!("expected an opened shift");
    };
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));

    // Pause then resume, in order.
    seat_control(&runtime, "pause").unwrap();
    assert!(assert_seat_and_mandate_agree(&runtime, &task_id));
    seat_control(&runtime, "resume").unwrap();
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));
    let replayed_controls: Vec<Value> = task::get_task_history(&runtime, &task_id)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == "resident_control")
        .filter_map(|entry| serde_json::from_str(entry.note.as_deref()?).ok())
        .collect();
    assert_eq!(replayed_controls.len(), 2, "{replayed_controls:?}");
    assert!(
        replayed_controls
            .iter()
            .all(|note| note.get("stop_cause").is_none()),
        "seat-replayed controls omit stop_cause: {replayed_controls:?}"
    );

    // A rival control arrives while the holder is between its two effects.
    // It waits for the holder, so each starting pair ends in the one state the
    // serial holder-then-rival order gives, with both controls successful.
    let core = orbit_core::composition::core_for_command(runtime.clone());
    assert_eq!(
        race_seat_controls_in_the_gap(&runtime, &core, "pause", "resume"),
        (false, "active".to_string())
    );
    seat_control(&runtime, "pause").unwrap();
    assert_eq!(
        race_seat_controls_in_the_gap(&runtime, &core, "resume", "pause"),
        (true, "paused".to_string())
    );
    seat_control(&runtime, "resume").unwrap();
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));

    // A mandate write that fails during pause leaves the seat unpaused; the
    // retry pauses both.
    let refused = with_next_seat_mandate_control_failure(|| seat_control(&runtime, "pause"));
    assert!(refused.unwrap_err().contains("injected failure"));
    assert!(!persisted_seat_paused(&runtime));
    assert!(seat_control_decision_exists(&runtime));
    seat_control(&runtime, "pause").unwrap();
    assert!(assert_seat_and_mandate_agree(&runtime, &task_id));

    // The same for resume: a failed mandate write keeps the seat paused.
    let refused = with_next_seat_mandate_control_failure(|| seat_control(&runtime, "resume"));
    assert!(refused.unwrap_err().contains("injected failure"));
    assert!(persisted_seat_paused(&runtime));
    assert!(seat_control_decision_exists(&runtime));
    seat_control(&runtime, "resume").unwrap();
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));
}

fn arm_seat_publication_failure(runtime: &OrbitRuntime) {
    let path = runtime
        .shared_root()
        .join("state")
        .join("resident-seats.json");
    let parent = path.parent().expect("seat state parent");
    std::fs::create_dir_all(parent).unwrap();
    let canonical = std::fs::canonicalize(parent)
        .unwrap()
        .join(path.file_name().expect("seat state file name"));
    orbit_common::fs::io::fail_next_staged_commit(canonical, false);
}

fn persisted_seat_paused(runtime: &OrbitRuntime) -> bool {
    let path = runtime
        .shared_root()
        .join("state")
        .join("resident-seats.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let doc: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
    doc["seats"]["alpha"]["paused"].as_bool().unwrap_or(false)
}

fn seat_control_decision_exists(runtime: &OrbitRuntime) -> bool {
    runtime
        .shared_root()
        .join("state")
        .join("resident-seat-control.json")
        .is_file()
}

fn superseded_seat_decisions_do_not_block_recovery() {
    // Exercise each entry point with its own genuinely committed decision,
    // interrupted before mandate replay and overtaken by a direct stop.
    for entry in ["show", "list", "cards", "status", "keeper", "control"] {
        let (_temp, runtime) = keeper_shift_fixture();
        let ResidentShiftKeeperDecision::Opened { task_id, .. } = shift_tick(&runtime) else {
            panic!("expected an opened shift");
        };
        let failure = with_next_seat_mandate_control_failure(|| seat_control(&runtime, "pause"));
        assert!(failure.unwrap_err().contains("injected failure"));
        assert!(seat_control_decision_exists(&runtime));
        stop_handoff(&runtime, &task_id).unwrap();

        match entry {
            "show" => {
                resident::show_resident_mandate(&runtime, &task_id).unwrap();
            }
            "list" => {
                call(&runtime, "orbit.resident.list", json!({})).unwrap();
            }
            "cards" => {
                resident::list_resident_mandate_cards(&runtime, true).unwrap();
            }
            "status" => {
                let core = orbit_core::composition::core_for_command(runtime.clone());
                resident_seat_status_in_tz_for_test(
                    &core,
                    Utc::now(),
                    &FixedOffset::east_opt(0).unwrap(),
                )
                .unwrap();
            }
            "keeper" => {
                shift_tick(&runtime);
            }
            "control" => {
                seat_control(&runtime, "resume").unwrap();
            }
            _ => unreachable!(),
        }
        assert!(!seat_control_decision_exists(&runtime), "{entry}");
        if entry != "control" {
            seat_control(&runtime, "resume").unwrap();
        }
    }

    // A direct pause reaches the same target while the seat decision is pending.
    let (_temp, runtime) = keeper_shift_fixture();
    let ResidentShiftKeeperDecision::Opened { task_id, .. } = shift_tick(&runtime) else {
        panic!("expected an opened shift");
    };
    assert!(with_next_seat_mandate_control_failure(|| seat_control(&runtime, "pause")).is_err());
    call(
        &runtime,
        "orbit.resident.control",
        json!({"task_id": task_id, "action": "pause", "reason": "testing"}),
    )
    .unwrap();
    assert!(assert_seat_and_mandate_agree(&runtime, &task_id));
    assert!(!seat_control_decision_exists(&runtime));
    assert_eq!(
        control_actions(&control_notes(&runtime, &task_id), "pause").len(),
        1
    );
    seat_control(&runtime, "resume").unwrap();

    // A direct resume and then a direct pause both land after a seat resume
    // that committed but has not reached the mandate history. Recovery
    // settles the seat to the newer pause and appends no older resume.
    use orbit_store::contract::KeyedJobRunAdmission;
    let (_temp, runtime) = keeper_shift_fixture();
    let ResidentShiftKeeperDecision::Opened { task_id, .. } = shift_tick(&runtime) else {
        panic!("expected an opened shift");
    };
    seat_control(&runtime, "pause").unwrap();
    assert!(with_next_seat_mandate_control_failure(|| seat_control(&runtime, "resume")).is_err());
    assert!(seat_control_decision_exists(&runtime));
    for action in ["resume", "pause"] {
        call(
            &runtime,
            "orbit.resident.control",
            json!({"task_id": task_id, "action": action, "reason": "testing"}),
        )
        .unwrap();
    }
    let KeyedJobRunAdmission::Admitted(run) = runtime
        .stores()
        .jobs()
        .insert_automation_job_run(
            "resident_cycle_pipeline",
            json!({"task_ids": [task_id]}),
            "overtaken-seat-resume",
        )
        .unwrap()
    else {
        panic!("a fresh cycle run is admitted");
    };
    let blocked = resident::begin_resident_cycle(&runtime, &run.run_id, Utc::now()).unwrap();
    assert_eq!(blocked["cycle_count"], 0, "{blocked}");
    assert!(!seat_control_decision_exists(&runtime));
    assert!(assert_seat_and_mandate_agree(&runtime, &task_id));
    let notes = control_notes(&runtime, &task_id);
    assert!(
        notes
            .iter()
            .all(|note| note["decision_id"].is_null() || note["action"] != "resume"),
        "the older seat resume is not appended: {notes:?}"
    );
    assert_eq!(notes.last().unwrap()["action"], "pause");
    seat_control(&runtime, "resume").unwrap();
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));
}

fn same_action_retry_after_direct_controls_applies_fresh_action() {
    for action in ["pause", "resume"] {
        let (_temp, runtime) = keeper_shift_fixture();
        let ResidentShiftKeeperDecision::Opened { task_id, .. } = shift_tick(&runtime) else {
            panic!("expected an opened shift");
        };
        if action == "resume" {
            seat_control(&runtime, "pause").unwrap();
        }
        assert!(with_next_seat_mandate_control_failure(|| seat_control(&runtime, action)).is_err());
        assert!(seat_control_decision_exists(&runtime));
        let controls = if action == "resume" {
            ["resume", "pause"]
        } else {
            ["pause", "resume"]
        };
        for direct_action in controls {
            call(
                &runtime,
                "orbit.resident.control",
                json!({"task_id": task_id, "action": direct_action, "reason": "testing"}),
            )
            .unwrap();
        }
        let response = seat_control(&runtime, action).unwrap();
        let expected_paused = action == "pause";
        assert_eq!(
            response["state"],
            if expected_paused { "paused" } else { "active" }
        );
        assert!(!seat_control_decision_exists(&runtime));
        assert_eq!(persisted_seat_paused(&runtime), expected_paused);
        assert_eq!(
            assert_seat_and_mandate_agree(&runtime, &task_id),
            expected_paused
        );
        let notes = control_notes(&runtime, &task_id);
        assert_eq!(notes.last().unwrap()["action"], action);
        assert!(notes.last().unwrap()["decision_id"].as_str().is_some());
    }
}

fn control_notes(runtime: &OrbitRuntime, task_id: &str) -> Vec<Value> {
    task::get_task_history(runtime, task_id)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == "resident_control")
        .map(|entry| serde_json::from_str(entry.note.as_deref().unwrap_or_default()).unwrap())
        .collect()
}

fn control_actions(notes: &[Value], action: &str) -> Vec<Value> {
    notes
        .iter()
        .filter(|note| note["action"] == action)
        .cloned()
        .collect()
}

/// Failing `resident-seats.json` after the mandate stage must not leave a
/// readable split. Pause completes on retry. Resume stays paused for a due
/// cycle until a read finishes the same decision once.
fn failed_seat_publication_keeps_seat_and_mandate_together() {
    use orbit_store::contract::KeyedJobRunAdmission;
    use orbit_types::workflow::RESIDENT_CYCLE_GRANTED_EVENT;

    // Cycle leases are checked against the real clock, so this scenario runs in
    // real time. The shift starts at the minute `now` falls in, so its seat
    // deadline is that minute tomorrow, a day out. A fixed instant lapses once
    // the clock passes it, and a midnight start lapses across UTC midnight.
    let (_temp, runtime) = keeper_shift_fixture();
    let now = Utc::now();
    set_shift_start(&runtime, &now.format("%H:%M").to_string());
    let ResidentShiftKeeperDecision::Opened { task_id, .. } = shift_tick_at(&runtime, now) else {
        panic!("expected an opened shift");
    };
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));

    arm_seat_publication_failure(&runtime);
    let refused = seat_control(&runtime, "pause").unwrap_err();
    assert!(
        refused.contains("injected staged publication failure"),
        "{refused}"
    );
    assert!(
        !persisted_seat_paused(&runtime),
        "the seat file is unpublished"
    );
    assert!(
        seat_control_decision_exists(&runtime),
        "the pause decision stays committed"
    );
    let paused_once = control_actions(&control_notes(&runtime, &task_id), "pause");
    assert_eq!(paused_once.len(), 1, "{paused_once:?}");
    let decision_id = paused_once[0]["decision_id"]
        .as_str()
        .expect("pause records its decision")
        .to_string();
    assert!(decision_id.starts_with("scd-"), "{decision_id}");

    // No status read yet: the retry finishes the committed pause once.
    seat_control(&runtime, "pause").expect("retry completes the pause");
    assert!(persisted_seat_paused(&runtime));
    assert!(!seat_control_decision_exists(&runtime));
    let paused_after_retry = control_actions(&control_notes(&runtime, &task_id), "pause");
    assert_eq!(paused_after_retry.len(), 1, "{paused_after_retry:?}");
    assert_eq!(paused_after_retry[0]["decision_id"], decision_id);
    assert!(assert_seat_and_mandate_agree(&runtime, &task_id));

    arm_seat_publication_failure(&runtime);
    let refused = seat_control(&runtime, "resume").unwrap_err();
    assert!(
        refused.contains("injected staged publication failure"),
        "{refused}"
    );
    assert!(
        persisted_seat_paused(&runtime),
        "the seat file stays paused when its publication fails"
    );
    assert!(seat_control_decision_exists(&runtime));
    let resumed_once = control_actions(&control_notes(&runtime, &task_id), "resume");
    assert_eq!(resumed_once.len(), 1, "{resumed_once:?}");
    let resume_decision = resumed_once[0]["decision_id"]
        .as_str()
        .expect("resume records its decision")
        .to_string();

    // The mandate history already says active. A due cycle must not start
    // while publishing the seat record still fails.
    arm_seat_publication_failure(&runtime);
    let KeyedJobRunAdmission::Admitted(run) = runtime
        .stores()
        .jobs()
        .insert_automation_job_run(
            "resident_cycle_pipeline",
            json!({"task_ids": [task_id]}),
            "failed-seat-resume",
        )
        .unwrap()
    else {
        panic!("a fresh cycle run is admitted");
    };
    let blocked = resident::begin_resident_cycle(&runtime, &run.run_id, Utc::now()).unwrap_err();
    assert!(
        blocked
            .to_string()
            .contains("injected staged publication failure"),
        "{blocked}"
    );
    assert!(persisted_seat_paused(&runtime));
    assert_eq!(
        control_actions(&control_notes(&runtime, &task_id), "resume").len(),
        1
    );
    assert!(
        task::get_task_history(&runtime, &task_id)
            .unwrap()
            .iter()
            .all(|entry| entry.event != RESIDENT_CYCLE_GRANTED_EVENT),
        "a paused seat must not grant a cycle"
    );

    // A read finishes the same resume. The cycle can then start, and a
    // repeated resume does not append another mandate transition.
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));
    assert!(!persisted_seat_paused(&runtime));
    assert!(!seat_control_decision_exists(&runtime));
    let resumed_after_read = control_actions(&control_notes(&runtime, &task_id), "resume");
    assert_eq!(resumed_after_read.len(), 1, "{resumed_after_read:?}");
    assert_eq!(resumed_after_read[0]["decision_id"], resume_decision);

    let repeated = seat_control(&runtime, "resume").unwrap_err();
    assert!(repeated.contains("paused or stopped"), "{repeated}");
    assert_eq!(
        control_actions(&control_notes(&runtime, &task_id), "resume").len(),
        1
    );

    let started = resident::begin_resident_cycle(&runtime, &run.run_id, Utc::now()).unwrap();
    assert_eq!(started["cycle_count"], 1, "{started}");
    assert_eq!(
        task::get_task_history(&runtime, &task_id)
            .unwrap()
            .iter()
            .filter(|entry| entry.event == RESIDENT_CYCLE_GRANTED_EVENT)
            .count(),
        1
    );
}

fn seat_control_with_session(
    runtime: &OrbitRuntime,
    target: &str,
    action: &str,
    session: &str,
) -> Result<Value, String> {
    call(
        runtime,
        "orbit.resident.control",
        json!({"task_id": target, "action": action, "reason": "testing", "by_session": session}),
    )
}

fn persisted_seat_session(runtime: &OrbitRuntime, field: &str) -> Option<String> {
    let path = runtime
        .shared_root()
        .join("state")
        .join("resident-seats.json");
    let raw = std::fs::read_to_string(path).ok()?;
    let doc: Value = serde_json::from_str(&raw).ok()?;
    doc["seats"]["alpha"][field].as_str().map(str::to_string)
}

/// A seat pause or resume records the session that acted: on the live
/// mandate's control entry while a mandate is live, on the seat record when
/// none is, and a session-less control clears the seat's earlier session.
/// A mandate-ID control keeps recording its session as before.
fn seat_control_records_the_session_that_acted() {
    let (_temp, runtime) = keeper_shift_fixture();
    let ResidentShiftKeeperDecision::Opened { task_id, .. } = shift_tick(&runtime) else {
        panic!("expected an opened shift");
    };

    seat_control_with_session(&runtime, "alpha", "pause", "sess-pause").unwrap();
    let paused = control_actions(&control_notes(&runtime, &task_id), "pause");
    assert_eq!(paused.len(), 1, "{paused:?}");
    assert_eq!(paused[0]["by_session"], "sess-pause");

    seat_control_with_session(&runtime, "alpha", "resume", "sess-resume").unwrap();
    let resumed = control_actions(&control_notes(&runtime, &task_id), "resume");
    assert_eq!(resumed.len(), 1, "{resumed:?}");
    assert_eq!(resumed[0]["by_session"], "sess-resume");

    // The stopped seat has no live mandate: the session lands on the seat.
    stop_handoff(&runtime, &task_id).unwrap();
    seat_control_with_session(&runtime, "alpha", "pause", "sess-idle").unwrap();
    assert_eq!(
        persisted_seat_session(&runtime, "paused_by_session").as_deref(),
        Some("sess-idle")
    );
    // A session-less resume clears the session an earlier resume recorded.
    seat_control(&runtime, "resume").unwrap();
    assert_eq!(persisted_seat_session(&runtime, "resumed_by_session"), None);

    let hand_opened = attach_mandate(&runtime, None, &["alpha"], "2030-01-03T07:30:00Z").unwrap();
    let pause = json!({
        "task_id": hand_opened,
        "action": "pause",
        "reason": "testing",
        "by_session": "sess-mandate",
    });
    call(&runtime, "orbit.resident.control", pause).unwrap();
    let mandate_paused = control_actions(&control_notes(&runtime, &hand_opened), "pause");
    assert_eq!(mandate_paused.len(), 1, "{mandate_paused:?}");
    assert_eq!(mandate_paused[0]["by_session"], "sess-mandate");
}

fn stop_handoff(runtime: &OrbitRuntime, task_id: &str) -> Result<Value, String> {
    call(
        runtime,
        "orbit.resident.control",
        json!({"task_id": task_id, "action": "stop", "reason": "testing"}),
    )
}

fn assignment_status(runtime: &OrbitRuntime, task_id: &str) -> String {
    task::get_task(runtime, task_id)
        .unwrap()
        .status
        .cli_name()
        .to_string()
}

/// A resident stop settles the assignment while a keeper tick holds the seat
/// admission boundary and scans the bundle: an in-progress assignment moves to
/// review without needing admission, and a proposed one is walked to
/// in-progress before the bundle lock, so the scan's read is never held up by
/// a settlement that waits on admission.
fn resident_handoff_does_not_invert_with_the_keeper_scan() {
    use std::sync::mpsc;
    use std::time::Duration;

    let temp = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(temp.path(), "alpha");
    let core = orbit_core::composition::core_for_command(runtime.clone());
    let bound = Duration::from_secs(60);

    // In progress: the review write completes while admission is held.
    let live = attach_mandate(&runtime, None, &["alpha"], "2030-01-02T07:30:00Z").unwrap();
    task::update_task_as_human(
        &runtime,
        &live,
        TaskUpdateParams {
            plan: Some("Keep the workspace delivering.".into()),
            status: Some(orbit_types::task::TaskStatus::InProgress),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    assert_eq!(assignment_status(&runtime, &live), "in-progress");
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        with_seat_admission_for_test(&core, || {
            let runtime = &runtime;
            let live = &live;
            scope.spawn(move || done_tx.send(stop_handoff(runtime, live)).unwrap());
            let stopped = done_rx
                .recv_timeout(bound)
                .expect("the handoff must not wait on seat admission")
                .expect("stop settles");
            assert_eq!(stopped["handoff"], "review");
            Ok(())
        })
        .unwrap();
    });
    assert_eq!(assignment_status(&runtime, &live), "review");

    // Proposed: the walk to in-progress waits on admission, not under the
    // assignment's lock, so the keeper's read of that bundle completes.
    let parked = attach_mandate(&runtime, None, &["alpha"], "2030-01-03T07:30:00Z").unwrap();
    assert_eq!(assignment_status(&runtime, &parked), "proposed");
    let (reached_tx, reached_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        with_resident_activation_signal_for_test(reached_tx, || {
            with_seat_admission_for_test(&core, || {
                let runtime = &runtime;
                let parked = &parked;
                scope.spawn(move || done_tx.send(stop_handoff(runtime, parked)).unwrap());
                reached_rx
                    .recv_timeout(bound)
                    .expect("the settlement reaches its walk to in-progress");
                let shown = call(runtime, "orbit.resident.show", json!({"task_id": parked}))
                    .expect("the keeper's bundle read must not wait on the handoff");
                assert_eq!(shown["task_id"], json!(parked));
                Ok(())
            })
            .unwrap();
        });
    });
    let stopped = done_rx
        .recv_timeout(bound)
        .unwrap()
        .expect("stop settles once admission is free");
    assert_eq!(stopped["handoff"], "review");
    assert_eq!(assignment_status(&runtime, &parked), "review");
}

/// A guarded start that tags an untagged assignment `resident` is admitted
/// like an ordinary tag edit: with the seat occupied it is refused and
/// commits neither the tag nor the status, and with the seat free it starts
/// and applies its field edits.
fn guarded_start_checks_the_seat_before_publishing_a_mandate() {
    let temp = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(temp.path(), "alpha");
    config::set_key(
        &runtime,
        "resident.seats",
        &json!({ "alpha": "sol" }),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let occupant = attach_mandate(&runtime, Some("alpha"), &["alpha"], "2030-01-02T07:30:00Z")
        .expect("the seat's first mandate is admitted");

    // An untagged assignment takes a seated mandate through the artifact
    // tool: the untagged task skips the seat check, as intended.
    let untagged = |title: &str, deadline: &str| {
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: title.into(),
                ..Default::default()
            },
        )
        .unwrap();
        let mandate = json!({
            "schema": "resident.mandate/v1",
            "seat": "alpha",
            "goal": "Keep the workspace delivering.",
            "exit_criteria": ["Hand off open work."],
            "deadline": deadline,
            "workspaces": ["alpha"],
            "crew": "sol",
            "cadence": {"floor_minutes": 10, "heartbeat_minutes": 60}
        });
        let source = temp.path().join("alpha/.orbit/tmp");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join(format!("{}.json", task.id)),
            mandate.to_string(),
        )
        .unwrap();
        call(
            &runtime,
            "orbit.task.artifact",
            json!({
                "action": "put",
                "id": task.id,
                "path": RESIDENT_MANDATE_ARTIFACT,
                "source_path": source.join(format!("{}.json", task.id)),
            }),
        )
        .expect("an untagged task takes the mandate artifact");
        task.id
    };
    let start = |id: &str| {
        call(
            &runtime,
            "orbit.task.update",
            json!({
                "id": id,
                "status": "in-progress",
                "tags": [RESIDENT_TAG, "seat-start"],
                "plan": "Keep the workspace delivering.",
            }),
        )
    };

    let blocked = untagged("Seat start refused", "2030-01-03T07:30:00Z");
    let error = start(&blocked).expect_err("an occupied seat refuses the guarded start");
    assert!(
        error.contains("already has a live mandate") && error.contains(&occupant),
        "{error}"
    );
    let unchanged = task::get_task(&runtime, &blocked).unwrap();
    assert!(unchanged.tags.is_empty(), "{:?}", unchanged.tags);
    assert_eq!(unchanged.status.cli_name(), "proposed");
    assert!(unchanged.plan.is_empty());

    // Once the occupant ends, the same start is admitted and keeps its edits.
    resident::expire_resident_mandates_past_deadline(
        &runtime,
        Utc.with_ymd_and_hms(2030, 1, 2, 7, 30, 0).unwrap(),
    )
    .unwrap();
    start(&blocked).expect("a free seat admits the guarded start");
    let started = task::get_task(&runtime, &blocked).unwrap();
    assert_eq!(started.status.cli_name(), "in-progress");
    assert!(started.tags.iter().any(|tag| tag == RESIDENT_TAG));
    assert!(started.tags.iter().any(|tag| tag == "seat-start"));
    assert_eq!(started.plan, "Keep the workspace delivering.");
}

/// The seat's name is its workspace: while the keeper's shift holds seat
/// `alpha`, another owned workspace cannot open a mandate for that seat
/// through the dashboard create or an ordinary attachment, and an unseated
/// mandate there may still cover `alpha`.
fn seated_mandate_is_refused_outside_its_workspace() {
    let (temp, alpha) = keeper_shift_fixture();
    let ResidentShiftKeeperDecision::Opened { task_id: shift, .. } = shift_tick(&alpha) else {
        panic!("the keeper opens alpha's shift");
    };
    let beta = runtime_at(temp.path(), "beta");
    let draft = json!({
        "schema": "resident.mandate/v1",
        "seat": "alpha",
        "goal": "Keep the workspace delivering.",
        "exit_criteria": ["Hand off open work."],
        "deadline": "2030-01-02T07:30:00Z",
        "workspaces": ["alpha"],
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 60}
    });

    let beta_core = orbit_core::composition::core_for_command(beta.clone());
    let created = create_resident_mandate_for_test(&beta_core, draft)
        .expect_err("another workspace cannot create the seat's mandate")
        .to_string();
    assert!(
        created.contains("belongs to workspace `alpha`"),
        "{created}"
    );

    let attached = attach_mandate(&beta, Some("alpha"), &["alpha"], "2030-01-02T07:30:00Z")
        .expect_err("another workspace cannot attach the seat's mandate");
    assert!(
        attached.contains("belongs to workspace `alpha`"),
        "{attached}"
    );
    for id in resident_ids(&beta) {
        let shown = resident::show_resident_mandate(&beta, &id).unwrap();
        assert_ne!(shown["state"], "active", "{shown}");
    }

    // An unseated mandate in `beta` may still cover `alpha`.
    let hand_opened = attach_mandate(&beta, None, &["alpha"], "2030-01-02T07:30:00Z")
        .expect("an unseated mandate covers another workspace");
    let shown = resident::show_resident_mandate(&beta, &hand_opened).unwrap();
    assert_eq!(shown["state"], "active", "{shown}");

    // Alpha's own seat still refuses a second live mandate.
    let second = attach_mandate(&alpha, Some("alpha"), &["alpha"], "2030-01-03T07:30:00Z")
        .expect_err("alpha's live shift keeps its seat");
    assert!(second.contains(&shift), "{second}");
}

/// Newly written deadline stops record `stop_cause: "deadline"`, archive a
/// clean seated shift, and leave the shift keeper unblocked; pre-change
/// persisted stops omitting `stop_cause` are classified identically; a human
/// stop whose reason starts with `"deadline:"` is rejected as a deadline stop
/// and kept as a human stop.
fn deadline_stop_cause_and_legacy_fixture_classification() {
    let (_temp, runtime) = keeper_shift_fixture();
    let core = orbit_core::composition::core_for_command(runtime.clone());
    let utc = FixedOffset::east_opt(0).unwrap();

    // 1. Newly written deadline stop archives a clean seated shift and does not block the keeper.
    let ResidentShiftKeeperDecision::Opened {
        task_id: first_shift,
        ..
    } = shift_tick(&runtime)
    else {
        panic!("expected first shift opened");
    };
    let after_first = Utc.with_ymd_and_hms(2026, 12, 6, 7, 5, 0).unwrap();
    let expired = resident::expire_resident_mandates_past_deadline(&runtime, after_first).unwrap();
    assert_eq!(expired, vec![first_shift.clone()]);
    assert_eq!(
        task::get_task(&runtime, &first_shift)
            .unwrap()
            .status
            .cli_name(),
        "archived"
    );
    let first_stop_note: Value = task::get_task_history(&runtime, &first_shift)
        .unwrap()
        .iter()
        .rev()
        .filter(|entry| entry.event == "resident_control")
        .filter_map(|entry| entry.note.as_deref())
        .find_map(|note| serde_json::from_str(note).ok())
        .expect("deadline stop history note");
    assert_eq!(
        first_stop_note["stop_cause"], "deadline",
        "{first_stop_note}"
    );

    let ResidentShiftKeeperDecision::Opened {
        task_id: second_shift,
        ..
    } = run_resident_shift_keeper_tick_in_tz_for_test(&core, after_first, &utc)
        .unwrap()
        .expect("keeper opens after typed deadline stop")
    else {
        panic!("expected second shift opened after typed deadline stop");
    };
    assert_ne!(second_shift, first_shift);

    // 2. Pre-change persisted fixture omitting `stop_cause` is classified identically.
    let after_second = Utc.with_ymd_and_hms(2026, 12, 7, 7, 5, 0).unwrap();
    let legacy_stop = json!({
        "action": "stop",
        "state": "ended",
        "reason": "deadline: the mandate deadline has passed",
        "by": "system",
    });
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &second_shift,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(after_second, "system", "resident_control")
                        .with_note(Some(legacy_stop.to_string())),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    resident::expire_resident_mandates_past_deadline(&runtime, after_second).unwrap();
    assert_eq!(
        task::get_task(&runtime, &second_shift)
            .unwrap()
            .status
            .cli_name(),
        "archived"
    );
    let ResidentShiftKeeperDecision::Opened {
        task_id: third_shift,
        ..
    } = run_resident_shift_keeper_tick_in_tz_for_test(&core, after_second, &utc)
        .unwrap()
        .expect("keeper opens after legacy deadline stop")
    else {
        panic!("expected third shift opened after legacy deadline stop");
    };
    assert_ne!(third_shift, second_shift);

    // 3. Human stop whose reason starts with `"deadline:"` is NOT a deadline stop:
    //    it omits `stop_cause`, moves to `review` (not archived), and blocks the keeper.
    call(
        &runtime,
        "orbit.resident.control",
        json!({
            "task_id": third_shift,
            "action": "stop",
            "reason": "deadline: operator ended shift early"
        }),
    )
    .unwrap();
    assert_eq!(
        task::get_task(&runtime, &third_shift)
            .unwrap()
            .status
            .cli_name(),
        "review"
    );
    let human_stop_note: Value = task::get_task_history(&runtime, &third_shift)
        .unwrap()
        .iter()
        .rev()
        .filter(|entry| entry.event == "resident_control")
        .filter_map(|entry| entry.note.as_deref())
        .find_map(|note| serde_json::from_str(note).ok())
        .expect("human stop history note");
    assert!(
        human_stop_note.get("stop_cause").is_none(),
        "human stop omits stop_cause: {human_stop_note}"
    );
    assert_eq!(human_stop_note["human_actor"], true, "{human_stop_note}");

    let after_third = Utc.with_ymd_and_hms(2026, 12, 8, 7, 5, 0).unwrap();
    assert_eq!(
        run_resident_shift_keeper_tick_in_tz_for_test(&core, after_third, &utc).unwrap(),
        Some(ResidentShiftKeeperDecision::Skipped {
            seat: "alpha".into(),
            reason: "seat_stopped",
        })
    );
    assert_eq!(
        call(&runtime, "orbit.resident.show", json!({"task_id": "alpha"})).unwrap()["state"],
        "stopped"
    );
}

crate::scenario_table!(
    resident_seat,
    one_mandate_per_seat_and_hand_opened_mandate_unchanged,
    competing_seat_writes_wait_for_admission_and_admit_one_live_mandate,
    stopped_seat_stays_stopped_and_keeper_shift_lifecycle,
    due_empty_seat_reports_keeper_tick_and_future_start,
    unsettled_outgoing_shift_is_reported_as_the_wait_before_the_next_tick,
    interrupted_opening_is_finished_on_the_next_tick,
    status_is_stable_around_local_midnight,
    interrupted_opening_waits_when_the_witness_is_gone,
    opening_audit_failure_is_retried_without_another_grant,
    observe_only_opening_survives_seat_publication_failure,
    observe_only_opening_survives_audit_interruption,
    observe_only_opening_survives_audit_retry_after_defaults_change,
    pre_upgrade_finished_opening_stays_filled,
    interrupted_opening_survives_a_deadline_narrowing,
    narrowed_hand_opened_mandate_is_not_a_keeper_opening,
    seat_pause_and_resume_keep_the_live_mandate_consistent,
    failed_seat_publication_keeps_seat_and_mandate_together,
    superseded_seat_decisions_do_not_block_recovery,
    same_action_retry_after_direct_controls_applies_fresh_action,
    seat_control_records_the_session_that_acted,
    resident_handoff_does_not_invert_with_the_keeper_scan,
    guarded_start_checks_the_seat_before_publishing_a_mandate,
    seated_mandate_is_refused_outside_its_workspace,
    deadline_stop_cause_and_legacy_fixture_classification,
);
