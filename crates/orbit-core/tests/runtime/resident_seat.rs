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
    self, ResidentShiftKeeperDecision as Decision, create_resident_mandate_for_test,
    resident_seat_status_in_tz_for_test, run_resident_shift_keeper_tick_in_tz_for_test,
    unfilled_seat_stall_for_test, with_next_keeper_mandate_attachment_failure,
    with_next_keeper_opening_audit_interrupt, with_next_keeper_rights_grant_failure,
    with_next_seat_mandate_control_failure, with_resident_activation_signal_for_test,
    with_seat_admission_arrival_hook_for_test, with_seat_admission_arrival_signal_for_test,
    with_seat_admission_for_test, with_seat_admission_probe_for_test,
    with_seat_control_gap_hook_for_test,
};
use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
use orbit_core::app::{DashboardOrigin, Session};
use orbit_core::composition::{Opening, core_for_request, core_for_session};
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::runtime::{OrbitRuntimeRoots, Run, with_actor};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_registry::workspace_registry::{registry_path_for, save_registry_to};
use orbit_store::contract::{AuditEventFilter, KeyedJobRunAdmission};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_types::task::{TaskArtifact, TaskHistoryEntry};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::{
    RESIDENT_CYCLE_GRANTED_EVENT, RESIDENT_MANDATE_ARTIFACT, RESIDENT_TAG, ResidentRight,
};
use orbit_types::workspace::{
    WORKSPACE_REGISTRY_SCHEMA_VERSION, Workspace, WorkspaceCheckout, WorkspaceCheckoutRole,
    WorkspaceRegistry, WorkspaceStatus,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const CONFIG: &str = "\
[workflow]
default_crew = \"sol\"

[crews.sol]
provider = \"codex\"
model = \"gpt-5.4\"
";

/// The deadline an operator shortens a keeper shift to.
const SHORTENED_DEADLINE: &str = "2026-12-06T06:00:00Z";

/// A seat's keeper opening held back because the default-rights witness is gone.
const WITNESS_NEEDLE: &str = "resident.default_rights";

fn temp_dir() -> tempfile::TempDir {
    tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap()
}

fn runtime_at(root: &Path, workspace_name: &str) -> Run {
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
    orbit_core::composition::from_roots(&global, &orbit).unwrap()
}

/// The seat, start time and default rights every keeper scenario starts from.
fn seat_config(runtime: &Run) {
    cfg(runtime, "resident.seats", json!({ "alpha": "sol@high" }));
    cfg(runtime, "resident.shift_start", json!("07:00"));
    cfg(
        runtime,
        "resident.default_rights",
        json!(["dispatch", "recover"]),
    );
}

fn keeper_shift_fixture() -> (tempfile::TempDir, Run) {
    let temp = temp_dir();
    let runtime = runtime_at(temp.path(), "alpha");
    seat_config(&runtime);
    set_keeper_enabled(&runtime, true);
    (temp, runtime)
}

fn cfg(runtime: &Run, key: &str, value: Value) {
    let scope = ConfigScope::Workspace;
    config::set_key(
        runtime,
        key,
        &value,
        scope,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
}

/// A config write the validator refuses, whose error must contain `needle`.
fn refuse(runtime: &Run, key: &str, value: Value, needle: &str) {
    let scope = ConfigScope::Workspace;
    let init = ConfigWriteInit::RequireExisting;
    let error = config::set_key(runtime, key, &value, scope, init)
        .unwrap_err()
        .to_string();
    assert!(error.contains(needle), "{key} {value}: {error}");
}

fn set_shift_start(runtime: &Run, start: &str) {
    cfg(runtime, "resident.shift_start", json!(start));
}

fn set_default_rights(runtime: &Run, rights: Value) {
    cfg(runtime, "resident.default_rights", rights);
}

fn set_keeper_enabled(runtime: &Run, enabled: bool) {
    cfg(runtime, "resident.keeper.enabled", json!(enabled));
}

fn core_of(runtime: &Run) -> orbit_core::Core {
    orbit_core::composition::core_for_command(runtime.clone())
}

fn workspace(name: &str, owner: &str, now: DateTime<Utc>) -> Workspace {
    Workspace {
        id: format!("ws_{name}"),
        name: name.into(),
        retired_names: Vec::new(),
        owner_machine_id: Some(owner.into()),
        git_remote: None,
        ship_mode: None,
        base_branch: "main".into(),
        status: WorkspaceStatus::Active,
        created_at: now,
        updated_at: now,
    }
}

fn call(runtime: &Run, tool: &str, input: Value) -> Result<Value, String> {
    let session = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime,
        tool,
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        session,
    )
    .map(|outcome| outcome.value)
    .map_err(|error| error.to_string())
}

fn show(runtime: &Run, target: &str) -> Value {
    call(runtime, "orbit.resident.show", json!({"task_id": target})).unwrap()
}

fn control(runtime: &Run, target: &str, action: &str, reason: &str) -> Result<Value, String> {
    let input = json!({"task_id": target, "action": action, "reason": reason});
    call(runtime, "orbit.resident.control", input)
}

fn seat_control(runtime: &Run, action: &str) -> Result<Value, String> {
    control(runtime, "alpha", action, "testing")
}

fn stop_handoff(runtime: &Run, task_id: &str) -> Result<Value, String> {
    control(runtime, task_id, "stop", "testing")
}

fn seat_control_with_session(
    runtime: &Run,
    target: &str,
    action: &str,
    session: &str,
) -> Result<Value, String> {
    let input =
        json!({"task_id": target, "action": action, "reason": "testing", "by_session": session});
    call(runtime, "orbit.resident.control", input)
}

fn mandate_draft(seat: Option<&str>, workspaces: &[&str], deadline: &str) -> Value {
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
    body
}

fn attach_mandate(
    runtime: &Run,
    seat: Option<&str>,
    workspaces: &[&str],
    deadline: &str,
) -> Result<String, String> {
    let title = match seat {
        Some(seat) => format!("Seat shift {seat}"),
        None => "Hand-opened resident".into(),
    };
    let params = TaskAddParams {
        title,
        tags: vec![RESIDENT_TAG.into()],
        ..Default::default()
    };
    let task = task::add_task(runtime, params).map_err(|error| error.to_string())?;
    let body = mandate_draft(seat, workspaces, deadline);
    let artifact = TaskArtifact::from_text(RESIDENT_MANDATE_ARTIFACT, body.to_string());
    let update = TaskUpdateParams {
        upsert_artifacts: vec![artifact],
        ..Default::default()
    };
    task::update_task_as_human(runtime, &task.id, update, "human:daniel".into())
        .map_err(|error| error.to_string())?;
    Ok(task.id)
}

fn resident_ids(runtime: &Run) -> Vec<String> {
    let tasks = task::list_tasks_by_tags(runtime.stored(), &[RESIDENT_TAG.to_string()]).unwrap();
    tasks.into_iter().map(|task| task.id).collect()
}

fn sole_resident(runtime: &Run) -> String {
    let ids = resident_ids(runtime);
    assert_eq!(ids.len(), 1, "{ids:?}");
    ids[0].clone()
}

fn assignment_status(runtime: &Run, task_id: &str) -> String {
    task::get_task(runtime.stored(), task_id)
        .unwrap()
        .status
        .cli_name()
        .to_string()
}

fn history_notes(runtime: &Run, task_id: &str) -> Vec<String> {
    let history = task::get_task_history(runtime.stored(), task_id).unwrap();
    history
        .into_iter()
        .filter(|entry| entry.event == "resident_control")
        .filter_map(|entry| entry.note)
        .collect()
}

fn control_notes(runtime: &Run, task_id: &str) -> Vec<Value> {
    let notes = history_notes(runtime, task_id);
    notes
        .iter()
        .map(|note| serde_json::from_str(note).unwrap())
        .collect()
}

/// The newest control note of `task_id` that parses.
fn last_control_note(runtime: &Run, task_id: &str, case: &str) -> Value {
    let notes = history_notes(runtime, task_id);
    notes
        .iter()
        .rev()
        .find_map(|note| serde_json::from_str(note).ok())
        .unwrap_or_else(|| panic!("{case}: no control history note"))
}

fn control_actions(notes: &[Value], action: &str) -> Vec<Value> {
    notes
        .iter()
        .filter(|note| note["action"] == action)
        .cloned()
        .collect()
}

fn granted_cycles(runtime: &Run, task_id: &str) -> usize {
    let history = task::get_task_history(runtime.stored(), task_id).unwrap();
    history
        .iter()
        .filter(|entry| entry.event == RESIDENT_CYCLE_GRANTED_EVENT)
        .count()
}

/// A hand-written deadline stop an older release recorded, without `stop_cause`.
fn record_legacy_deadline_stop(runtime: &Run, task_id: &str, at: DateTime<Utc>) {
    let stop = json!({
        "action": "stop",
        "state": "ended",
        "reason": "deadline: the mandate deadline has passed",
        "by": "system",
    });
    let entry =
        TaskHistoryEntry::new(at, "system", "resident_control").with_note(Some(stop.to_string()));
    let update = TaskAutomationUpdate {
        append_history: vec![entry],
        ..Default::default()
    };
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(task_id, update)
        .unwrap();
}

fn cycle_run(runtime: &Run, task_id: &str, key: &str) -> String {
    let jobs = runtime.stored().stores().jobs();
    let task_ids = json!({"task_ids": [task_id]});
    let KeyedJobRunAdmission::Admitted(run) = jobs
        .insert_automation_job_run("resident_cycle_pipeline", task_ids, key)
        .unwrap()
    else {
        panic!("a fresh cycle run is admitted");
    };
    run.run_id
}

fn utc() -> FixedOffset {
    FixedOffset::east_opt(0).unwrap()
}

fn at(day: u32, hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, day, hour, minute, 0)
        .unwrap()
}

fn tick(core: &orbit_core::Core, now: DateTime<Utc>) -> Option<Decision> {
    run_resident_shift_keeper_tick_in_tz_for_test(core, now, &utc()).unwrap()
}

fn shift_tick_at(runtime: &Run, now: DateTime<Utc>) -> Decision {
    tick(&core_of(runtime), now).expect("keeper decision")
}

fn shift_tick(runtime: &Run) -> Decision {
    shift_tick_at(runtime, at(5, 7, 5))
}

fn skipped(seat: &str, reason: &'static str) -> Decision {
    Decision::Skipped {
        seat: seat.into(),
        reason,
    }
}

