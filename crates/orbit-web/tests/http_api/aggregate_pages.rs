use chrono::Utc;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::Run;
use orbit_core::runtime::context::ActorIdentity;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{JobRun, JobRunState};
use orbit_types::workspace::{
    Workspace, WorkspaceCheckout, WorkspaceCheckoutRole, WorkspaceRegistry, WorkspaceStatus,
};
use std::path::{Path, PathBuf};

use super::pagination::task_pages_match;
use super::support::{HOLD_PROJECTION, isolated, json_ok, spawn_server};

fn seed_workspace(global_root: &Path, base: &Path, name: &str) -> (PathBuf, PathBuf) {
    let repo_root = base.join(name);
    let orbit_dir = repo_root.join(".orbit");
    std::fs::create_dir_all(&orbit_dir).expect("create .orbit");
    std::fs::write(orbit_dir.join("config.toml"), "").expect("write config");
    std::fs::write(
        orbit_dir.join("config.yaml"),
        format!("schema_version: 1\nworkspace_id: ws_{name}\n"),
    )
    .expect("write workspace identity");
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(global_root, &orbit_dir).expect("build runtime"),
        ActorIdentity::human("human"),
    );
    task::add_task(
        &runtime,
        TaskAddParams {
            title: format!("{name} task"),
            description: "seed".to_string(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .expect("add task");
    (orbit_dir, repo_root)
}

fn enable_preparation_routine(repo_root: &Path) {
    let routines = repo_root.join(".orbit/routines");
    std::fs::create_dir_all(&routines).unwrap();
    std::fs::write(
        routines.join("fixture-pilot.yaml"),
        "schemaVersion: 1\nname: fixture-pilot\nenabled: true\ntarget: job:task_pilot_pipeline\ntrigger:\n  state:\n    kind: preparation_eligible\n    owner_machine: fixture-machine\n    branch: main\n    debounce_minutes: 2\n    max_wait_minutes: 10\n    max_items: 50\n    retries: 1\n    deadline_minutes: 90\npolicy:\n  timeout_minutes: 90\n  overlap: forbid\n  retries: { max: 1, backoff_minutes: 5 }\n",
    )
    .unwrap();
}

fn write_registry(global_root: &Path, workspaces: &[(&str, &Path)]) {
    let workspaces: Vec<_> = workspaces
        .iter()
        .map(|(id, repo_root)| (*id, *repo_root, None))
        .collect();
    write_registry_with_ship_modes(global_root, &workspaces);
}

fn write_registry_with_ship_modes(global_root: &Path, workspaces: &[(&str, &Path, Option<&str>)]) {
    let now = Utc::now();
    let mut registry = WorkspaceRegistry::default();
    for (id, repo_root, ship_mode) in workspaces {
        registry.workspaces.push(Workspace {
            id: (*id).to_string(),
            name: if *id == "alpha" {
                "fixture".into()
            } else {
                (*id).to_string()
            },
            retired_names: Vec::new(),
            owner_machine_id: None,
            git_remote: None,
            ship_mode: ship_mode.map(str::to_string),
            base_branch: "main".to_string(),
            status: WorkspaceStatus::Active,
            created_at: now,
            updated_at: now,
        });
        registry.checkouts.push(WorkspaceCheckout::owner(
            (*id).to_string(),
            repo_root.to_path_buf(),
            repo_root.join(".orbit"),
        ));
    }
    orbit_registry::workspace_registry::save_registry_to(
        &registry,
        &global_root.join("workspaces.json"),
    )
    .expect("save registry");
}

fn find_envelope(dir: &Path, task_id: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .find_map(|path| {
            if path.file_name().is_some_and(|name| name == task_id) {
                Some(path.join("task.yaml"))
            } else {
                find_envelope(&path, task_id)
            }
        })
}

#[test]
fn fleet_drains_exposes_idle_ready_work_beside_a_live_workspace() {
    isolated(
        "aggregate_pages::fleet_drains_exposes_idle_ready_work_beside_a_live_workspace",
        || {
            let tmp = tempfile::tempdir().expect("tempdir");
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            std::fs::write(global.join("config.toml"),
                "[workflow]\ndefault_crew = \"sol\"\n[crews.sol]\nprovider = \"codex\"\nmodel = \"fixture\"\n").unwrap();
            let (alpha_orbit, alpha_repo) = seed_workspace(&global, tmp.path(), "alpha");
            let (bravo_orbit, bravo_repo) = seed_workspace(&global, tmp.path(), "bravo");
            enable_preparation_routine(&bravo_repo);
            write_registry(&global, &[("alpha", &alpha_repo), ("bravo", &bravo_repo)]);
            let alpha = orbit_core::composition::from_roots(&global, &alpha_orbit).unwrap();
            let bravo = orbit_core::runtime::with_actor(
                orbit_core::composition::from_roots(&global, &bravo_orbit).unwrap(),
                ActorIdentity::human("fixture"),
            );
            std::fs::write(bravo_repo.join("ready.rs"), "fixture").unwrap();
            task::add_task(
                &bravo,
                TaskAddParams {
                    title: "Idle ready work".into(),
                    description: "Ready work must remain visible without a drain".into(),
                    acceptance_criteria: vec!["The work is visible".into()],
                    plan: "Fixture plan".into(),
                    context_files: vec!["file:ready.rs".into()],
                    complexity: orbit_types::task::TaskComplexity::Medium,
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
            let mut drain = seed_run(
                &alpha,
                "jrun-fleet",
                "workspace_auto_pipeline",
                JobRunState::Running,
            );
            drain.input = Some(serde_json::json!({"max_active_leaf_runs": 4}));
            write_seeded_run(&alpha, &drain);
            // Its latest pass found no task pilot enabled on this machine.
            let mut state = orbit_types::workflow::PipelineState::new(
                drain.run_id.clone(),
                drain.job_id.clone(),
                serde_json::json!({}),
            );
            state.pull_drain.drain_last_pass = Some(
                serde_json::from_value(serde_json::json!({
                    "recorded_at": Utc::now(),
                    "queued": 0,
                    "task_pilot_warning": "Task pilot is not enabled for workspace 'alpha'",
                }))
                .unwrap(),
            );
            orbit_core::app::run::write_run_state(alpha.stored(), &drain.run_id, &state).unwrap();
            // A second window started while that one runs waits behind it.
            let mut queued = seed_run(
                &alpha,
                "jrun-fleet-queued",
                "workspace_auto_pipeline",
                JobRunState::Pending,
            );
            queued.input =
                Some(serde_json::json!({"for_seconds": 28800, "allowed_crews": ["sol"]}));
            write_seeded_run(&alpha, &queued);
            let server = spawn_server(
                tmp.path(),
                true,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[],
            );
            let payload = json_ok(server.get("/api/fleet/drains"));
            let rows = payload["items"].as_array().unwrap();
            assert_eq!(rows.len(), 2, "every registered workspace is visible");
            let row = |name: &str| rows.iter().find(|row| row["workspace_id"] == name).unwrap();
            assert_eq!(row("alpha")["phase"], "draining", "{payload:#}");
            assert_eq!(row("alpha")["slots_used"], 0);
            assert_eq!(row("alpha")["slots_ceiling"], 4);
            let queued = &row("alpha")["queued_drains"][0];
            assert_eq!(queued["run_id"], "jrun-fleet-queued", "{payload:#}");
            assert_eq!(queued["allowed_crews"], serde_json::json!(["sol"]));
            assert_eq!(queued["for_seconds"], 28800);
            assert_eq!(
                row("alpha")["task_pilot_warning"],
                "Task pilot is not enabled for workspace 'alpha'",
                "the live drain's pilot warning reaches its row: {payload:#}"
            );
            assert_eq!(row("bravo")["phase"], "idle");
            assert_eq!(row("bravo")["task_pilot_warning"], serde_json::Value::Null);
            assert_eq!(
                row("bravo")["eligible_count"],
                1,
                "idle ready work is discoverable: {payload:#}"
            );
            for row in rows {
                assert!(row["holds"].is_array());
                assert!(row["queued_drains"].is_array());
                assert!(row.get("top_wait_reason").is_some());
                assert_eq!(row["counts_truncated"], false);
                assert_eq!(
                    row["baseline_red_hold"],
                    serde_json::json!({"task_ids": [], "complete": true}),
                    "no baseline-red holds in this fixture: {payload:#}"
                );
            }
            // A waiting task gets a reason in the fleet, rather than looking
            // identical to an empty workspace.
            task::add_task(
                &bravo,
                TaskAddParams {
                    title: "Needs preparation".into(),
                    description: "Incomplete task waits for preparation".into(),
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
            let waiting = json_ok(server.get("/api/fleet/drains"));
            let row = waiting["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["workspace_id"] == "bravo")
                .unwrap();
            assert!(
                row["top_wait_reason"]
                    .as_str()
                    .is_some_and(|reason| !reason.is_empty()),
                "{waiting:#}"
            );
            assert_eq!(row["eligible_count"], 1);
        },
    );
}

#[test]
fn fleet_drains_names_each_held_provider_account_once() {
    isolated(
        "aggregate_pages::fleet_drains_names_each_held_provider_account_once",
        || {
            let tmp = tempfile::tempdir().expect("tempdir");
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            let (alpha_orbit, alpha_repo) = seed_workspace(&global, tmp.path(), "alpha");
            write_registry(&global, &[("alpha", &alpha_repo)]);
            let alpha = orbit_core::composition::from_roots(&global, &alpha_orbit).unwrap();
            let now = Utc::now();
            let limit = |provider: &str, account: Option<&str>, window: &str| {
                orbit_types::telemetry::ProviderLimitObservation {
                    provider: provider.into(),
                    account: account.map(str::to_string),
                    model: None,
                    window: Some(window.into()),
                    exhausted: true,
                    source: orbit_types::telemetry::ProviderLimitSource::Event,
                    resets_at: Some(now + chrono::Duration::hours(2)),
                    used_percent: Some(100.0),
                    window_minutes: Some(if window == "seven_day" { 10080 } else { 300 }),
                    gating: true,
                    partial: false,
                    observed_at: now,
                    run_id: None,
                    crew: None,
                    detail: String::new(),
                }
            };
            orbit_core::runtime::record_provider_limit(
                alpha.stored(),
                &limit("antigravity", None, "five_hour"),
            )
            .unwrap();
            orbit_core::runtime::record_provider_limit(
                alpha.stored(),
                &limit("antigravity", None, "seven_day"),
            )
            .unwrap();
            orbit_core::runtime::record_provider_limit(
                alpha.stored(),
                &limit("codex", None, "five_hour"),
            )
            .unwrap();
            orbit_core::runtime::record_provider_limit(
                alpha.stored(),
                &limit("codex", Some("sol"), "five_hour"),
            )
            .unwrap();
            let server = spawn_server(
                tmp.path(),
                false,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[],
            );
            let payload = json_ok(server.get("/api/fleet/drains"));
            let row = payload["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["workspace_id"] == "alpha")
                .unwrap();
            let holds: Vec<&str> = row["holds"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap())
                .collect();
            let mut seen = std::collections::HashSet::new();
            assert!(
                holds.iter().all(|hold| seen.insert(*hold)),
                "duplicate hold labels in fleet drains row: {holds:?}"
            );
            assert_eq!(
                holds
                    .iter()
                    .filter(|hold| **hold == "antigravity usage limit")
                    .count(),
                1,
                "repeated account windows must collapse to one label: {holds:?}"
            );
            assert!(
                holds.contains(&"codex usage limit"),
                "other held default provider must remain named: {holds:?}"
            );
            assert!(
                holds.contains(&"codex/sol usage limit"),
                "distinct crew account on the same provider must remain named: {holds:?}"
            );
        },
    );
}

/// Hosts needs the independent phase and pull facts from one read per host,
/// with a failed workspace isolated from the other nine.
#[test]
fn fleet_drains_preserves_hosts_health_for_ten_workspaces() {
    isolated(
        "aggregate_pages::fleet_drains_preserves_hosts_health_for_ten_workspaces",
        || {
            let tmp = tempfile::tempdir().unwrap();
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            let names = (0..10).map(|n| format!("workspace{n}")).collect::<Vec<_>>();
            let roots = names
                .iter()
                .map(|name| seed_workspace(&global, tmp.path(), name))
                .collect::<Vec<_>>();
            let bindings = names
                .iter()
                .zip(&roots)
                .map(|(name, (_, repo))| (name.as_str(), repo.as_path()))
                .collect::<Vec<_>>();
            write_registry(&global, &bindings);
            let runtime = orbit_core::composition::from_roots(&global, &roots[0].0).unwrap();
            let drain = seed_run(
                &runtime,
                "jrun-health-drain",
                "workspace_auto_pipeline",
                JobRunState::Running,
            );
            let mut pull = seed_run(
                &runtime,
                "jrun-health-pull",
                "workspace_pull_pipeline",
                JobRunState::Running,
            );
            pull.input = Some(serde_json::json!({"max_active_leaf_runs": 4}));
            write_seeded_run(&runtime, &pull);
            let server = spawn_server(
                tmp.path(),
                false,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[],
            );
            let snapshot = json_ok(server.get("/api/fleet/drains"));
            assert_eq!(snapshot["items"][0]["drain_phase"], "draining");
            assert_eq!(snapshot["items"][0]["pull_active"], true);
            let rows = snapshot["items"].as_array().unwrap();
            assert_eq!(rows.len(), 10);
            for row in rows {
                let id = row["workspace_id"].as_str().unwrap();
                let readiness =
                    json_ok(server.get(&format!("/api/workflows/auto/readiness?workspace={id}")));
                let capacity = &readiness["capacity"];
                assert_eq!(
                    row["drain_phase"], capacity["drain_phase"],
                    "independent drain phase for {id}"
                );
                assert_eq!(
                    row["pull_active"],
                    capacity["pull_drain_run_id"].is_string(),
                    "independent pull for {id}"
                );
                assert_eq!(
                    row["pull_admissions_stopped"],
                    capacity["pull_drain_admissions_stopped"] == true
                );
                assert_eq!(row["slots_used"], capacity["active_leaf_runs"]);
                assert_eq!(row["slots_ceiling"], capacity["max_active_leaf_runs"]);
            }
            // No reconciliation or mutation of live run records is authorized by this GET.
            assert_eq!(
                runtime
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .read()
                    .unwrap()
                    .job_run()
                    .get(&runtime.base().workspace_id().unwrap(), &drain.run_id)
                    .unwrap()
                    .unwrap()
                    .state,
                JobRunState::Running
            );
            std::fs::write(roots[9].0.join("config.toml"), "[invalid TOML").unwrap();
            let failed = json_ok(server.get("/api/fleet/drains"));
            let rows = failed["items"].as_array().unwrap();
            assert_eq!(rows.len(), 10);
            let broken = rows
                .iter()
                .find(|row| row["workspace_id"] == names[9])
                .unwrap();
            assert_eq!(broken["phase"], "unavailable");
            assert!(broken["error"].is_string());
            assert!(broken["drain_phase"].is_null());
            // Index on a missing key also yields null, so check presence too.
            assert!(
                broken
                    .get("owner_admissions_stopped")
                    .is_some_and(serde_json::Value::is_null)
            );
            assert!(broken["pull_active"].is_null());
            assert!(broken["pull_admissions_stopped"].is_null());
            assert_eq!(
                rows.iter()
                    .filter(|row| row["drain_phase"].is_string())
                    .count(),
                9
            );
        },
    );
}

/// A fleet row skips diagnostics and shares one status read, so its admission
/// decisions must stay those of the workspace's own readiness, including a
/// dependency held in another workspace of the shared registry (ORB-22421).
#[test]
fn fleet_drains_rows_match_workspace_readiness_across_workspaces() {
    isolated(
        "aggregate_pages::fleet_drains_rows_match_workspace_readiness_across_workspaces",
        || {
            let tmp = tempfile::tempdir().unwrap();
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            std::fs::write(global.join("config.toml"),
                "[workflow]\ndefault_crew = \"sol\"\n[crews.sol]\nprovider = \"codex\"\nmodel = \"fixture\"\n").unwrap();
            let (alpha_orbit, alpha_repo) = seed_workspace(&global, tmp.path(), "alpha");
            let (bravo_orbit, bravo_repo) = seed_workspace(&global, tmp.path(), "bravo");
            write_registry(&global, &[("alpha", &alpha_repo), ("bravo", &bravo_repo)]);
            let alpha = orbit_core::runtime::with_actor(
                orbit_core::composition::from_roots(&global, &alpha_orbit).unwrap(),
                ActorIdentity::human("fixture"),
            );
            let bravo = orbit_core::runtime::with_actor(
                orbit_core::composition::from_roots(&global, &bravo_orbit).unwrap(),
                ActorIdentity::human("fixture"),
            );
            let ready_task = |title: &str, repo: &Path, dependencies| {
                let file = format!("{}.rs", title.replace(' ', "_"));
                std::fs::write(repo.join(&file), "fixture").unwrap();
                TaskAddParams {
                    title: title.into(),
                    description: "Fleet readiness fixture".into(),
                    acceptance_criteria: vec!["The work is visible".into()],
                    plan: "Fixture plan".into(),
                    context_files: vec![format!("file:{file}")],
                    complexity: orbit_types::task::TaskComplexity::Medium,
                    status: Some(TaskStatus::Backlog),
                    dependencies,
                    ..Default::default()
                }
            };
            let blocker =
                task::add_task(&bravo, ready_task("Blocker", &bravo_repo, Vec::new())).unwrap();
            task::add_task(
                &alpha,
                ready_task("Dependent", &alpha_repo, vec![blocker.id.clone()]),
            )
            .unwrap();
            let drain = seed_run(
                &alpha,
                "jrun-fleet-read-only",
                "workspace_auto_pipeline",
                JobRunState::Running,
            );
            let server = spawn_server(
                tmp.path(),
                true,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[],
            );
            let assert_rows_match_readiness = |payload: &serde_json::Value| {
                for row in payload["items"].as_array().unwrap() {
                    let id = row["workspace_id"].as_str().unwrap();
                    let readiness = json_ok(
                        server.get(&format!("/api/workflows/auto/readiness?workspace={id}")),
                    );
                    let tasks = readiness["tasks"].as_array().unwrap();
                    assert_eq!(
                        row["eligible_count"],
                        tasks.iter().filter(|task| task["eligible"] == true).count(),
                        "{id}: {payload:#} {readiness:#}"
                    );
                    assert_eq!(row["drain_phase"], readiness["capacity"]["drain_phase"]);
                    assert_eq!(row["slots_used"], readiness["capacity"]["active_leaf_runs"]);
                }
            };

            let blocked = json_ok(server.get("/api/fleet/drains"));
            assert_rows_match_readiness(&blocked);
            let alpha_row = &blocked["items"][0];
            assert_eq!(alpha_row["workspace_id"], "alpha");
            assert_eq!(alpha_row["eligible_count"], 0, "{blocked:#}");
            assert_eq!(
                alpha_row["top_wait_reason"], "unmet_dependency",
                "{blocked:#}"
            );
            assert_eq!(blocked["items"][1]["eligible_count"], 1, "{blocked:#}");

            // No read cache stands between the dependency's change and the row.
            for status in [TaskStatus::InProgress, TaskStatus::Review, TaskStatus::Done] {
                task::update_task_as_human(
                    &bravo,
                    &blocker.id,
                    orbit_core::app::task::TaskUpdateParams {
                        status: Some(status),
                        execution_summary: Some("Fixture work finished".into()),
                        ..Default::default()
                    },
                    "test operator".into(),
                )
                .unwrap();
            }
            let released = json_ok(server.get("/api/fleet/drains"));
            assert_rows_match_readiness(&released);
            assert_eq!(released["items"][0]["eligible_count"], 1, "{released:#}");
            assert_eq!(released["items"][1]["eligible_count"], 0, "{released:#}");

            // The read reserved nothing and reconciled nothing.
            assert_eq!(
                json_ok(server.get("/api/fleet/drains")),
                released,
                "an unchanged store reads back identically"
            );
            assert_eq!(
                alpha
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .read()
                    .unwrap()
                    .job_run()
                    .get(&alpha.base().workspace_id().unwrap(), &drain.run_id)
                    .unwrap()
                    .unwrap()
                    .state,
                JobRunState::Running
            );
        },
    );
}

/// Regression guard for the aggregates' concurrent per-workspace fan-out:
/// fleet rows stay in registry order and task payloads remain stable, allowing
/// only the documented deadline-dependent summary projection.
#[test]
fn aggregate_fan_out_preserves_row_order_and_payloads_across_polls() {
    isolated(
        "aggregate_pages::aggregate_fan_out_preserves_row_order_and_payloads_across_polls",
        || {
            let tmp = tempfile::tempdir().unwrap();
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            let names = (0..10).map(|n| format!("fanout{n}")).collect::<Vec<_>>();
            let roots = names
                .iter()
                .map(|name| seed_workspace(&global, tmp.path(), name))
                .collect::<Vec<_>>();
            let bindings = names
                .iter()
                .zip(&roots)
                .map(|(name, (_, repo))| (name.as_str(), repo.as_path()))
                .collect::<Vec<_>>();
            write_registry(&global, &bindings);
            let expire_projection = tmp.path().join("expire-projection");
            let server = spawn_server(
                tmp.path(),
                false,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[(
                    "ORBIT_HTTP_TEST_EXPIRE_PROJECTION",
                    expire_projection.as_os_str(),
                )],
            );
            let fleet_first = json_ok(server.get("/api/fleet/drains"));
            let fleet_rows = fleet_first["items"].as_array().unwrap();
            assert_eq!(fleet_rows.len(), names.len());
            let fleet_order = fleet_rows
                .iter()
                .map(|row| row["workspace_id"].as_str().unwrap().to_string())
                .collect::<Vec<_>>();
            assert_eq!(
                fleet_order, names,
                "fleet rows must stay in registry order under fan-out"
            );
            let mut full_pages = Vec::new();
            for _ in 0..8 {
                assert_eq!(
                    json_ok(server.get("/api/fleet/drains")),
                    fleet_first,
                    "fleet payload must be identical for the same store state"
                );
                let page = json_ok(server.get("/api/tasks/all"));
                assert_eq!(page["total"], names.len());
                assert_eq!(page["items"].as_array().unwrap().len(), names.len());
                assert_eq!(page["unavailable"].as_array().unwrap().len(), 0);
                let rows = page["items"].as_array().unwrap();
                if rows.iter().all(|row| row["degraded"] != true) {
                    for earlier in &full_pages {
                        assert!(
                            task_pages_match(earlier, &page),
                            "full aggregate task payload changed: {earlier:#} vs {page:#}"
                        );
                    }
                    full_pages.push(page);
                    if full_pages.len() == 2 {
                        break;
                    }
                }
            }
            assert_eq!(
                full_pages.len(),
                2,
                "normal aggregate polls must produce two complete full projections"
            );

            std::fs::write(&expire_projection, "expire").unwrap();
            let expired = json_ok(server.get("/api/tasks/all"));
            std::fs::remove_file(&expire_projection).unwrap();
            assert!(
                expired["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|row| { row["degraded"] == true && row["projection"] == "summary" }),
                "expired projections must produce degraded summaries: {expired:#}"
            );
            assert!(
                task_pages_match(&full_pages[0], &expired),
                "expired summaries must preserve full-page identity and metadata: {:#} vs {expired:#}",
                full_pages[0]
            );
        },
    );
}

/// Regression check for ORB-21847: `/api/tasks/all` selects each pinned
/// workspace's candidate keys concurrently. The server child holds every
/// selection until `parties` of them are in flight together; a serialised
/// scan waits out that bound and is reported unavailable, so the aggregate
/// response shows the regression. A single-CPU host runs one fan-out worker,
/// so one party is the most overlap that host can produce.
#[test]
fn aggregate_task_candidates_select_workspaces_concurrently() {
    isolated(
        "aggregate_pages::aggregate_task_candidates_select_workspaces_concurrently",
        || {
            let tmp = tempfile::tempdir().unwrap();
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            let names = ["overlap0", "overlap1"];
            let roots = names
                .iter()
                .map(|name| seed_workspace(&global, tmp.path(), name))
                .collect::<Vec<_>>();
            let bindings = names
                .iter()
                .zip(&roots)
                .map(|(name, (_, repo))| (*name, repo.as_path()))
                .collect::<Vec<_>>();
            write_registry(&global, &bindings);
            let parties = std::thread::available_parallelism()
                .map_or(1, |parallelism| parallelism.get())
                .min(names.len())
                .to_string();
            let server = spawn_server(
                tmp.path(),
                false,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[(
                    "ORBIT_HTTP_SELECTION_BARRIER",
                    std::ffi::OsStr::new(&parties),
                )],
            );
            let response = json_ok(server.get("/api/tasks/all"));
            assert_eq!(
                response["unavailable"],
                serde_json::json!([]),
                "each workspace's candidate selection must overlap the others; a serialised scan waits out the barrier and is reported unavailable"
            );
            assert_eq!(response["total"], names.len());
        },
    );
}

#[test]
fn aggregate_job_runs_page_is_bounded_and_observational() {
    isolated(
        "aggregate_pages::aggregate_job_runs_page_is_bounded_and_observational",
        || check_aggregate_job_runs_pages(false),
    );
}

/// Warm-page latency is manual evidence, without a load-sensitive CI threshold.
#[test]
#[ignore = "manual latency evidence over 20,000 aggregate job runs"]
fn aggregate_job_runs_page_latency() {
    isolated("aggregate_pages::aggregate_job_runs_page_latency", || {
        check_aggregate_job_runs_pages(true);
    });
}

fn check_aggregate_job_runs_pages(measure_latency: bool) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let global_root = tmp.path().join("global");
    std::fs::create_dir_all(&global_root).expect("create global root");
    let names = ["alpha", "bravo", "charlie", "delta", "echo"];
    let repos = names
        .iter()
        .map(|name| seed_workspace(&global_root, tmp.path(), name).1)
        .collect::<Vec<_>>();
    let bindings = names
        .iter()
        .zip(&repos)
        .map(|(name, repo)| (*name, repo.as_path()))
        .collect::<Vec<_>>();
    write_registry(&global_root, &bindings);
    let alpha = orbit_core::composition::from_roots(&global_root, &repos[0].join(".orbit"))
        .expect("alpha runtime");
    let store = alpha.stored().sqlite_store().expect("store");
    {
        let connection = store.connection();
        let conn = connection.lock().expect("store connection");
        for name in names {
            conn.execute(
                "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 3999)
                 INSERT INTO job_runs(run_id, workspace_id, job_id, attempt, state,
                     scheduled_at, started_at, finished_at, duration_ms, created_at)
                 SELECT printf('jrun-%05d', i), ?1, 'bulk', 1, 'success', ts, ts, ts, 0, ts
                 FROM (SELECT i, strftime('%Y-%m-%dT%H:%M:%S+00:00', '2026-01-01',
                     '+' || i || ' minutes') AS ts FROM n)",
                [format!("ws_{name}")],
            )
            .expect("seed runs");
        }
    }

    let server = spawn_server(
        tmp.path(),
        true,
        false,
        false,
        &tmp.path().join("process.log"),
        None,
        &[],
    );
    let page = |state_filter: &str| {
        json_ok(server.get(&format!("/api/job-runs/all?limit=50&state={state_filter}")))
    };
    // Warm: every workspace runtime is open and the store pages are cached.
    let warm = page("all");
    assert_eq!(warm["items"].as_array().expect("items").len(), 50);
    assert_eq!(warm["total"], 20_000);
    assert_eq!(warm["truncated"], true);
    assert_eq!(warm["unavailable"], serde_json::json!([]));
    assert_eq!(warm["items"][0]["run_id"], "jrun-03999");

    // A terminal run whose timing is incomplete is exactly what reconciling
    // reads repair. The dashboard must show it as stored.
    let mut incomplete = seed_run(
        &alpha,
        "jrun-incomplete",
        "bulk",
        orbit_types::workflow::JobRunState::Failed,
    );
    incomplete.finished_at = None;
    incomplete.duration_ms = None;
    store
        .write(|tx| tx.job_run().put("ws_alpha", &incomplete, None))
        .expect("store incomplete run");

    let started = measure_latency.then(std::time::Instant::now);
    let all = page("all");
    let failed = page("failed");
    if let Some(started) = started {
        use std::io::Write as _;
        writeln!(
            std::io::stderr(),
            "test-note: two warm aggregate pages over 20k runs took {:?}",
            started.elapsed()
        )
        .expect("write latency measurement");
    }
    assert_eq!(all["items"].as_array().expect("items").len(), 50);
    assert_eq!(failed["items"][0]["run_id"], "jrun-incomplete");
    let stored = orbit_core::app::run::show_job_run_observed(alpha.stored(), "jrun-incomplete")
        .expect("incomplete run");
    assert_eq!(
        (stored.state, stored.finished_at),
        (orbit_types::workflow::JobRunState::Failed, None),
        "a dashboard GET must not reconcile runs"
    );
}

#[test]
fn aggregate_job_runs_total_sums_every_workspace_independent_of_page_size() {
    isolated(
        "aggregate_pages::aggregate_job_runs_total_sums_every_workspace_independent_of_page_size",
        || {
            let tmp = tempfile::tempdir().expect("tempdir");
            let global_root = tmp.path().join("global");
            std::fs::create_dir_all(&global_root).expect("create global root");
            let (alpha_orbit, alpha_repo) = seed_workspace(&global_root, tmp.path(), "alpha");
            let (bravo_orbit, bravo_repo) = seed_workspace(&global_root, tmp.path(), "bravo");
            write_registry(
                &global_root,
                &[("alpha", &alpha_repo), ("bravo", &bravo_repo)],
            );
            let server = spawn_server(
                tmp.path(),
                true,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[],
            );
            let page = |query: &str| json_ok(server.get(&format!("/api/job-runs/all?{query}")));
            // Open both workspace runtimes before seeding, so the in-flight
            // runs below are read as stored rather than reconciled on open.
            assert_eq!(page("state=active&limit=1")["total"], 0);

            let alpha =
                orbit_core::composition::from_roots(&global_root, &alpha_orbit).expect("alpha");
            let bravo =
                orbit_core::composition::from_roots(&global_root, &bravo_orbit).expect("bravo");
            for (runtime, prefix, active) in [(&alpha, "a", 3), (&bravo, "b", 2)] {
                for index in 0..active {
                    let state = if index == 0 {
                        JobRunState::Pending
                    } else {
                        JobRunState::Running
                    };
                    seed_run(
                        runtime,
                        &format!("jrun-{prefix}-active-{index}"),
                        "ship",
                        state,
                    );
                }
                seed_run(
                    runtime,
                    &format!("jrun-{prefix}-done"),
                    "ship",
                    JobRunState::Success,
                );
            }

            // The Jobs rail asks for a one-item page; its total is still the
            // per-workspace sum (3 + 2), not the page length.
            for limit in [1, 100] {
                let active = page(&format!("state=active&limit={limit}"));
                let items = active["items"].as_array().expect("items");
                assert_eq!(active["total"], 5, "active total at limit {limit}");
                assert_eq!(items.len(), limit.min(5));
                assert_eq!(active["truncated"], limit < 5);
            }
            assert_eq!(page("state=all&limit=1")["total"], 7);
        },
    );
}

/// The failed-runs rail (`state=failed&limit=1`) over the review's
/// 13-workspace topology: the exact failed total and the merged recency
/// order survive the aggregate's fan-out and its bounded projection, an
/// unavailable workspace stays named without contributing runs, and
/// repeated polls of unchanged state return identical payloads.
#[test]
fn aggregate_failed_runs_over_thirteen_workspaces_keep_total_order_and_unavailable() {
    isolated(
        "aggregate_pages::aggregate_failed_runs_over_thirteen_workspaces_keep_total_order_and_unavailable",
        || {
            let tmp = tempfile::tempdir().expect("tempdir");
            let global_root = tmp.path().join("global");
            std::fs::create_dir_all(&global_root).expect("create global root");
            let base = Utc::now() - chrono::Duration::hours(1);
            let names = (0..13)
                .map(|index| format!("ws{index:02}"))
                .collect::<Vec<_>>();
            let mut bindings = Vec::new();
            for (index, name) in names.iter().enumerate() {
                let (orbit_dir, repo_root) = seed_workspace(&global_root, tmp.path(), name);
                let runtime = orbit_core::composition::from_roots(&global_root, &orbit_dir)
                    .expect("workspace runtime");
                for (slot, state) in [
                    (0_i64, JobRunState::Failed),
                    (1, JobRunState::Timeout),
                    (2, JobRunState::Success),
                ] {
                    let mut run = seed_run(&runtime, &format!("jrun-{name}-{slot}"), "bulk", state);
                    let at = base + chrono::Duration::minutes((index * 10) as i64 + slot);
                    run.created_at = at;
                    run.scheduled_at = at;
                    run.started_at = Some(at);
                    run.finished_at = Some(at);
                    write_seeded_run(&runtime, &run);
                }
                bindings.push((name.clone(), repo_root));
            }
            let (broken_orbit, broken_repo) = seed_workspace(&global_root, tmp.path(), "broken");
            std::fs::write(broken_orbit.join("config.toml"), "[invalid TOML")
                .expect("break workspace config");
            bindings.push(("broken".to_string(), broken_repo));
            let registry_bindings = bindings
                .iter()
                .map(|(name, repo)| (name.as_str(), repo.as_path()))
                .collect::<Vec<_>>();
            write_registry(&global_root, &registry_bindings);

            let server = spawn_server(
                tmp.path(),
                true,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[],
            );
            let page = |query: &str| json_ok(server.get(&format!("/api/job-runs/all?{query}")));
            // Warm every workspace runtime before the measured-shape reads.
            let _ = page("state=failed&limit=1");

            let one = page("state=failed&limit=1");
            assert_eq!(
                one["total"], 26,
                "exact failed count over 13 workspaces: {one:#}"
            );
            assert_eq!(one["truncated"], true);
            assert_eq!(one["items"].as_array().expect("items").len(), 1);
            assert_eq!(one["items"][0]["run_id"], "jrun-ws12-1");
            assert_eq!(one["items"][0]["workspace_id"], "ws12");
            let unavailable = one["unavailable"].as_array().expect("unavailable");
            assert_eq!(unavailable.len(), 1, "{one:#}");
            assert_eq!(unavailable[0]["workspace_id"], "broken");
            assert!(unavailable[0]["error"].is_string());

            let three = page("state=failed&limit=3");
            let order = three["items"]
                .as_array()
                .expect("items")
                .iter()
                .map(|row| row["run_id"].as_str().expect("run id").to_string())
                .collect::<Vec<_>>();
            assert_eq!(order, ["jrun-ws12-1", "jrun-ws12-0", "jrun-ws11-1"]);
            assert_eq!(three["total"], 26);
            for _ in 0..3 {
                assert_eq!(
                    page("state=failed&limit=1"),
                    one,
                    "aggregate payload must be identical for the same store state"
                );
            }
        },
    );
}

#[test]
fn aggregate_task_page_opens_only_the_returned_bundles() {
    isolated(
        "aggregate_pages::aggregate_task_page_opens_only_the_returned_bundles",
        || {
            let tmp = tempfile::tempdir().expect("tempdir");
            let global_root = tmp.path().join("global");
            std::fs::create_dir_all(&global_root).expect("create global root");
            let (alpha_orbit, alpha_repo) = seed_workspace(&global_root, tmp.path(), "alpha");
            let (_bravo_orbit, bravo_repo) = seed_workspace(&global_root, tmp.path(), "bravo");
            let alpha = orbit_core::runtime::with_actor(
                orbit_core::composition::from_roots(&global_root, &alpha_orbit)
                    .expect("alpha runtime"),
                ActorIdentity::human("human"),
            );
            for title in ["alpha newer", "alpha newest"] {
                task::add_task(
                    &alpha,
                    TaskAddParams {
                        title: title.to_string(),
                        description: "page".to_string(),
                        ..Default::default()
                    },
                )
                .expect("add task");
            }
            let bravo =
                orbit_core::composition::from_roots(&global_root, &bravo_repo.join(".orbit"))
                    .expect("bravo runtime");
            let off_page = [&alpha, &bravo].map(|runtime| {
                let tasks = task::list_tasks(runtime.stored()).expect("list tasks");
                let seeded = tasks.iter().find(|task| task.description == "seed");
                seeded.expect("seeded task").id.clone()
            });
            drop(bravo);
            drop(alpha);
            write_registry(
                &global_root,
                &[("alpha", &alpha_repo), ("bravo", &bravo_repo)],
            );

            let list = || {
                let server = spawn_server(
                    tmp.path(),
                    true,
                    false,
                    false,
                    &tmp.path().join("process.log"),
                    None,
                    &[],
                );
                let response = json_ok(server.get("/api/tasks/all?limit=2"));
                let titles = response["items"]
                    .as_array()
                    .expect("items")
                    .iter()
                    .map(|task| task["title"].as_str().expect("title").to_string())
                    .collect::<Vec<_>>();
                (
                    titles,
                    response["total"].clone(),
                    response["truncated"].clone(),
                )
            };
            let expected = (
                vec!["alpha newest".to_string(), "alpha newer".to_string()],
                serde_json::json!(4),
                serde_json::json!(true),
            );
            // A first listing proves every envelope against the index, in any
            // process; the proofs outlive its in-memory cache.
            assert_eq!(list(), expected);

            for id in off_page {
                let envelope =
                    find_envelope(&global_root.join("tasks"), &id).expect("task envelope");
                let modified = std::fs::metadata(&envelope)
                    .and_then(|metadata| metadata.modified())
                    .expect("envelope mtime");
                let len = std::fs::metadata(&envelope).expect("envelope").len();
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&envelope)
                    .expect("open envelope in place");
                std::io::Write::write_all(&mut file, &vec![b'{'; len as usize]).expect("overwrite");
                file.set_modified(modified).expect("keep mtime");
            }

            // A cold dashboard: new runtimes, empty caches.
            assert_eq!(list(), expected);
        },
    );
}

/// Human-crew identity is stamped from each task's own workspace: the same crew
/// name is a human crew in `alpha` and an agent crew in `bravo`, and every read
/// and write the dashboard consumes (aggregate list, detail, write response)
/// answers for the workspace that owns the row.
#[test]
fn aggregate_rows_classify_human_crews_per_owning_workspace() {
    isolated(
        "aggregate_pages::aggregate_rows_classify_human_crews_per_owning_workspace",
        || {
            let tmp = tempfile::tempdir().expect("tempdir");
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            let (alpha_orbit, alpha_repo) = seed_workspace(&global, tmp.path(), "alpha");
            let (bravo_orbit, bravo_repo) = seed_workspace(&global, tmp.path(), "bravo");
            std::fs::write(
                alpha_orbit.join("config.toml"),
                "[crews.ops]\nkind = \"human\"\ndescription = \"Operator work\"\n",
            )
            .unwrap();
            std::fs::write(
                bravo_orbit.join("config.toml"),
                "[workflow]\ndefault_crew = \"ops\"\n[crews.ops]\nprovider = \"codex\"\nmodel = \"fixture\"\n",
            )
            .unwrap();
            let mut ids = Vec::new();
            for orbit_dir in [&alpha_orbit, &bravo_orbit] {
                let runtime = orbit_core::runtime::with_actor(
                    orbit_core::composition::from_roots(&global, orbit_dir).expect("runtime"),
                    ActorIdentity::human("human"),
                );
                let task = task::add_task(
                    &runtime,
                    TaskAddParams {
                        title: "ops backlog".into(),
                        description: "assigned to ops".into(),
                        status: Some(TaskStatus::Backlog),
                        crew: Some("ops".into()),
                        ..Default::default()
                    },
                )
                .expect("add ops task");
                ids.push(task.id);
            }
            write_registry(&global, &[("alpha", &alpha_repo), ("bravo", &bravo_repo)]);
            let server = spawn_server(
                tmp.path(),
                true,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[(HOLD_PROJECTION, std::ffi::OsStr::new("1"))],
            );
            let all = json_ok(server.get("/api/tasks/all"));
            let row = |workspace: &str| {
                all["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|item| {
                        item["workspace_id"] == workspace && item["title"] == "ops backlog"
                    })
                    .unwrap_or_else(|| panic!("{workspace} ops row in {all}"))
                    .clone()
            };
            let alpha_row = row("alpha");
            assert_eq!(alpha_row["crew"], "ops");
            assert_eq!(
                alpha_row["human_crew"],
                serde_json::json!({"name": "ops", "description": "Operator work"}),
                "the aggregate row keeps the human crew of its own workspace"
            );
            let bravo_row = row("bravo");
            assert_eq!(bravo_row["crew"], "ops");
            assert!(
                bravo_row.get("human_crew").is_none(),
                "the same name is an agent crew in bravo: {bravo_row}"
            );

            let detail = json_ok(server.get(&format!("/api/tasks/{}?workspace=alpha", ids[0])));
            assert_eq!(detail["human_crew"]["name"], "ops", "the detail carries it");
            let detail = json_ok(server.get(&format!("/api/tasks/{}?workspace=bravo", ids[1])));
            assert!(
                detail.get("human_crew").is_none(),
                "the agent task detail does not"
            );

            let written = json_ok(server.send(
                "PATCH",
                &format!("/api/tasks/{}?workspace=alpha", ids[0]),
                serde_json::json!({"title": "ops backlog"}),
            ));
            assert_eq!(
                written["human_crew"]["name"], "ops",
                "a write response keeps it"
            );
        },
    );
}

/// The two test seams on a row's projection budget: forced expiry returns the
/// degraded summary row with no `crew`, and holding the budget open returns the
/// full row after each stage exceeds its production deadline.
#[test]
fn held_projection_budget_returns_full_rows_and_forced_expiry_degrades_them() {
    isolated(
        "aggregate_pages::held_projection_budget_returns_full_rows_and_forced_expiry_degrades_them",
        || {
            let tmp = tempfile::tempdir().expect("tempdir");
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            let (alpha_orbit, alpha_repo) = seed_workspace(&global, tmp.path(), "alpha");
            std::fs::write(
                alpha_orbit.join("config.toml"),
                "[crews.ops]\nkind = \"human\"\ndescription = \"Operator work\"\n",
            )
            .unwrap();
            let runtime = orbit_core::runtime::with_actor(
                orbit_core::composition::from_roots(&global, &alpha_orbit).expect("runtime"),
                ActorIdentity::human("human"),
            );
            let ops_id = task::add_task(
                &runtime,
                TaskAddParams {
                    title: "ops backlog".into(),
                    description: "assigned to ops".into(),
                    status: Some(TaskStatus::Backlog),
                    crew: Some("ops".into()),
                    ..Default::default()
                },
            )
            .expect("add ops task")
            .id;
            write_registry(&global, &[("alpha", &alpha_repo)]);
            let expire_projection = tmp.path().join("expire-projection");
            let delay_stage = tmp.path().join("delay-stage");
            let server = spawn_server(
                tmp.path(),
                true,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[
                    (HOLD_PROJECTION, std::ffi::OsStr::new("1")),
                    ("ORBIT_HTTP_TEST_DELAY_ROW_STAGE", delay_stage.as_os_str()),
                    (
                        "ORBIT_HTTP_TEST_EXPIRE_PROJECTION",
                        expire_projection.as_os_str(),
                    ),
                ],
            );
            let row = || {
                let all = json_ok(server.get("/api/tasks/all"));
                all["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|item| item["id"] == ops_id.as_str())
                    .unwrap_or_else(|| panic!("{ops_id} row in {all}"))
                    .clone()
            };
            for stage in ["hydration", "projection"] {
                std::fs::write(&delay_stage, stage).unwrap();
                let started = std::time::Instant::now();
                let full = row();
                assert!(
                    started.elapsed() >= std::time::Duration::from_millis(550),
                    "delay reached {stage}"
                );
                assert_eq!(full["crew"], "ops", "held {stage}: {full}");
                assert!(full.get("degraded").is_none(), "held {stage}: {full}");
            }

            // Forced projection expiry with an undelayed hydration read. The
            // assertions hold whether or not hydration met its deadline.
            std::fs::write(&expire_projection, "expire").unwrap();
            std::fs::write(&delay_stage, "projection").unwrap();
            let degraded = row();
            assert_eq!(degraded["degraded"], true, "forced expiry: {degraded}");
            assert!(degraded.get("crew").is_none(), "forced expiry: {degraded}");

            // A hydration miss under the same expiry: the 550 ms delay exceeds
            // the 250 ms hydration deadline, so the summary has no title.
            std::fs::write(&delay_stage, "hydration").unwrap();
            let missed = row();
            assert_eq!(missed["degraded"], true, "hydration miss: {missed}");
            assert!(missed.get("crew").is_none(), "hydration miss: {missed}");
            assert!(missed.get("title").is_none(), "hydration miss: {missed}");
            std::fs::remove_file(&expire_projection).unwrap();

            let full = row();
            assert_eq!(full["crew"], "ops", "held open again: {full}");
        },
    );
}

fn seed_run(runtime: &Run, run_id: &str, job_id: &str, state: JobRunState) -> JobRun {
    let now = Utc::now();
    let run = JobRun {
        build: None,
        executed_on: None,
        run_id: run_id.to_string(),
        job_id: job_id.to_string(),
        attempt: 1,
        state,
        scheduled_at: now,
        started_at: matches!(
            state,
            JobRunState::Running
                | JobRunState::Success
                | JobRunState::Failed
                | JobRunState::Timeout
                | JobRunState::Cancelled
        )
        .then_some(now),
        finished_at: state.is_terminal().then_some(now),
        duration_ms: state.is_terminal().then_some(0),
        created_at: now,
        pid: None,
        pid_start_time: None,
        input: None,
        retry_source_run_id: None,
        knowledge_metrics: None,
        resolved_crew: None,
        crew_model: None,
        steps: Vec::new(),
    };
    write_seeded_run(runtime, &run);
    run
}

fn write_seeded_run(runtime: &Run, run: &JobRun) {
    let workspace_id = runtime.base().workspace_id().expect("workspace id");
    runtime
        .stored()
        .sqlite_store()
        .expect("sqlite store")
        .write(|tx| tx.job_run().put(&workspace_id, run, None))
        .expect("insert job run");
}

#[test]
fn task_search_spans_every_workspace_and_ranks_the_preferred_one_first() {
    isolated(
        "aggregate_pages::task_search_spans_every_workspace_and_ranks_the_preferred_one_first",
        || {
            let tmp = tempfile::tempdir().unwrap();
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            let names = ["search0", "search1"];
            let roots = names
                .iter()
                .map(|name| seed_workspace(&global, tmp.path(), name))
                .collect::<Vec<_>>();
            let bindings = names
                .iter()
                .zip(&roots)
                .map(|(name, (_, repo))| (*name, repo.as_path()))
                .collect::<Vec<_>>();
            write_registry(&global, &bindings);
            let server = spawn_server(
                tmp.path(),
                false,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[],
            );
            for preferred in names {
                let response =
                    json_ok(server.get(&format!("/api/tasks/search?q=search&prefer={preferred}")));
                assert_eq!(response["total"], names.len(), "{response}");
                assert_eq!(response["unavailable"], serde_json::json!([]));
                let owners = response["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|item| item["workspace_id"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>();
                assert_eq!(owners.len(), names.len(), "{response}");
                assert_eq!(
                    owners[0], preferred,
                    "the preferred workspace ranks first whatever its update time: {response}"
                );
            }
        },
    );
}

#[test]
fn task_detail_under_all_resolves_the_owning_workspace() {
    isolated(
        "aggregate_pages::task_detail_under_all_resolves_the_owning_workspace",
        || {
            let tmp = tempfile::tempdir().expect("tempdir");
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            let (alpha_orbit, alpha_repo) = seed_workspace(&global, tmp.path(), "alpha");
            let (bravo_orbit, bravo_repo) = seed_workspace(&global, tmp.path(), "bravo");
            let add = |orbit_dir: &Path, title: &str, status: TaskStatus| {
                task::add_task(
                    &orbit_core::runtime::with_actor(
                        orbit_core::composition::from_roots(&global, orbit_dir).expect("runtime"),
                        ActorIdentity::human("human"),
                    ),
                    TaskAddParams {
                        title: title.into(),
                        description: "owned by one workspace".into(),
                        status: Some(status),
                        ..Default::default()
                    },
                )
                .expect("add task")
                .id
            };
            let alpha_id = add(&alpha_orbit, "alpha backlog", TaskStatus::Backlog);
            let bravo_done = add(&bravo_orbit, "bravo finished", TaskStatus::Done);
            assert_ne!(alpha_id, bravo_done, "task ids are unique on the host");
            write_registry(&global, &[("alpha", &alpha_repo), ("bravo", &bravo_repo)]);
            let server = spawn_server(
                tmp.path(),
                true,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[],
            );

            // Either workspace's task, including a done one, is found by id
            // alone and names its owner.
            let detail = json_ok(server.get(&format!("/api/tasks/{bravo_done}?workspace=all")));
            assert_eq!(detail["id"], bravo_done);
            assert_eq!(detail["status"], "done");
            assert_eq!(detail["workspace_id"], "bravo");
            assert_eq!(detail["workspace_name"], "bravo");
            assert!(detail["workspace_root"].is_string(), "{detail}");
            assert!(detail["description"].is_string(), "the full projection");
            let detail = json_ok(server.get(&format!("/api/tasks/{alpha_id}?workspace=all")));
            assert_eq!(detail["workspace_id"], "alpha");

            // The owner it names is where a follow-up action lands.
            let written = json_ok(server.send(
                "PATCH",
                &format!("/api/tasks/{alpha_id}?workspace=alpha"),
                serde_json::json!({"title": "alpha renamed"}),
            ));
            assert_eq!(written["title"], "alpha renamed");
            let reread = json_ok(server.get(&format!("/api/tasks/{alpha_id}?workspace=all")));
            assert_eq!(reread["title"], "alpha renamed");
            assert_eq!(reread["workspace_id"], "alpha");

            // An id no workspace owns is the usual typed not-found.
            let missing = server.get("/api/tasks/ORB-99999?workspace=all");
            assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
            let missing: serde_json::Value = missing.json().expect("json");
            let scoped = server.get("/api/tasks/ORB-99999?workspace=alpha");
            assert_eq!(scoped.status(), reqwest::StatusCode::NOT_FOUND);
            assert_eq!(missing, scoped.json::<serde_json::Value>().expect("json"));

            // A read scoped to one named workspace never reaches into another.
            let other = server.get(&format!("/api/tasks/{bravo_done}?workspace=alpha"));
            assert_eq!(other.status(), reqwest::StatusCode::NOT_FOUND);
            let plain = json_ok(server.get(&format!("/api/tasks/{bravo_done}?workspace=bravo")));
            assert!(
                plain.get("workspace_id").is_none(),
                "a scoped read keeps its body: {plain}"
            );
        },
    );
}

#[test]
fn task_detail_under_all_never_resolves_replica_checkouts() {
    isolated(
        "aggregate_pages::task_detail_under_all_never_resolves_replica_checkouts",
        || {
            let tmp = tempfile::tempdir().expect("tempdir");
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            // Replica validation needs a local machine identity, and every
            // workspace then needs a logical owner. Create the identity before
            // any task is minted so the owned and replica stores agree with
            // the host's task prefix.
            orbit_registry::ensure_machine_identity(&orbit_common::Env::capture(), &global, || {
                Ok(orbit_registry::NewMachineIdentity {
                    name: "http-fixture".into(),
                    task_prefix: "HF".into(),
                })
            })
            .expect("ensure machine identity");
            let local_machine_id = orbit_registry::machine_identity::load_machine_identity(&global)
                .expect("load machine identity")
                .id;
            let remote_machine_id = "hm_remoteowner00000001".to_string();
            assert_ne!(local_machine_id, remote_machine_id);
            // A follower host's replica checkout of a workspace another
            // machine owns: task content stays on disk and stays openable, but
            // the aggregate must never offer it. Build the checkout dirs
            // without minting tasks first (`seed_workspace` mints through
            // `from_roots`, which ignores the host task prefix and would
            // disagree with the registered open below); tasks are minted
            // through the registered runtimes so their ids agree with the
            // host identity.
            let make_empty_workspace = |name: &str| {
                let repo_root = tmp.path().join(name);
                let orbit_dir = repo_root.join(".orbit");
                std::fs::create_dir_all(&orbit_dir).expect("create .orbit");
                std::fs::write(orbit_dir.join("config.toml"), "").expect("write config");
                std::fs::write(
                    orbit_dir.join("config.yaml"),
                    format!("schema_version: 1\nworkspace_id: ws_{name}\n"),
                )
                .expect("write workspace identity");
                (orbit_dir, repo_root)
            };
            let (_alpha_orbit, alpha_repo) = make_empty_workspace("alpha");
            let (_bravo_orbit, bravo_repo) = make_empty_workspace("bravo");
            let now = Utc::now();
            // Mint both tasks while `bravo` is still an owned checkout —
            // coordination writes are refused in a replica — then rebind it
            // as the follower's replica. The task files stay on disk, as a
            // real replica's would after the owner minted them.
            let mut registry = WorkspaceRegistry {
                workspaces: vec![
                    Workspace {
                        id: "alpha".to_string(),
                        name: "alpha".to_string(),
                        retired_names: Vec::new(),
                        owner_machine_id: Some(local_machine_id.clone()),
                        git_remote: None,
                        ship_mode: None,
                        base_branch: "main".to_string(),
                        status: WorkspaceStatus::Active,
                        created_at: now,
                        updated_at: now,
                    },
                    Workspace {
                        id: "bravo".to_string(),
                        name: "bravo".to_string(),
                        retired_names: Vec::new(),
                        owner_machine_id: Some(local_machine_id.clone()),
                        git_remote: None,
                        ship_mode: None,
                        base_branch: "main".to_string(),
                        status: WorkspaceStatus::Active,
                        created_at: now,
                        updated_at: now,
                    },
                ],
                checkouts: vec![
                    WorkspaceCheckout::owner(
                        "alpha".to_string(),
                        alpha_repo.clone(),
                        alpha_repo.join(".orbit"),
                    ),
                    WorkspaceCheckout::owner(
                        "bravo".to_string(),
                        bravo_repo.clone(),
                        bravo_repo.join(".orbit"),
                    ),
                ],
                ..Default::default()
            };
            let registry_path = global.join("workspaces.json");
            orbit_registry::workspace_registry::save_registry_to(&registry, &registry_path)
                .expect("save owned registry");
            let add = |registry: &WorkspaceRegistry, workspace_id: &str, title: &str| {
                let workspace = registry
                    .workspaces
                    .iter()
                    .find(|workspace| workspace.id == workspace_id)
                    .expect("workspace");
                let checkout = registry
                    .checkouts
                    .iter()
                    .find(|checkout| checkout.workspace_id == workspace_id)
                    .expect("checkout");
                task::add_task(
                    &orbit_core::runtime::with_actor(
                        orbit_cmd::test_support::open_registered_checkout(
                            &global, workspace, checkout,
                        )
                        .and_then(orbit_core::composition::Opening::into_run)
                        .expect("open registered checkout"),
                        ActorIdentity::human("human"),
                    ),
                    TaskAddParams {
                        title: title.into(),
                        description: "owned by one workspace".into(),
                        status: Some(TaskStatus::Backlog),
                        ..Default::default()
                    },
                )
                .expect("add task")
                .id
            };
            let alpha_id = add(&registry, "alpha", "alpha backlog");
            let replica_id = add(&registry, "bravo", "replica only");
            assert_ne!(alpha_id, replica_id, "task ids are unique on the host");
            registry
                .workspaces
                .iter_mut()
                .find(|workspace| workspace.id == "bravo")
                .expect("replica workspace")
                .owner_machine_id = Some(remote_machine_id.clone());
            let bravo_checkout = registry
                .checkouts
                .iter_mut()
                .find(|checkout| checkout.workspace_id == "bravo")
                .expect("replica checkout");
            bravo_checkout.role = Some(WorkspaceCheckoutRole::Replica);
            bravo_checkout.owner_machine_id = Some(remote_machine_id.clone());
            orbit_registry::workspace_registry::save_registry_to(&registry, &registry_path)
                .expect("save replica registry");
            let server = spawn_server(
                tmp.path(),
                true,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[],
            );

            // The owned workspace still resolves through the aggregate.
            let detail = json_ok(server.get(&format!("/api/tasks/{alpha_id}?workspace=all")));
            assert_eq!(detail["id"], alpha_id);
            assert_eq!(detail["workspace_id"], "alpha");

            // An id held only by the replica is the same 404 as an unknown id.
            let replica = server.get(&format!("/api/tasks/{replica_id}?workspace=all"));
            assert_eq!(replica.status(), reqwest::StatusCode::NOT_FOUND);
            let replica: serde_json::Value = replica.json().expect("json");
            assert_eq!(
                replica,
                serde_json::json!({"error": format!("task not found: {replica_id}")}),
                "a replica-only id reads as an unknown id"
            );
            let missing = server.get("/api/tasks/ORB-99999?workspace=all");
            assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
            let missing: serde_json::Value = missing.json().expect("json");
            assert_eq!(
                missing,
                serde_json::json!({"error": "task not found: ORB-99999"}),
                "the unknown-id shape the replica read must match"
            );

            // The merged list never exposes the replica's rows either.
            let all = json_ok(server.get("/api/tasks/all"));
            let items = all["items"].as_array().expect("items");
            assert!(
                items
                    .iter()
                    .any(|item| item["id"] == alpha_id && item["workspace_id"] == "alpha"),
                "the owned task stays listed: {all}"
            );
            assert!(
                items.iter().all(|item| item["workspace_id"] != "bravo"),
                "no replica row is listed: {all}"
            );

            // A read scoped to the replica checkout itself still reaches it;
            // only the aggregate skips replicas.
            let scoped = json_ok(server.get(&format!("/api/tasks/{replica_id}?workspace=bravo")));
            assert_eq!(scoped["id"], replica_id);
        },
    );
}