fn skip(reason: &'static str) -> Decision {
    skipped("alpha", reason)
}

fn dispatch_recover() -> Vec<ResidentRight> {
    vec![ResidentRight::Dispatch, ResidentRight::Recover]
}

/// The seat, task id and rights of an `Opened` decision.
fn opened(decision: Decision, case: &str) -> (String, String, Vec<ResidentRight>) {
    match decision {
        Decision::Opened {
            seat,
            task_id,
            rights,
        } => (seat, task_id, rights),
        other => panic!("{case}: expected Opened, got {other:?}"),
    }
}

fn open_shift(runtime: &Run) -> String {
    opened(shift_tick(runtime), "expected an opened shift").1
}

fn failed(decision: Decision, case: &str) -> String {
    match decision {
        Decision::Failed { error, .. } => error,
        other => panic!("{case}: expected Failed, got {other:?}"),
    }
}

/// A tick whose rights grant fails after the mandate is attached: its error.
fn interrupt_grant(runtime: &Run) -> String {
    let decision = with_next_keeper_rights_grant_failure(|| shift_tick(runtime));
    match decision {
        Decision::Failed { seat, error } if seat == "alpha" => error,
        other => panic!("expected the grant to fail for alpha, got {other:?}"),
    }
}

fn interrupted_shift(runtime: &Run) -> String {
    interrupt_grant(runtime);
    sole_resident(runtime)
}

fn seat_list_row(runtime: &Run) -> Value {
    call(runtime, "orbit.resident.list", json!({})).unwrap()["seats"][0].clone()
}

fn unfilled_stalls(runtime: &Run) -> Vec<Value> {
    let input = json!({"kind": ["resident_stalled"]});
    let attention = call(runtime, "orbit.attention", input).unwrap();
    let items = attention["items"].as_array().expect("attention items");
    let unfilled = |item: &&Value| {
        item["kind"] == "resident_stalled"
            && item["refs"]["seat"] == "alpha"
            && item["detail"]["kind"] == "seat_unfilled"
    };
    items.iter().filter(unfilled).cloned().collect()
}

fn assert_stall(runtime: &Run, needle: &str) {
    let stalls = unfilled_stalls(runtime);
    assert_eq!(stalls.len(), 1, "{stalls:?}");
    let stall = stalls[0]["detail"]["stall"].as_str().unwrap_or_default();
    assert!(stall.contains(needle), "{stalls:?}");
}

/// The seat reads `fill_failed` and stalls on `needle`; returns the list row.
fn assert_fill_failed(runtime: &Run, needle: &str) -> Value {
    let listed = seat_list_row(runtime);
    assert_eq!(listed["status"], "fill_failed", "{listed}");
    assert_stall(runtime, needle);
    listed
}

fn assert_no_default_rights(runtime: &Run, task_id: &str) {
    let shown = show(runtime, task_id);
    assert_eq!(shown["effective_authority"]["rights"], json!([]), "{shown}");
    assert_eq!(shown["authority"]["granted"], json!([]), "{shown}");
}

fn assert_granted_default_rights(runtime: &Run, task_id: &str) {
    let shown = show(runtime, task_id);
    let rights = &shown["effective_authority"]["rights"];
    assert_eq!(rights, &json!(["dispatch", "recover"]), "{shown}");
    let granted = shown["authority"]["granted"].as_array().map(Vec::len);
    assert_eq!(granted, Some(1), "{shown}");
    assert_eq!(shown["authority"]["granted"][0]["via"], "default_rights");
}

fn successful_open_audits(runtime: &Run, task_id: &str) -> Vec<Value> {
    let filter = AuditEventFilter {
        tool_name: Some("resident.keeper.open".into()),
        target_id: Some(task_id.to_string()),
        limit: 20,
        ..Default::default()
    };
    let rows = runtime
        .stored()
        .stores()
        .host_store()
        .read()
        .unwrap()
        .audit_event()
        .list(&filter)
        .unwrap();
    rows.into_iter()
        .filter(|row| row.error_message.is_none())
        .filter_map(|row| {
            let args: Value = serde_json::from_str(row.arguments_json.as_deref()?).ok()?;
            (args["mandate"] == task_id).then_some(args)
        })
        .collect()
}

fn one_open_audit(runtime: &Run, task_id: &str) -> Value {
    let audits = successful_open_audits(runtime, task_id);
    assert_eq!(audits.len(), 1, "{audits:?}");
    audits[0].clone()
}

/// The next tick finishes the interrupted opening on `task_id`, grants the
/// default rights once and records the single audit, which it returns.
fn finish_opening(runtime: &Run, task_id: &str, case: &str) -> Value {
    let (seat, opened_id, rights) = opened(shift_tick(runtime), case);
    assert_eq!(seat, "alpha");
    assert_eq!(opened_id, task_id);
    assert_eq!(rights, dispatch_recover());
    assert_eq!(resident_ids(runtime), vec![task_id.to_string()]);
    assert_granted_default_rights(runtime, task_id);
    let audit = one_open_audit(runtime, task_id);
    assert_eq!(audit["rights"], json!(["dispatch", "recover"]));
    assert_eq!(audit["seat"], "alpha");
    audit
}

/// The opening stayed observe-only: no rights, authority revision 0, and one
/// audit recording no rights.
fn assert_observe_only(runtime: &Run, ids: &[String]) {
    let task_id = &ids[0];
    assert_eq!(resident_ids(runtime), ids);
    assert_no_default_rights(runtime, task_id);
    let shown = show(runtime, task_id);
    assert_eq!(shown["authority"]["revision"], 0, "{shown}");
    let audit = one_open_audit(runtime, task_id);
    assert_eq!(audit["rights"], json!([]));
    assert_eq!(audit["authority_revision"], 0);
}

fn witness_path(runtime: &Run) -> PathBuf {
    runtime
        .base()
        .shared_root()
        .join("resident-default-rights.json")
}

/// A retry with the default-rights witness gone refuses the grant and keeps
/// the one mandate stalled and rightless.
fn assert_refused_without_witness(runtime: &Run, task_id: &str) {
    let error = failed(shift_tick(runtime), "the retry must refuse the grant");
    assert!(error.contains(WITNESS_NEEDLE), "{error}");
    assert_eq!(resident_ids(runtime), vec![task_id.to_string()]);
    assert_no_default_rights(runtime, task_id);
    assert_fill_failed(runtime, WITNESS_NEEDLE);
}

fn fail_opening_audits(temp: &tempfile::TempDir) -> rusqlite::Connection {
    let roots = orbit_config::ConfigRoots::new(
        temp.path().join("home/.orbit"),
        temp.path().join("alpha/.orbit"),
    );
    let database = orbit_config::resolved_audit_db_path(&orbit_common::Env::capture(), &roots);
    let connection = rusqlite::Connection::open(database.unwrap()).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER fail_keeper_open_audit BEFORE INSERT ON audit_events
             WHEN NEW.tool_name = 'resident.keeper.open' AND NEW.status = 'success'
             BEGIN SELECT RAISE(ABORT, 'injected opening audit failure'); END;",
        )
        .unwrap();
    connection
}

fn restore_opening_audits(connection: &rusqlite::Connection) {
    connection
        .execute_batch("DROP TRIGGER fail_keeper_open_audit;")
        .unwrap();
}

fn seat_state_path(runtime: &Run) -> PathBuf {
    runtime
        .base()
        .shared_root()
        .join("state")
        .join("resident-seats.json")
}

fn persisted_seat(runtime: &Run) -> Value {
    let Ok(raw) = std::fs::read_to_string(seat_state_path(runtime)) else {
        return Value::Null;
    };
    let doc: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
    doc["seats"]["alpha"].clone()
}

fn persisted_seat_paused(runtime: &Run) -> bool {
    persisted_seat(runtime)["paused"].as_bool().unwrap_or(false)
}

fn persisted_seat_session(runtime: &Run, field: &str) -> Option<String> {
    persisted_seat(runtime)[field].as_str().map(str::to_string)
}

fn seat_control_decision_exists(runtime: &Run) -> bool {
    runtime
        .base()
        .shared_root()
        .join("state")
        .join("resident-seat-control.json")
        .is_file()
}

fn arm_seat_publication_failure(runtime: &Run) {
    let path = seat_state_path(runtime);
    let parent = path.parent().expect("seat state parent");
    std::fs::create_dir_all(parent).unwrap();
    let canonical = std::fs::canonicalize(parent)
        .unwrap()
        .join(path.file_name().expect("seat state file name"));
    orbit_common::fs::io::fail_next_staged_commit(canonical, false);
}

/// Drop the completion marker a pre-upgrade seat state never had.
fn strip_opening_marker(runtime: &Run) {
    let path = seat_state_path(runtime);
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let record = doc["seats"]["alpha"].as_object_mut().expect("seat record");
    assert!(record.remove("opened_task_id").is_some(), "{record:?}");
    std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
}

/// A seat control whose mandate write fails after the seat decision commits.
fn strand_seat_control(runtime: &Run, action: &str) {
    let refused = with_next_seat_mandate_control_failure(|| seat_control(runtime, action));
    assert!(refused.unwrap_err().contains("injected failure"));
    assert!(seat_control_decision_exists(runtime));
}

/// The seat row and the live mandate's state, which a seat control must keep
/// agreeing: a paused seat pairs with a paused mandate, an unpaused one with
/// an active mandate.
fn seat_and_mandate_state(runtime: &Run, task_id: &str) -> (bool, String) {
    let row = seat_list_row(runtime);
    let mandate = show(runtime, task_id)["state"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    (row["paused"] == json!(true), mandate)
}

fn assert_seat_and_mandate_agree(runtime: &Run, task_id: &str) -> bool {
    let (seat_paused, mandate) = seat_and_mandate_state(runtime, task_id);
    assert_eq!(
        seat_paused,
        mandate == "paused",
        "seat paused={seat_paused} but mandate is {mandate}"
    );
    seat_paused
}

fn narrow_deadline(runtime: &Run, task_id: &str) {
    let input = json!({"task_id": task_id, "deadline": SHORTENED_DEADLINE});
    let narrowed = call(runtime, "orbit.resident.grant", input).unwrap();
    assert_eq!(narrowed["outcome"], "narrowed", "{narrowed}");
}

fn mandate_deadline(runtime: &Run, task_id: &str) -> DateTime<Utc> {
    let artifact = task::get_task_artifact(runtime.stored(), task_id, RESIDENT_MANDATE_ARTIFACT)
        .unwrap()
        .expect("mandate artifact");
    let mandate: Value = serde_json::from_slice(&artifact.content).unwrap();
    mandate["deadline"].as_str().unwrap().parse().unwrap()
}

fn one_mandate_per_seat_and_hand_opened_mandate_unchanged() {
    let temp = temp_dir();
    let runtime = runtime_at(temp.path(), "alpha");

    // `resident.seats` accepts an owned workspace and accepted crew reference (with effort).
    cfg(&runtime, "resident.seats", json!({ "alpha": "sol@high" }));

    // Refuses a workspace this host does not own (unregistered and replica).
    refuse(
        &runtime,
        "resident.seats",
        json!({ "foreign": "sol" }),
        "not owned",
    );

    // Register owned workspaces `alpha` and `beta` plus replica `gamma`, and
    // confirm replica refusal and 1-hour workspace-name stagger for `beta`.
    let now = Utc::now();
    let alpha_root = temp.path().join("alpha");
    let beta_root = temp.path().join("beta");
    let gamma_root = temp.path().join("gamma");
    std::fs::create_dir_all(beta_root.join(".orbit")).unwrap();
    std::fs::create_dir_all(gamma_root.join(".orbit")).unwrap();
    let owner = |name: &str, root: &Path| {
        WorkspaceCheckout::owner(
            format!("ws_{name}"),
            root.to_path_buf(),
            root.join(".orbit"),
        )
    };
    let mut replica = owner("gamma", &gamma_root);
    replica.role = Some(WorkspaceCheckoutRole::Replica);
    replica.owner_machine_id = Some("hm_remote00000001".into());
    let registry = WorkspaceRegistry {
        schema_version: WORKSPACE_REGISTRY_SCHEMA_VERSION,
        workspaces: vec![
            workspace("alpha", "hm_local000000001", now),
            workspace("beta", "hm_local000000001", now),
            workspace("gamma", "hm_remote00000001", now),
        ],
        checkouts: vec![
            owner("alpha", &alpha_root),
            owner("beta", &beta_root),
            replica,
        ],
        ..WorkspaceRegistry::default()
    };
    save_registry_to(&registry, &registry_path_for(&runtime.base().global_root())).unwrap();
    let both = json!({ "alpha": "sol", "gamma": "sol" });
    refuse(&runtime, "resident.seats", both, "not owned");
    cfg(
        &runtime,
        "resident.seats",
        json!({ "beta": "sol@high", "alpha": "sol" }),
    );
    set_shift_start(&runtime, "07:00");
    // Copy seats and shift_start into beta's config and verify +1h stagger.
    std::fs::copy(
        alpha_root.join(".orbit/config.toml"),
        beta_root.join(".orbit/config.toml"),
    )
    .unwrap();
    let beta_runtime = orbit_core::composition::from_roots(
        &runtime.base().global_root(),
        &beta_root.join(".orbit"),
    )
    .unwrap();
    let beta_core = core_of(&beta_runtime);
    set_keeper_enabled(&beta_runtime, true);
    // At 07:30, `beta` (index 1 after `alpha`) has not reached its 08:00 staggered start.
    assert_eq!(
        tick(&beta_core, at(5, 7, 30)),
        Some(skipped("beta", "before_shift_start"))
    );
    // At 08:05, `beta` opens with deadline at tomorrow 08:00.
    let beta_open = tick(&beta_core, at(5, 8, 5)).expect("beta opens at 08:05");
    let (_, beta_shift, _) = opened(beta_open, "expected beta Opened");
    assert_eq!(
        show(&beta_runtime, &beta_shift)["mandate"]["deadline"],
        "2026-12-06T08:00:00Z"
    );

    // Refuses an unaccepted crew reference.
    refuse(
        &runtime,
        "resident.seats",
        json!({ "alpha": "sol@bogus" }),
        "resident.seats",
    );

    // `resident.shift_start` accepts HH:MM and refuses invalid times of day.
    set_shift_start(&runtime, "07:30");
    refuse(
        &runtime,
        "resident.shift_start",
        json!("25:00"),
        "resident.shift_start",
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
    let deadline = Utc.with_ymd_and_hms(2030, 1, 2, 7, 30, 0).unwrap();
    let expired = resident::expire_resident_mandates_past_deadline(&runtime, deadline).unwrap();
    assert!(expired.contains(&first));
    let replacement = attach_mandate(&runtime, Some("alpha"), &["alpha"], "2030-01-03T07:30:00Z")
        .expect("ended seat accepts a replacement mandate");
    assert_ne!(replacement, first);
}

fn seated_creation_releases_admission_before_search_and_clock_probe() {
    let temp = temp_dir();
    super::forge_hold_resume::isolate_native_clock_manager(temp.path());
    let runtime = runtime_at(temp.path(), "alpha");
    cfg(&runtime, "resident.seats", json!({ "alpha": "sol" }));
    let stores = runtime.stored().stores();
    orbit_common::storage::sqlite::with_sqlite_busy_timeout(500, || {
        stores.lexical_index().unwrap().store().unwrap();
    });
    let lock = rusqlite::Connection::open(&runtime.base().persistence().semantic_db).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();

    // Each checkpoint holds the writer until another thread has entered and
    // left the same seat lock. A timeout bounds a regression, never signals success.
    let (seen, checkpoints) = std::sync::mpsc::channel();
    let check_admission = |phase: &'static str| {
        let core = core_of(&runtime);
        let seen = seen.clone();
        move || {
            let (done, completed) = std::sync::mpsc::channel();
            let contender = std::thread::spawn(move || {
                with_seat_admission_for_test(&core, || Ok(())).unwrap();
                done.send(()).unwrap();
            });
            completed
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap_or_else(|error| panic!("seat admission blocked during {phase}: {error}"));
            contender.join().unwrap();
            seen.send(phase).unwrap();
        }
    };
    let core = core_of(&runtime);
    let draft = mandate_draft(Some("alpha"), &["alpha"], "2030-01-02T07:30:00Z");
    let created = task::with_search_index_write_checkpoint(check_admission("index write"), || {
        task::with_search_clock_probe_checkpoint(check_admission("clock probe"), || {
            with_seat_admission_for_test(&core, || create_resident_mandate_for_test(&core, draft))
        })
    })
    .unwrap();
    assert_eq!(
        checkpoints.try_iter().collect::<Vec<_>>(),
        ["index write", "clock probe"]
    );
    assert!(
        stores
            .task_coordination()
            .pending_search_repairs()
            .unwrap()
            .iter()
            .any(|id| id == &created["task_id"])
    );
}

/// A create and an attach that arrive while another writer holds the seat's
/// admission boundary (as a keeper tick does between its scan and its
/// publication) wait for it, then see the mandate it published and are
/// refused, instead of both observing an empty seat.
fn competing_seat_writes_wait_for_admission_and_admit_one_live_mandate() {
    use std::sync::mpsc;
    use std::time::Duration;

    let temp = temp_dir();
    let runtime = runtime_at(temp.path(), "alpha");
    cfg(&runtime, "resident.seats", json!({ "alpha": "sol" }));
    let draft = mandate_draft(Some("alpha"), &["alpha"], "2030-01-02T07:30:00Z");

    let core = core_of(&runtime);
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
                    let created = create_resident_mandate_for_test(core, draft);
                    created_tx.send(created.map_err(|e| e.to_string())).unwrap();
                });
                scope.spawn(move || {
                    let deadline = "2030-01-03T07:30:00Z";
                    let attached = attach_mandate(runtime, Some("alpha"), &["alpha"], deadline);
                    attached_tx.send(attached).unwrap();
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
    let temp = temp_dir();
    let runtime = runtime_at(temp.path(), "alpha");
    let core = core_of(&runtime);
    seat_config(&runtime);

    // With `resident.keeper.enabled` unset, the keeper opens nothing.
    let at_start = at(5, 7, 5);
    assert!(tick(&core, at_start).is_none());

    set_keeper_enabled(&runtime, true);

    // Before start time, keeper skips and `list`/`show` report between shifts.
    assert_eq!(
        tick(&core, at(5, 6, 30)),
        Some(skipped("alpha", "before_shift_start"))
    );
    let listed_empty = seat_list_row(&runtime);
    assert_eq!(listed_empty["seat"], "alpha");
    assert_eq!(listed_empty["status"], "between_shifts");
    let shown_empty = show(&runtime, "alpha");
    assert_eq!(shown_empty["seat"], "alpha");
    assert_eq!(shown_empty["state"], "between_shifts");

    // At/after start time, keeper opens a shift with seat, crew, next-start deadline,
    // default_rights, and a `resident.keeper.open` audit event.
    let opened_shift = tick(&core, at_start).expect("keeper decision");
    let (seat, first_shift, rights) = opened(opened_shift, "the keeper opens the shift");
    assert_eq!(seat, "alpha");
    assert_eq!(rights, dispatch_recover());

    let shown = show(&runtime, &first_shift);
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
    let filter = AuditEventFilter {
        tool_name: Some("resident.keeper.open".into()),
        limit: 5,
        ..Default::default()
    };
    let host = runtime.stored().stores().host_store();
    let audit_rows = host.read().unwrap().audit_event().list(&filter).unwrap();
    assert_eq!(audit_rows.len(), 1);
    let audit_args: Value =
        serde_json::from_str(audit_rows[0].arguments_json.as_deref().unwrap()).unwrap();
    assert_eq!(audit_args["seat"], "alpha");
    assert_eq!(audit_args["mandate"], first_shift);
    assert_eq!(audit_args["rights"], json!(["dispatch", "recover"]));

    // Stop the seat's mandate through `orbit.resident.control`.
    control(&runtime, &first_shift, "stop", "operator maintenance").unwrap();

    // Stopped seat stays stopped across ticks until resumed.
    let next_day = at(6, 7, 5);
    assert_eq!(tick(&core, next_day), Some(skip("seat_stopped")));
    assert_eq!(show(&runtime, "alpha")["state"], "stopped");
    assert_eq!(seat_list_row(&runtime)["status"], "stopped");

    // Pause a seat directly, then resume it.
    let paused = control(&runtime, "alpha", "pause", "holding seat").unwrap();
    assert_eq!(paused["seat"], "alpha");
    assert_eq!(paused["state"], "paused");
    assert_eq!(tick(&core, next_day), Some(skip("seat_paused")));
    assert_eq!(show(&runtime, "alpha")["state"], "paused");

    // Resuming the seat clears both pause and the prior human stop so the keeper opens a new shift.
    let resumed = control(&runtime, "alpha", "resume", "back online").unwrap();
    assert_eq!(resumed["seat"], "alpha");
    assert_eq!(resumed["state"], "active");

    let reopened = tick(&core, next_day).expect("reopened shift");
    let (_, second_shift, _) = opened(reopened, "expected reopened shift");
    assert_ne!(second_shift, first_shift);

    // Expire second shift at its deadline, then corrupt default_rights authorization
    // (hand-edited config without witness record) so the keeper cannot fill the seat.
    let after_second = at(7, 7, 5);
    resident::expire_resident_mandates_past_deadline(&runtime, after_second).unwrap();
    std::fs::remove_file(witness_path(&runtime)).unwrap();

    let failed_fill = tick(&core, after_second).expect("failed fill decision");
    failed(failed_fill, "an unauthorized fill");

    // `resident_stalled` attention covers the unfilled seat.
    let stalls = unfilled_stalls(&runtime);
    assert!(
        !stalls.is_empty(),
        "expected resident_stalled for unfilled seat"
    );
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

    let waiting = "between shifts (waiting for next keeper tick)";
    let listed_due = seat_list_row(&runtime);
    assert_eq!(listed_due["status"], "between_shifts");
    assert!(listed_due["next_start"].is_null(), "{listed_due}");
    assert_eq!(listed_due["reason"], waiting);
    let shown_due = show(&runtime, "alpha");
    assert_eq!(shown_due["state"], "between_shifts");
    assert!(shown_due["next_start"].is_null(), "{shown_due}");
    assert_eq!(shown_due["state_reason"], waiting);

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
    let shown_future = show(&runtime, "alpha");
    let expected = scheduled.with_timezone(&Utc);
    for next_start in [
        listed_future["next_start"]
            .as_str()
            .expect("listed future start"),
        shown_future["next_start"]
            .as_str()
            .expect("shown future start"),
    ] {
        assert_eq!(next_start.parse::<DateTime<Utc>>().unwrap(), expected);
    }
}

/// An ended shift whose assignment has not settled keeps the keeper from
/// opening the seat, and the status `list` and `show` project names that wait
/// instead of a tick. Read at a fixed instant, like the other keeper scenarios.
fn unsettled_outgoing_shift_is_reported_as_the_wait_before_the_next_tick() {
    let (_temp, runtime) = keeper_shift_fixture();
    let core = core_of(&runtime);
    let outgoing = open_shift(&runtime);

    // The deadline passes and the owner records the ended mandate, but its
    // assignment is still settling, as when a live cycle defers the handoff to
    // its finalizer.
    let next_day = at(6, 7, 5);
    record_legacy_deadline_stop(&runtime, &outgoing, next_day);
    let waiting = format!("between shifts (waiting for shift {outgoing} to hand off)");
    let status_at = |now: DateTime<Utc>| {
        resident_seat_status_in_tz_for_test(&core, now, &utc())
            .unwrap()
            .expect("seat status")
    };
    let pending = status_at(next_day);
    assert_eq!(pending["status"], "between_shifts");
    assert!(pending["next_start"].is_null(), "{pending}");
    assert_eq!(pending["reason"], json!(waiting));
    assert_eq!(tick(&core, next_day), Some(skip("handoff_pending")));

    // Once the sweep settles the outgoing assignment, the seat is eligible again.
    resident::expire_resident_mandates_past_deadline(&runtime, next_day).unwrap();
    let settled = status_at(next_day);
    assert!(settled["next_start"].is_null(), "{settled}");
    assert_eq!(
        settled["reason"],
        "between shifts (waiting for next keeper tick)"
    );
    assert!(matches!(
        tick(&core, next_day).expect("keeper decision"),
        Decision::Opened { .. }
    ));
}

/// The status projection at fixed instants on both sides of a date rollover, in
/// a fixed-offset zone: a start shortly before midnight is due just after it
/// only on the day it belongs to, and a start shortly after midnight is still
/// ahead before it.
fn status_is_stable_around_local_midnight() {
    let (_temp, runtime) = keeper_shift_fixture();
    let core = core_of(&runtime);
    let tz = FixedOffset::east_opt(2 * 3600).unwrap();
    let status_at = |now: DateTime<Utc>| {
        resident_seat_status_in_tz_for_test(&core, now, &tz)
            .unwrap()
            .expect("seat status")
    };

    // 00:01 local on Dec 6 is 22:01 UTC on Dec 5.
    let just_after_midnight = at(5, 22, 1);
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
    let late_evening = at(5, 20, 30);
    set_shift_start(&runtime, "00:30");
    let late = status_at(late_evening);
    assert!(late["next_start"].is_null(), "{late}");
    set_shift_start(&runtime, "23:30");
    let evening = status_at(late_evening);
    assert_eq!(evening["next_start"], json!("2026-12-05T21:30:00Z"));

    // The keeper reads the same window: 23:59 is still ahead at 00:01 local,
    // and a 00:00 start is open at 00:01 and records its mandate.
    let tick_local = |now: DateTime<Utc>| {
        run_resident_shift_keeper_tick_in_tz_for_test(&core, now, &tz)
            .unwrap()
            .expect("keeper decision")
    };
    set_shift_start(&runtime, "23:59");
    assert_eq!(tick_local(just_after_midnight), skip("before_shift_start"));
    assert!(resident_ids(&runtime).is_empty());
    set_shift_start(&runtime, "00:00");
    assert!(matches!(
        tick_local(just_after_midnight),
        Decision::Opened { .. }
    ));
}

/// The grant fails after the mandate is attached. The next tick finishes that
/// same opening, and a later tick does not publish another mandate or audit.
fn interrupted_opening_is_finished_on_the_next_tick() {
    let (_temp, runtime) = keeper_shift_fixture();
    let error = interrupt_grant(&runtime);
    assert!(error.contains("injected failure"), "{error}");

    let task_id = sole_resident(&runtime);
    assert_no_default_rights(&runtime, &task_id);
    let retry = "retry pending next keeper tick";
    let listed = assert_fill_failed(&runtime, "injected failure");
    assert_eq!(listed["stalled"], json!(true));
    assert!(listed["next_start"].is_null(), "{listed}");
    assert!(
        listed["reason"]
            .as_str()
            .unwrap_or_default()
            .contains(retry),
        "{listed}"
    );
    let status = &show(&runtime, &task_id)["seat_status"];
    assert_eq!(status["status"], "fill_failed");
    assert!(status["next_start"].is_null(), "{status}");
    assert!(
        status["reason"]
            .as_str()
            .unwrap_or_default()
            .contains(retry),
        "{status}"
    );

    finish_opening(&runtime, &task_id, "expected the same opening to finish");

    assert_eq!(shift_tick(&runtime), skip("seat_filled"));
    assert_eq!(resident_ids(&runtime), vec![task_id.clone()]);
    assert_eq!(successful_open_audits(&runtime, &task_id).len(), 1);
    assert!(unfilled_stalls(&runtime).is_empty());
    let filled = seat_list_row(&runtime);
    assert_eq!(filled["status"], "filled");
    assert_eq!(filled["stalled"], json!(false));
}

/// The same interruption stays incomplete while the witness is gone, and the
/// restored witness grants the original mandate rather than a second one.
/// After a deadline narrowing the unauthorized retry stays stalled too.
fn interrupted_opening_waits_when_the_witness_is_gone() {
    let (_temp, runtime) = keeper_shift_fixture();
    let task_id = interrupted_shift(&runtime);
    let witness = witness_path(&runtime);
    let witness_bytes = std::fs::read(&witness).unwrap();
    std::fs::remove_file(&witness).unwrap();

    assert_refused_without_witness(&runtime, &task_id);
    assert_eq!(seat_list_row(&runtime)["stalled"], json!(true));
    assert!(successful_open_audits(&runtime, &task_id).is_empty());

    std::fs::write(&witness, witness_bytes).unwrap();
    let audit = finish_opening(
        &runtime,
        &task_id,
        "expected the restored witness to finish",
    );
    assert_eq!(audit["mandate"], task_id);
}

/// A failed success-audit insert leaves both fresh and recovered openings
/// stalled until the same mandate's audit can be written.
fn opening_audit_failure_is_retried_without_another_grant() {
    for interrupted in [false, true] {
        let (temp, runtime) = keeper_shift_fixture();
        if interrupted {
            interrupt_grant(&runtime);
        }
        let connection = fail_opening_audits(&temp);
        let error = failed(
            shift_tick(&runtime),
            "the opening audit failure must leave it incomplete",
        );
        assert!(error.contains("opening audit"), "{error}");
        let ids = resident_ids(&runtime);
        assert_eq!(ids.len(), 1);
        let task_id = &ids[0];
        assert_granted_default_rights(&runtime, task_id);
        assert_fill_failed(&runtime, "opening audit");
        assert!(successful_open_audits(&runtime, task_id).is_empty());

        restore_opening_audits(&connection);
        let input = json!({"task_id": task_id, "remove": ["dispatch"]});
        let narrowed = call(&runtime, "orbit.resident.grant", input).unwrap();
        assert_eq!(narrowed["outcome"], "narrowed");
        cfg(&runtime, "resident.seats", json!({"alpha": "sol@low"}));
        let history = task::get_task_history(runtime.stored(), task_id).unwrap();
        std::fs::remove_file(witness_path(&runtime)).unwrap();
        let (_, id, _) = opened(
            shift_tick(&runtime),
            "the same opening must finish after audit recovery",
        );
        assert_eq!(&id, task_id);
        assert_eq!(resident_ids(&runtime), ids);
        assert_eq!(
            task::get_task_history(runtime.stored(), task_id).unwrap(),
            history
        );
        let shown = show(&runtime, task_id);
        assert_eq!(shown["effective_authority"]["rights"], json!(["recover"]));
        assert_eq!(shown["authority"]["revision"], 2);
        assert_eq!(shown["authority"]["granted"].as_array().unwrap().len(), 1);
        let audit = one_open_audit(&runtime, task_id);
        assert_eq!(audit["rights"], json!(["dispatch", "recover"]));
        assert_eq!(audit["authority_revision"], 1);
        assert_eq!(audit["crew"], "sol@high");
        assert!(matches!(shift_tick(&runtime), Decision::Skipped { .. }));
        assert_eq!(successful_open_audits(&runtime, task_id).len(), 1);
        assert!(unfilled_stalls(&runtime).is_empty());
    }
}

/// An opening whose default-rights step completed without widening stays
/// observe-only through a failed seat-state publication, a keeper that exits
/// during the success audit, and a failed audit insert, fresh or after a retried
/// grant, even after the operator configures defaults.
fn observe_only_opening_survives_publication_and_audit_faults() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Fault {
        Publication,
        AuditInterrupt,
        AuditInsert,
    }
    use Fault::*;
    for (fault, retried) in [
        (Publication, false),
        (Publication, true),
        (AuditInterrupt, false),
        (AuditInterrupt, true),
        (AuditInsert, false),
    ] {
        let case = format!("{fault:?} retried={retried}");
        let (temp, runtime) = keeper_shift_fixture();
        set_default_rights(&runtime, json!([]));
        if retried {
            interrupt_grant(&runtime);
        }
        let connection = (fault == AuditInsert).then(|| fail_opening_audits(&temp));
        match fault {
            Publication => {
                arm_seat_publication_failure(&runtime);
                let result = run_resident_shift_keeper_tick_in_tz_for_test(
                    &core_of(&runtime),
                    at(5, 7, 5),
                    &utc(),
                );
                assert!(result.is_err(), "{case}");
            }
            AuditInterrupt => {
                let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    with_next_keeper_opening_audit_interrupt(|| shift_tick(&runtime))
                }));
                assert!(
                    interrupted.is_err(),
                    "{case}: the audit must be interrupted"
                );
            }
            AuditInsert => {
                let error = failed(shift_tick(&runtime), &case);
                assert!(error.contains("opening audit"), "{case}: {error}");
            }
        }
        let ids = resident_ids(&runtime);
        assert_eq!(ids.len(), 1, "{case}");
        assert_no_default_rights(&runtime, &ids[0]);
        if fault != Publication {
            assert!(
                successful_open_audits(&runtime, &ids[0]).is_empty(),
                "{case}"
            );
        }
        if let Some(connection) = &connection {
            restore_opening_audits(connection);
        }

        set_default_rights(&runtime, json!(["dispatch", "recover"]));
        if fault == Publication {
            assert!(
                matches!(shift_tick(&runtime), Decision::Skipped { .. }),
                "{case}"
            );
        } else {
            let (_, id, rights) = opened(shift_tick(&runtime), &case);
            assert_eq!(id, ids[0], "{case}");
            assert!(rights.is_empty(), "{case}: {rights:?}");
        }
        assert_observe_only(&runtime, &ids);
        if fault != Publication {
            assert!(
                matches!(shift_tick(&runtime), Decision::Skipped { .. }),
                "{case}"
            );
            assert_eq!(successful_open_audits(&runtime, &ids[0]).len(), 1, "{case}");
        }
        if fault == AuditInsert {
            assert!(unfilled_stalls(&runtime).is_empty());
        }
    }

    // The grant step itself failed before completing: the retry is the first
    // grant, so it applies the defaults configured by then.
    let (_temp, runtime) = keeper_shift_fixture();
    set_default_rights(&runtime, json!([]));
    let task_id = interrupted_shift(&runtime);
    set_default_rights(&runtime, json!(["dispatch", "recover"]));
    let audit = finish_opening(&runtime, &task_id, "the interrupted opening must finish");
    assert_eq!(audit["authority_revision"], 1);
}

/// A finished opening whose seat state predates the completion marker stays
/// filled and unstalled with the keeper on or off, and reads write nothing. An
/// opening that never recorded its audit still reports its grant, also unwritten.
fn pre_upgrade_finished_opening_stays_filled() {
    let (_temp, runtime) = keeper_shift_fixture();
    open_shift(&runtime);
    strip_opening_marker(&runtime);
    let before = std::fs::read(seat_state_path(&runtime)).unwrap();

    for enabled in [true, false] {
        set_keeper_enabled(&runtime, enabled);
        let listed = seat_list_row(&runtime);
        assert_eq!(listed["status"], "filled", "{listed}");
        assert_eq!(listed["stalled"], json!(false), "{listed}");
        let task_id = listed["task_id"].as_str().expect("task id").to_string();
        let shown = show(&runtime, &task_id);
        assert_eq!(shown["seat_status"]["status"], "filled", "{shown}");
        assert_eq!(shown["seat_status"]["stalled"], json!(false), "{shown}");
        assert!(unfilled_stalls(&runtime).is_empty());
    }
    assert_eq!(std::fs::read(seat_state_path(&runtime)).unwrap(), before);

    // The first post-upgrade tick leaves the finished opening alone.
    set_keeper_enabled(&runtime, true);
    assert_eq!(shift_tick(&runtime), skip("seat_filled"));

    let (_temp, runtime) = keeper_shift_fixture();
    let task_id = interrupted_shift(&runtime);
    let before = std::fs::read(seat_state_path(&runtime)).unwrap();
    assert_fill_failed(&runtime, "");
    set_keeper_enabled(&runtime, false);
    let listed = seat_list_row(&runtime);
    assert_eq!(listed["status"], "fill_failed", "{listed}");
    assert_eq!(listed["stalled"], json!(true), "{listed}");
    assert_no_default_rights(&runtime, &task_id);
    assert!(successful_open_audits(&runtime, &task_id).is_empty());
    assert_eq!(std::fs::read(seat_state_path(&runtime)).unwrap(), before);
}

/// An operator shortens the deadline of an interrupted keeper opening. The
/// rewritten mandate is still that opening: the next tick finishes it on the
/// same task with the shortened deadline, or stays stalled when the default
/// rights are no longer authorized, and publishes no second mandate.
fn interrupted_opening_survives_a_deadline_narrowing() {
    let shortened: DateTime<Utc> = SHORTENED_DEADLINE.parse().unwrap();

    let (_temp, runtime) = keeper_shift_fixture();
    let task_id = interrupted_shift(&runtime);
    narrow_deadline(&runtime, &task_id);
    assert_eq!(mandate_deadline(&runtime, &task_id), shortened);
    assert_fill_failed(&runtime, "");

    finish_opening(
        &runtime,
        &task_id,
        "expected the narrowed opening to finish",
    );
    assert_eq!(mandate_deadline(&runtime, &task_id), shortened);
    assert!(unfilled_stalls(&runtime).is_empty());
    assert_eq!(seat_list_row(&runtime)["status"], "filled");

    let (_temp, runtime) = keeper_shift_fixture();
    let task_id = interrupted_shift(&runtime);
    narrow_deadline(&runtime, &task_id);
    std::fs::remove_file(witness_path(&runtime)).unwrap();
    assert_refused_without_witness(&runtime, &task_id);
    assert_eq!(mandate_deadline(&runtime, &task_id), shortened);
}

/// A mandate an operator opened for the seat is not a keeper opening, before
/// or after its deadline is shortened: the keeper leaves it alone and grants
/// it nothing.
fn narrowed_hand_opened_mandate_is_not_a_keeper_opening() {
    let (_temp, runtime) = keeper_shift_fixture();
    let task_id = attach_mandate(&runtime, Some("alpha"), &["alpha"], "2026-12-06T07:30:00Z")
        .expect("hand-opened seat mandate");
    narrow_deadline(&runtime, &task_id);
    assert_eq!(shift_tick(&runtime), skip("seat_filled"));
    assert_eq!(resident_ids(&runtime), vec![task_id.clone()]);
    assert_no_default_rights(&runtime, &task_id);
    assert!(successful_open_audits(&runtime, &task_id).is_empty());
    assert!(unfilled_stalls(&runtime).is_empty());
}

/// Park `holder` between its mandate write and its seat write, start `rival`
/// through the same dispatch, and prove the rival does not run until the
/// holder finishes. Every wait is bounded. Returns the settled seat paused flag
/// and mandate state after both controls succeed.
fn race_seat_controls_in_the_gap(
    runtime: &Run,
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
    let task_id = open_shift(&runtime);
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));

    // Pause then resume, in order.
    seat_control(&runtime, "pause").unwrap();
    assert!(assert_seat_and_mandate_agree(&runtime, &task_id));
    seat_control(&runtime, "resume").unwrap();
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));
    let replayed_controls: Vec<Value> = history_notes(&runtime, &task_id)
        .iter()
        .filter_map(|note| serde_json::from_str(note).ok())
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
    let core = core_of(&runtime);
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
    strand_seat_control(&runtime, "pause");
    assert!(!persisted_seat_paused(&runtime));
    seat_control(&runtime, "pause").unwrap();
    assert!(assert_seat_and_mandate_agree(&runtime, &task_id));

    // The same for resume: a failed mandate write keeps the seat paused.
    strand_seat_control(&runtime, "resume");
    assert!(persisted_seat_paused(&runtime));
    seat_control(&runtime, "resume").unwrap();
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));
}

fn read_only_seat_recovery_and_control() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        struct RestorePermissions(PathBuf, std::fs::Permissions);
        impl Drop for RestorePermissions {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, self.1.clone());
            }
        }

        let (_temp, runtime) = keeper_shift_fixture();
        let task_id = open_shift(&runtime);
        let state = runtime.base().shared_root().join("state");
        let lock = state.join(".resident-seats.json.lock");
        std::fs::remove_file(&lock).unwrap();
        let original = std::fs::metadata(&state).unwrap().permissions();
        let guard = RestorePermissions(state.clone(), original);
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert!(std::fs::write(state.join("permission-probe"), "").is_err());

        let shown = resident::show_resident_mandate(&runtime, &task_id).unwrap();
        assert_eq!(shown["state"], "active");
        let cards = resident::list_resident_mandate_cards(&runtime, true).unwrap();
        assert!(cards.iter().any(|card| card["task_id"] == task_id));
        assert!(!lock.exists());
        assert!(seat_control(&runtime, "pause").is_err());
        assert!(!lock.exists());
        drop(guard);

        // A committed but unapplied pause must not be exposed as active.
        strand_seat_control(&runtime, "pause");
        std::fs::remove_file(&lock).unwrap();
        let original = std::fs::metadata(&state).unwrap().permissions();
        let guard = RestorePermissions(state.clone(), original);
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o555)).unwrap();
        for error in [
            resident::show_resident_mandate(&runtime, &task_id).unwrap_err(),
            resident::list_resident_mandate_cards(&runtime, true).unwrap_err(),
        ] {
            assert!(
                matches!(error, orbit_common::OrbitError::StorageAccessDenied { .. }),
                "{error:?}"
            );
        }
        assert!(seat_control_decision_exists(&runtime));
        assert!(!lock.exists());
        drop(guard);

        let shown = resident::show_resident_mandate(&runtime, &task_id).unwrap();
        assert_eq!(shown["state"], "paused");
        assert!(persisted_seat_paused(&runtime));
        assert!(!seat_control_decision_exists(&runtime));
        assert!(lock.exists(), "recovery must take the seat lock");
    }
}

fn stall_reads_recover_pending_seat_control() {
    for attention in [false, true] {
        let (_temp, runtime) = keeper_shift_fixture();
        interrupted_shift(&runtime);
        assert!(unfilled_seat_stall_for_test(&runtime).unwrap());
        for (action, expected) in [("pause", false), ("resume", true)] {
            arm_seat_publication_failure(&runtime);
            assert!(
                seat_control(&runtime, action)
                    .unwrap_err()
                    .contains("injected staged publication failure")
            );
            assert!(seat_control_decision_exists(&runtime));
            if attention {
                assert_eq!(!unfilled_stalls(&runtime).is_empty(), expected);
            } else {
                assert_eq!(unfilled_seat_stall_for_test(&runtime).unwrap(), expected);
            }
            assert!(!seat_control_decision_exists(&runtime));
            assert_eq!(persisted_seat_paused(&runtime), !expected);
        }
    }

    // Attention must recover before scanning active mandates, too.
    let (_temp, runtime) = keeper_shift_fixture();
    interrupted_shift(&runtime);
    strand_seat_control(&runtime, "pause");
    let response = call(
        &runtime,
        "orbit.attention",
        json!({"kind": ["resident_stalled"]}),
    )
    .unwrap();
    assert!(
        response["items"].as_array().unwrap().is_empty(),
        "{response}"
    );
    assert!(!seat_control_decision_exists(&runtime));
}

fn observational_owner_refuses_pending_seat_control() {
    let (temp, runtime) = keeper_shift_fixture();
    interrupted_shift(&runtime);
    let roots = orbit_core::runtime::OrbitRuntimeRoots {
        global_root: temp.path().join("home/.orbit"),
        shared_root: temp.path().join("alpha/.orbit"),
        local_root: temp.path().join("alpha/.orbit"),
    };
    let observed = orbit_core::composition::Opening::initialize_observational(
        &orbit_common::Env::capture(),
        roots,
        None,
    )
    .unwrap()
    .into_run()
    .unwrap();
    assert!(observed.stored().is_write_free());
    let lock = runtime
        .base()
        .shared_root()
        .join("state/.resident-seats.json.lock");
    std::fs::remove_file(&lock).unwrap();
    assert!(unfilled_seat_stall_for_test(&observed).unwrap());
    assert!(!lock.exists());
    strand_seat_control(&runtime, "pause");
    std::fs::remove_file(&lock).unwrap();
    let error = unfilled_seat_stall_for_test(&observed)
        .unwrap_err()
        .to_string();
    assert!(error.contains("resident-seat-control.json"), "{error}");
    assert!(seat_control_decision_exists(&runtime));
    assert!(!lock.exists());
}

/// Failing `resident-seats.json` after the mandate stage must not leave a
/// readable split. Pause completes on retry. Resume stays paused for a due
/// cycle until a read finishes the same decision once.
fn failed_seat_publication_keeps_seat_and_mandate_together() {
    // Cycle leases are checked against the real clock, so this scenario runs in
    // real time. The shift starts at the minute `now` falls in, so its seat
    // deadline is that minute tomorrow, a day out. A fixed instant lapses once
    // the clock passes it, and a midnight start lapses across UTC midnight.
    let (_temp, runtime) = keeper_shift_fixture();
    let now = Utc::now();
    set_shift_start(&runtime, &now.format("%H:%M").to_string());
    let (_, task_id, _) = opened(shift_tick_at(&runtime, now), "expected an opened shift");
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));

    let publication_failure = "injected staged publication failure";
    arm_seat_publication_failure(&runtime);
    let refused = seat_control(&runtime, "pause").unwrap_err();
    assert!(refused.contains(publication_failure), "{refused}");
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
    assert!(refused.contains(publication_failure), "{refused}");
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
    let run_id = cycle_run(&runtime, &task_id, "failed-seat-resume");
    let blocked = resident::begin_resident_cycle(&runtime, &run_id, Utc::now()).unwrap_err();
    assert!(
        blocked.to_string().contains(publication_failure),
        "{blocked}"
    );
    assert!(persisted_seat_paused(&runtime));
    assert_eq!(
        control_actions(&control_notes(&runtime, &task_id), "resume").len(),
        1
    );
    assert_eq!(
        granted_cycles(&runtime, &task_id),
        0,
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

    let started = resident::begin_resident_cycle(&runtime, &run_id, Utc::now()).unwrap();
    assert_eq!(started["cycle_count"], 1, "{started}");
    assert_eq!(granted_cycles(&runtime, &task_id), 1);
}

/// Failing seat publication after the seat pause or resume has already reached
/// mandate history, followed by a newer direct control by task ID, must settle
/// the seat to the latest control without duplicate history and admit or block
/// cycles accordingly.
fn failed_seat_publication_respects_newer_direct_controls() {
    let publication_failure = "injected staged publication failure";

    // 1. Seat pause reaches history, seat publication fails, then direct resume
    //    by task ID lands before any read. Recovery through cycle admission
    //    must keep the seat active, admit the cycle and append no duplicate.
    let (_temp, runtime) = keeper_shift_fixture();
    let now = Utc::now();
    set_shift_start(&runtime, &now.format("%H:%M").to_string());
    let (_, task_id, _) = opened(shift_tick_at(&runtime, now), "expected an opened shift");
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));

    arm_seat_publication_failure(&runtime);
    let refused = seat_control(&runtime, "pause").unwrap_err();
    assert!(refused.contains(publication_failure), "{refused}");
    assert!(seat_control_decision_exists(&runtime));
    assert!(!persisted_seat_paused(&runtime));
    assert_eq!(
        control_actions(&control_notes(&runtime, &task_id), "pause").len(),
        1
    );

    control(&runtime, &task_id, "resume", "direct resume").unwrap();
    assert_eq!(control_notes(&runtime, &task_id).len(), 2);

    let run_id = cycle_run(&runtime, &task_id, "admit-after-direct-resume");
    let started = resident::begin_resident_cycle(&runtime, &run_id, Utc::now()).unwrap();
    assert_eq!(started["cycle_count"], 1, "{started}");
    assert_eq!(granted_cycles(&runtime, &task_id), 1);
    assert!(!seat_control_decision_exists(&runtime));
    assert!(!persisted_seat_paused(&runtime));
    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));
    let notes = control_notes(&runtime, &task_id);
    assert_eq!(notes.len(), 2, "no duplicate control history: {notes:?}");
    assert_eq!(notes[0]["action"], "pause");
    assert_eq!(notes[1]["action"], "resume");

    // 2. Seat resume reaches history, seat publication fails, then direct pause
    //    by task ID lands before any read. Recovery must keep the seat paused,
    //    refuse cycle admission and append no duplicate.
    let (_temp, runtime) = keeper_shift_fixture();
    let now = Utc::now();
    set_shift_start(&runtime, &now.format("%H:%M").to_string());
    let (_, task_id, _) = opened(shift_tick_at(&runtime, now), "expected an opened shift");
    seat_control(&runtime, "pause").unwrap();
    assert!(assert_seat_and_mandate_agree(&runtime, &task_id));

    arm_seat_publication_failure(&runtime);
    let refused = seat_control(&runtime, "resume").unwrap_err();
    assert!(refused.contains(publication_failure), "{refused}");
    assert!(seat_control_decision_exists(&runtime));
    assert!(persisted_seat_paused(&runtime));
    assert_eq!(
        control_actions(&control_notes(&runtime, &task_id), "resume").len(),
        1
    );

    control(&runtime, &task_id, "pause", "direct pause").unwrap();
    assert_eq!(control_notes(&runtime, &task_id).len(), 3);

    let run_id = cycle_run(&runtime, &task_id, "skip-after-direct-pause");
    let skipped = resident::begin_resident_cycle(&runtime, &run_id, Utc::now()).unwrap();
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "mandate_not_active", "{skipped}");
    assert_eq!(granted_cycles(&runtime, &task_id), 0);
    assert!(!seat_control_decision_exists(&runtime));
    assert!(persisted_seat_paused(&runtime));
    assert!(assert_seat_and_mandate_agree(&runtime, &task_id));
    let notes = control_notes(&runtime, &task_id);
    assert_eq!(notes.len(), 3, "no duplicate control history: {notes:?}");
    assert_eq!(notes[0]["action"], "pause");
    assert_eq!(notes[1]["action"], "resume");
    assert_eq!(notes[2]["action"], "pause");

    // 3. Recovery triggered by a status read before cycle admission also
    //    honours the newer direct resume and admits the subsequent cycle.
    let (_temp, runtime) = keeper_shift_fixture();
    let now = Utc::now();
    set_shift_start(&runtime, &now.format("%H:%M").to_string());
    let (_, task_id, _) = opened(shift_tick_at(&runtime, now), "expected an opened shift");

    arm_seat_publication_failure(&runtime);
    let refused = seat_control(&runtime, "pause").unwrap_err();
    assert!(refused.contains(publication_failure), "{refused}");
    control(&runtime, &task_id, "resume", "direct resume").unwrap();

    assert!(!assert_seat_and_mandate_agree(&runtime, &task_id));
    assert!(!seat_control_decision_exists(&runtime));
    assert!(!persisted_seat_paused(&runtime));
    let run_id = cycle_run(&runtime, &task_id, "admit-after-read-recovery");
    let started = resident::begin_resident_cycle(&runtime, &run_id, Utc::now()).unwrap();
    assert_eq!(started["cycle_count"], 1, "{started}");
    assert_eq!(control_notes(&runtime, &task_id).len(), 2);
}

fn superseded_seat_decisions_do_not_block_recovery() {
    // Exercise each entry point with its own genuinely committed decision,
    // interrupted before mandate replay and overtaken by a direct stop.
    for entry in ["show", "list", "cards", "status", "keeper", "control"] {
        let (_temp, runtime) = keeper_shift_fixture();
        let task_id = open_shift(&runtime);
        strand_seat_control(&runtime, "pause");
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
                resident_seat_status_in_tz_for_test(&core_of(&runtime), Utc::now(), &utc())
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
    let task_id = open_shift(&runtime);
    strand_seat_control(&runtime, "pause");
    control(&runtime, &task_id, "pause", "testing").unwrap();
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
    let (_temp, runtime) = keeper_shift_fixture();
    let task_id = open_shift(&runtime);
    seat_control(&runtime, "pause").unwrap();
    strand_seat_control(&runtime, "resume");
    for action in ["resume", "pause"] {
        control(&runtime, &task_id, action, "testing").unwrap();
    }
    let run_id = cycle_run(&runtime, &task_id, "overtaken-seat-resume");
    let blocked = resident::begin_resident_cycle(&runtime, &run_id, Utc::now()).unwrap();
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
        let task_id = open_shift(&runtime);
        if action == "resume" {
            seat_control(&runtime, "pause").unwrap();
        }
        strand_seat_control(&runtime, action);
        let controls = if action == "resume" {
            ["resume", "pause"]
        } else {
            ["pause", "resume"]
        };
        for direct_action in controls {
            control(&runtime, &task_id, direct_action, "testing").unwrap();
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

/// A seat pause or resume records the session that acted: on the live
/// mandate's control entry while a mandate is live, on the seat record when
/// none is, and a session-less control clears the seat's earlier session.
/// A mandate-ID control keeps recording its session as before.
fn seat_control_records_the_session_that_acted() {
    let (_temp, runtime) = keeper_shift_fixture();
    let task_id = open_shift(&runtime);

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
    seat_control_with_session(&runtime, &hand_opened, "pause", "sess-mandate").unwrap();
    let mandate_paused = control_actions(&control_notes(&runtime, &hand_opened), "pause");
    assert_eq!(mandate_paused.len(), 1, "{mandate_paused:?}");
    assert_eq!(mandate_paused[0]["by_session"], "sess-mandate");
}

/// A resident stop settles the assignment while a keeper tick holds the seat
/// admission boundary and scans the bundle: an in-progress assignment moves to
/// review without needing admission, and a proposed one is walked to
/// in-progress before the bundle lock, so the scan's read is never held up by
/// a settlement that waits on admission.
fn resident_handoff_does_not_invert_with_the_keeper_scan() {
    use std::sync::mpsc;
    use std::time::Duration;

    let temp = temp_dir();
    let runtime = runtime_at(temp.path(), "alpha");
    let core = core_of(&runtime);
    let bound = Duration::from_secs(60);

    // In progress: the review write completes while admission is held.
    let live = attach_mandate(&runtime, None, &["alpha"], "2030-01-02T07:30:00Z").unwrap();
    let start = TaskUpdateParams {
        plan: Some("Keep the workspace delivering.".into()),
        status: Some(orbit_types::task::TaskStatus::InProgress),
        ..Default::default()
    };
    task::update_task_as_human(&runtime, &live, start, "human:daniel".into()).unwrap();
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
    let temp = temp_dir();
    let runtime = runtime_at(temp.path(), "alpha");
    cfg(&runtime, "resident.seats", json!({ "alpha": "sol" }));
    let occupant = attach_mandate(&runtime, Some("alpha"), &["alpha"], "2030-01-02T07:30:00Z")
        .expect("the seat's first mandate is admitted");

    // An untagged assignment takes a seated mandate through the artifact
    // tool: the untagged task skips the seat check, as intended.
    let untagged = |title: &str, deadline: &str| {
        let params = TaskAddParams {
            title: title.into(),
            ..Default::default()
        };
        let task = task::add_task(&runtime, params).unwrap();
        let mandate = mandate_draft(Some("alpha"), &["alpha"], deadline);
        let source = temp.path().join("alpha/.orbit/tmp");
        std::fs::create_dir_all(&source).unwrap();
        let source_path = source.join(format!("{}.json", task.id));
        std::fs::write(&source_path, mandate.to_string()).unwrap();
        let input = json!({
            "action": "put",
            "id": task.id,
            "path": RESIDENT_MANDATE_ARTIFACT,
            "source_path": source_path,
        });
        call(&runtime, "orbit.task.artifact", input)
            .expect("an untagged task takes the mandate artifact");
        task.id
    };
    let start = |id: &str| {
        let input = json!({
            "id": id,
            "status": "in-progress",
            "tags": [RESIDENT_TAG, "seat-start"],
            "plan": "Keep the workspace delivering.",
        });
        call(&runtime, "orbit.task.update", input)
    };

    let blocked = untagged("Seat start refused", "2030-01-03T07:30:00Z");
    let error = start(&blocked).expect_err("an occupied seat refuses the guarded start");
    assert!(
        error.contains("already has a live mandate") && error.contains(&occupant),
        "{error}"
    );
    let unchanged = task::get_task(runtime.stored(), &blocked).unwrap();
    assert!(unchanged.tags.is_empty(), "{:?}", unchanged.tags);
    assert_eq!(unchanged.status.cli_name(), "proposed");
    assert!(unchanged.plan.is_empty());

    // Once the occupant ends, the same start is admitted and keeps its edits.
    let deadline = Utc.with_ymd_and_hms(2030, 1, 2, 7, 30, 0).unwrap();
    resident::expire_resident_mandates_past_deadline(&runtime, deadline).unwrap();
    start(&blocked).expect("a free seat admits the guarded start");
    let started = task::get_task(runtime.stored(), &blocked).unwrap();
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
    let shift = open_shift(&alpha);
    let beta = runtime_at(temp.path(), "beta");
    let draft = mandate_draft(Some("alpha"), &["alpha"], "2030-01-02T07:30:00Z");

    let created = create_resident_mandate_for_test(&core_of(&beta), draft)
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
    let core = core_of(&runtime);

    // 1. Newly written deadline stop archives a clean seated shift and does not block the keeper.
    let first_shift = open_shift(&runtime);
    let after_first = at(6, 7, 5);
    let expired = resident::expire_resident_mandates_past_deadline(&runtime, after_first).unwrap();
    assert_eq!(expired, vec![first_shift.clone()]);
    assert_eq!(assignment_status(&runtime, &first_shift), "archived");
    let first_stop_note = last_control_note(&runtime, &first_shift, "deadline stop");
    assert_eq!(
        first_stop_note["stop_cause"], "deadline",
        "{first_stop_note}"
    );

    let second = tick(&core, after_first).expect("keeper opens after typed deadline stop");
    let (_, second_shift, _) = opened(
        second,
        "expected second shift opened after typed deadline stop",
    );
    assert_ne!(second_shift, first_shift);

    // 2. Pre-change persisted fixture omitting `stop_cause` is classified identically.
    let after_second = at(7, 7, 5);
    record_legacy_deadline_stop(&runtime, &second_shift, after_second);
    resident::expire_resident_mandates_past_deadline(&runtime, after_second).unwrap();
    assert_eq!(assignment_status(&runtime, &second_shift), "archived");
    let third = tick(&core, after_second).expect("keeper opens after legacy deadline stop");
    let (_, third_shift, _) = opened(
        third,
        "expected third shift opened after legacy deadline stop",
    );
    assert_ne!(third_shift, second_shift);

    // 3. Human stop whose reason starts with `"deadline:"` is NOT a deadline stop:
    //    it omits `stop_cause`, moves to `review` (not archived), and blocks the keeper.
    control(
        &runtime,
        &third_shift,
        "stop",
        "deadline: operator ended shift early",
    )
    .unwrap();
    assert_eq!(assignment_status(&runtime, &third_shift), "review");
    let human_stop_note = last_control_note(&runtime, &third_shift, "human stop");
    assert!(
        human_stop_note.get("stop_cause").is_none(),
        "human stop omits stop_cause: {human_stop_note}"
    );
    assert_eq!(human_stop_note["human_actor"], true, "{human_stop_note}");

    assert_eq!(tick(&core, at(8, 7, 5)), Some(skip("seat_stopped")));
    assert_eq!(show(&runtime, "alpha")["state"], "stopped");
}

// Replace the blob with a directory so its read fails even when tests run as root.
fn make_artifact_unreadable(runtime: &Run, id: &str, path: &str) {
    let registry =
        TaskRegistryStore::open(&task_registry_path(&runtime.base().global_root())).unwrap();
    let bundle = registry
        .canonical_task_bundle_path(&runtime.base().workspace_id().unwrap(), id)
        .unwrap();
    let entry = task::get_task_artifact_manifest(runtime.stored(), id)
        .unwrap()
        .into_iter()
        .find(|entry| entry.path == path)
        .unwrap();
    let blob = bundle.join("artifacts").join(entry.blob);
    std::fs::rename(&blob, blob.with_extension("saved")).unwrap();
    std::fs::create_dir(&blob).unwrap();
    assert!(task::get_task_artifact(runtime.stored(), id, path).is_err());
}

fn missing_and_unreadable_mandates_fail_closed() {
    let (_temp, runtime) = keeper_shift_fixture();
    let core = core_of(&runtime);
    let missing = task::add_task(
        &runtime,
        TaskAddParams {
            title: "No mandate".into(),
            ..Default::default()
        },
    )
    .unwrap();
    call(
        &runtime,
        "orbit.task.update",
        json!({"id": missing.id, "tags": [RESIDENT_TAG]}),
    )
    .expect("tagging a task with no mandate succeeds");
    assert!(
        task::get_task_artifact(runtime.stored(), &missing.id, RESIDENT_MANDATE_ARTIFACT)
            .unwrap()
            .is_none()
    );
    let live = attach_mandate(&runtime, Some("alpha"), &["alpha"], "2030-01-02T07:30:00Z")
        .expect("the missing mandate is skipped by the seat scan");

    // Prepare an untagged task so its tag admission reads the stored artifact.
    let candidate = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Unreadable stored mandate".into(),
            ..Default::default()
        },
    )
    .unwrap();
    task::update_task_as_human(
        &runtime,
        &candidate.id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                RESIDENT_MANDATE_ARTIFACT,
                mandate_draft(Some("alpha"), &["alpha"], "2030-01-03T07:30:00Z").to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    make_artifact_unreadable(&runtime, &candidate.id, RESIDENT_MANDATE_ARTIFACT);
    assert!(
        call(
            &runtime,
            "orbit.task.update",
            json!({"id": candidate.id, "tags": [RESIDENT_TAG]})
        )
        .is_err()
    );

    make_artifact_unreadable(&runtime, &live, RESIDENT_MANDATE_ARTIFACT);
    assert!(attach_mandate(&runtime, Some("alpha"), &["alpha"], "2030-01-03T07:30:00Z").is_err());
    assert!(run_resident_shift_keeper_tick_in_tz_for_test(&core, at(5, 7, 5), &utc()).is_err());
}

fn unreadable_keeper_opening_fails_closed() {
    let (_temp, runtime) = keeper_shift_fixture();
    let core = core_of(&runtime);
    let live = attach_mandate(&runtime, Some("alpha"), &["alpha"], "2030-01-02T07:30:00Z").unwrap();
    let opening = "resident/keeper-opening.json";
    task::update_task_as_human(
        &runtime,
        &live,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(opening, "{}")],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    make_artifact_unreadable(&runtime, &live, opening);
    assert!(run_resident_shift_keeper_tick_in_tz_for_test(&core, at(5, 7, 5), &utc()).is_err());
    assert!(attach_mandate(&runtime, Some("alpha"), &["alpha"], "2030-01-03T07:30:00Z").is_err());
}

fn settled_shift_ignores_unrelated_artifacts() {
    for path in ["notes/attachment.txt", "resident/keeper-opening.json"] {
        let (_temp, runtime) = keeper_shift_fixture();
        let core = core_of(&runtime);
        let outgoing = open_shift(&runtime);
        if path == "notes/attachment.txt" {
            task::update_task_as_human(
                &runtime,
                &outgoing,
                TaskUpdateParams {
                    upsert_artifacts: vec![TaskArtifact::from_text(path, "attachment")],
                    ..Default::default()
                },
                "human:daniel".into(),
            )
            .unwrap();
        }
        let next_day = at(6, 7, 5);
        resident::expire_resident_mandates_past_deadline(&runtime, next_day).unwrap();
        make_artifact_unreadable(&runtime, &outgoing, path);
        let (_, successor, _) = opened(tick(&core, next_day).unwrap(), path);
        assert_ne!(successor, outgoing);
        assert!(
            attach_mandate(&runtime, Some("alpha"), &["alpha"], "2030-01-08T07:30:00Z").is_err()
        );
    }
}

fn manual_admission_ignores_settled_opening() {
    let (_temp, runtime) = keeper_shift_fixture();
    let outgoing = open_shift(&runtime);
    resident::expire_resident_mandates_past_deadline(&runtime, at(6, 7, 5)).unwrap();
    make_artifact_unreadable(&runtime, &outgoing, "resident/keeper-opening.json");
    let successor = attach_mandate(&runtime, Some("alpha"), &["alpha"], "2030-01-08T07:30:00Z")
        .expect("settled opening must not block manual admission");
    assert_ne!(successor, outgoing);
}

/// Failing `resident/mandate.json` attachment during the atomic opening write
/// leaves no stray `resident` task behind, and the next tick opens exactly one
/// shift task carrying both mandate and keeper-opening artifacts.
fn mandate_attachment_failure_leaves_one_shift_task() {
    let (_temp, runtime) = keeper_shift_fixture();
    let error = failed(
        with_next_keeper_mandate_attachment_failure(|| shift_tick(&runtime)),
        "expected mandate attachment failure",
    );
    assert!(
        error.contains("injected initial artifact write failure"),
        "{error}"
    );
    assert!(
        resident_ids(&runtime).is_empty(),
        "atomic opening failure must leave no stray resident task: {:?}",
        resident_ids(&runtime)
    );
    assert_fill_failed(&runtime, "injected initial artifact write failure");

    let (seat, task_id, rights) = opened(
        shift_tick(&runtime),
        "expected the retry tick to open one shift task",
    );
    assert_eq!(seat, "alpha");
    assert_eq!(rights, dispatch_recover());
    assert_eq!(resident_ids(&runtime), vec![task_id.clone()]);
    for path in [RESIDENT_MANDATE_ARTIFACT, "resident/keeper-opening.json"] {
        let artifact = task::get_task_artifact(runtime.stored(), &task_id, path)
            .unwrap()
            .unwrap_or_else(|| panic!("expected {path} on {task_id}"));
        assert_eq!(
            artifact.created_by.as_deref(),
            Some("resident-shift-keeper"),
            "{path}"
        );
    }
    assert_granted_default_rights(&runtime, &task_id);
    assert_eq!(one_open_audit(&runtime, &task_id)["mandate"], task_id);
    assert_eq!(shift_tick(&runtime), skip("seat_filled"));
    assert_eq!(resident_ids(&runtime), vec![task_id.clone()]);
    assert_eq!(successful_open_audits(&runtime, &task_id).len(), 1);
    assert!(unfilled_stalls(&runtime).is_empty());
    let filled = seat_list_row(&runtime);
    assert_eq!(filled["status"], "filled");
    assert_eq!(filled["stalled"], json!(false));
}

/// The dashboard's own pause request, from a server that has no terminal and
/// no name, over a session with `operator` capability.
fn dashboard_pause(runtime: &Run, operator: bool, target: &str) -> Result<(), String> {
    let server = with_actor(
        runtime.clone(),
        ActorIdentity::unidentified(Some("daniel".into())),
    );
    let core = core_for_session(server, Session::new(operator));
    dashboard_pause_over(&core, target)
}

fn dashboard_pause_over(core: &orbit_core::Core, target: &str) -> Result<(), String> {
    let fields = json!({"task_id": target, "action": "pause", "reason": "from the view"});
    let write = resident::DashboardWrite::Control(fields.as_object().unwrap().clone());
    resident::exec(
        core,
        resident::Command::Dashboard(DashboardOrigin::default(), Box::new(write)),
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

fn lazy_headless_core(runtime: &Run) -> orbit_core::Core {
    let roots = OrbitRuntimeRoots {
        global_root: runtime.base().global_root(),
        shared_root: runtime.base().shared_root(),
        local_root: runtime.base().local_root(),
    };
    let env =
        orbit_common::Env::from_vars([("HOME", runtime.base().global_root().parent().unwrap())]);
    Opening::unbound(&env, &roots, None)
        .unwrap()
        .with_actor(ActorIdentity::unidentified(Some("daniel".into())))
        .into_service_core()
}

fn last_control(runtime: &Run, task_id: &str) -> (String, bool) {
    let note = control_notes(runtime, task_id)
        .pop()
        .expect("a control entry");
    (
        note["by"].as_str().unwrap_or_default().to_string(),
        note["human_actor"] == true,
    )
}

/// An operator's press on a dashboard without a terminal is the operator's on
/// the mandate and seat controls too, not only on task writes, both on an
/// eager runtime and on a lazily opened workspace. A session without the
/// capability gains no name [ORB-42808].
fn an_operator_press_on_a_headless_dashboard_is_recorded_as_the_operator() {
    let temp = temp_dir();
    let runtime = runtime_at(temp.path(), "alpha");
    seat_config(&runtime);

    let by_hand = attach_mandate(&runtime, None, &["alpha"], SHORTENED_DEADLINE).unwrap();
    let refused = dashboard_pause(&runtime, false, &by_hand);
    assert!(
        refused.is_err() || last_control(&runtime, &by_hand).0 == "unidentified",
        "{refused:?}"
    );
    if refused.is_ok() {
        control(&runtime, &by_hand, "resume", "testing").unwrap();
    }
    dashboard_pause(&runtime, true, &by_hand).unwrap();
    assert_eq!(
        last_control(&runtime, &by_hand),
        ("human:daniel".to_string(), true)
    );

    // The seat control names the seat and moves its live mandate.
    let seated = attach_mandate(&runtime, Some("alpha"), &["alpha"], SHORTENED_DEADLINE).unwrap();
    dashboard_pause(&runtime, true, "alpha").unwrap();
    assert_eq!(
        last_control(&runtime, &seated),
        ("human:daniel".to_string(), true)
    );

    // The same controls over a lazily opened workspace keep the same actor.
    control(&runtime, &by_hand, "resume", "testing").unwrap();
    control(&runtime, "alpha", "resume", "testing").unwrap();
    let lazy = lazy_headless_core(&runtime);
    let lazy_guest = core_for_request(&lazy, Session::new(false));
    let lazy_operator = core_for_request(&lazy, Session::new(true));
    let refused = dashboard_pause_over(&lazy_guest, &by_hand);
    assert!(
        refused.is_err() || last_control(&runtime, &by_hand).0 == "unidentified",
        "{refused:?}"
    );
    if refused.is_ok() {
        control(&runtime, &by_hand, "resume", "testing").unwrap();
    }
    dashboard_pause_over(&lazy_operator, &by_hand).unwrap();
    assert_eq!(
        last_control(&runtime, &by_hand),
        ("human:daniel".to_string(), true)
    );
    dashboard_pause_over(&lazy_operator, "alpha").unwrap();
    assert_eq!(
        last_control(&runtime, &seated),
        ("human:daniel".to_string(), true)
    );
}

crate::scenario_table!(
    resident_seat,
    one_mandate_per_seat_and_hand_opened_mandate_unchanged,
    seated_creation_releases_admission_before_search_and_clock_probe,
    competing_seat_writes_wait_for_admission_and_admit_one_live_mandate,
    stopped_seat_stays_stopped_and_keeper_shift_lifecycle,
    due_empty_seat_reports_keeper_tick_and_future_start,
    unsettled_outgoing_shift_is_reported_as_the_wait_before_the_next_tick,
    mandate_attachment_failure_leaves_one_shift_task,
    interrupted_opening_is_finished_on_the_next_tick,
    status_is_stable_around_local_midnight,
    interrupted_opening_waits_when_the_witness_is_gone,
    opening_audit_failure_is_retried_without_another_grant,
    observe_only_opening_survives_publication_and_audit_faults,
    pre_upgrade_finished_opening_stays_filled,
    interrupted_opening_survives_a_deadline_narrowing,
    narrowed_hand_opened_mandate_is_not_a_keeper_opening,
    seat_pause_and_resume_keep_the_live_mandate_consistent,
    read_only_seat_recovery_and_control,
    stall_reads_recover_pending_seat_control,
    observational_owner_refuses_pending_seat_control,
    failed_seat_publication_keeps_seat_and_mandate_together,
    failed_seat_publication_respects_newer_direct_controls,
    superseded_seat_decisions_do_not_block_recovery,
    same_action_retry_after_direct_controls_applies_fresh_action,
    seat_control_records_the_session_that_acted,
    resident_handoff_does_not_invert_with_the_keeper_scan,
    guarded_start_checks_the_seat_before_publishing_a_mandate,
    seated_mandate_is_refused_outside_its_workspace,
    deadline_stop_cause_and_legacy_fixture_classification,
    missing_and_unreadable_mandates_fail_closed,
    unreadable_keeper_opening_fails_closed,
    settled_shift_ignores_unrelated_artifacts,
    manual_admission_ignores_settled_opening,
    an_operator_press_on_a_headless_dashboard_is_recorded_as_the_operator,
);
