//! [ORB-14173] A replica checkout schedules its host-local worktree GC on the
//! host clock, and [ORB-16354] its host-local store GC. Nothing else.
//!
//! The fixture host owns one owner checkout and one replica checkout of a
//! workspace owned by another machine. Both carry the seeded routines. The
//! replica's worktree GC, CI-failure sweep and auto-tasks (including the seeded
//! host-health) are all enabled; only the GC may fire there, and the GC run must
//! retain a task whose prefix it cannot route. The owner checkout's scheduling
//! is the control: its routines are evaluated exactly as before.

use assert_cmd::assert::OutputAssertExt;
use assert_cmd::cargo::cargo_bin_cmd;
use chrono::{Duration as ChronoDuration, Utc};
use orbit_common::test_env;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::tempdir;

use crate::fixture_crew;
use crate::routine_runs::RoutineRuns;

const OWNER: &str = "gc-owner";

const REPLICA: &str = "gc-replica";

const REMOTE_OWNER: &str = "hm_fixture_remote";

#[derive(Debug, PartialEq, Eq)]
struct AutoTaskStateSnapshot {
    definitions_and_assets: BTreeMap<String, Vec<u8>>,
    cursor: Option<Vec<u8>>,
    tasks: Value,
}

#[test]
fn replica_fires_only_its_worktree_gc_routine_and_owner_scheduling_is_unchanged() {
    if !isolated("replica_fires_only_its_worktree_gc_routine_and_owner_scheduling_is_unchanged") {
        return;
    }
    exercise_routine_settlement(false);
}

#[cfg(unix)]
#[test]
fn held_owner_is_settled_before_fixture_teardown_on_assertion_failure() {
    if !isolated("held_owner_is_settled_before_fixture_teardown_on_assertion_failure") {
        return;
    }
    exercise_routine_settlement(true);
}

/// A routine a replica lists as owner-only is refused by `routine breaker` with
/// the owner named, the same `owner_authority` answer `routine enable` gives,
/// not as an unknown routine.
#[test]
fn routine_breaker_refuses_an_owner_only_routine_naming_the_owner() {
    if !isolated("routine_breaker_refuses_an_owner_only_routine_naming_the_owner") {
        return;
    }
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let replica_repo = temp.path().join("replica");
    fs::create_dir_all(&home).expect("create home");
    crate::git_repo::SeededRepo::new(&replica_repo)
        .readme("# replica breaker\n")
        .build();
    run_success(
        &replica_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "replica-breaker-host",
            "--task-prefix",
            "RB",
        ],
    );
    run_success(
        &replica_repo,
        &home,
        &[
            "workspace",
            "init",
            "--name",
            REPLICA,
            "--role",
            "replica",
            "--owner",
            REMOTE_OWNER,
        ],
    );
    let owner_only = format!("ci-failure-sweep-{REPLICA}");
    let listed = run_json(&replica_repo, &home, &["routine", "list", "--json"]);
    assert!(
        listed["owner_only"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["name"] == owner_only.as_str())),
        "fixture routine is owner-only: {listed}"
    );
    for action in ["reset", "bypass"] {
        let output = command(&replica_repo, &home)
            .args(["routine", "breaker", action, &owner_only])
            .output()
            .expect("run routine breaker");
        assert!(
            !output.status.success(),
            "owner-only {action} must be refused"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(REMOTE_OWNER) && !stderr.contains("no routine named"),
            "{action} names the owner instead of an unknown routine: {stderr}"
        );
    }
}

/// [ORB-16354] A replicated workspace's store-gc routine loads, fires, and
/// prunes the local host store. The remote owner has no route, the run never
/// names that owner, and the owner checkout's own workspace-scoped rows stay.
#[test]
fn replica_store_gc_prunes_the_local_store_and_does_not_contact_the_owner() {
    if !isolated("replica_store_gc_prunes_the_local_store_and_does_not_contact_the_owner") {
        return;
    }
    const OLD: &str = "2020-01-01T00:00:00+00:00";

    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let owner_repo = temp.path().join("owner");
    let replica_repo = temp.path().join("replica");
    fs::create_dir_all(&home).expect("create home");
    crate::git_repo::SeededRepo::new(&owner_repo)
        .readme("# replica store gc\n")
        .build();
    crate::git_repo::SeededRepo::new(&replica_repo)
        .readme("# replica store gc\n")
        .build();
    run_success(
        &owner_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "replica-store-gc-host",
            "--task-prefix",
            "RS",
        ],
    );
    fixture_crew::configure_sol(&home.join(".orbit"));
    run_success(&owner_repo, &home, &["workspace", "init", "--name", OWNER]);
    run_success(
        &replica_repo,
        &home,
        &[
            "workspace",
            "init",
            "--name",
            REPLICA,
            "--role",
            "replica",
            "--owner",
            REMOTE_OWNER,
        ],
    );
    let mut runs = RoutineRuns::new(temp, &home, &[&owner_repo, &replica_repo]);
    run_success(
        &owner_repo,
        &home,
        &[
            "config",
            "set",
            "workflow.resource_throttle.enabled",
            "false",
            "--global",
        ],
    );
    // No destination is registered for the replica's owner. A run that tried
    // to call that machine would have nothing to call.
    let hosts = home.join(".orbit/hosts.toml");
    if let Ok(registered) = fs::read_to_string(&hosts) {
        assert!(
            !registered.contains(REMOTE_OWNER),
            "fixture registered a route to the owner: {registered}"
        );
    }

    enable_routine(&replica_repo, "store_gc.yaml");
    enable_routine(&replica_repo, "ci_failure_sweep.yaml");
    fs::write(
        replica_repo.join(".orbit/routines/store_gc_on_delivery.yaml"),
        "schemaVersion: 1\nname: store-gc-on-delivery\nenabled: true\ntrigger:\n  \
         deliveries_landed:\n    branch: main\n    threshold: 1\n    max_wait_minutes: 60\n    \
         coverage: landed_code_review_v1\n    max_items: 1\ntarget: job:store_gc_pipeline\n",
    )
    .expect("write delivery-triggered store gc");

    let replica_id = workspace_id(&replica_repo);
    let owner_id = workspace_id(&owner_repo);
    let now = Utc::now().to_rfc3339();
    {
        let database = home.join(".orbit/orbit.db");
        let db = rusqlite::Connection::open(&database)
            .unwrap_or_else(|error| panic!("open {}: {error}", database.display()));
        for (execution_id, at) in [("old-command", OLD), ("kept-command", now.as_str())] {
            db.execute(
                "INSERT INTO audit_events (execution_id, timestamp, command, role, status, \
                     exit_code, duration_ms, working_directory, pid) \
                 VALUES (?1, ?2, 'task', 'codex', 'success', 0, 1, '.', 1)",
                rusqlite::params![execution_id, at],
            )
            .expect("seed command audit");
        }
        for (workspace_id, event_id, at) in [
            (replica_id.as_str(), "replica-old", OLD),
            (replica_id.as_str(), "replica-kept", now.as_str()),
            (owner_id.as_str(), "owner-old", OLD),
        ] {
            db.execute(
                "INSERT INTO v2_audit_events (workspace_id, event_id, source, schema_version, \
                     event_type, ts, run_id, agent_identity, payload_json) \
                 VALUES (?1, ?2, 'loop_event', 1, 'tool.call.result', ?3, 'jrun-seed', 'codex', \
                     '{}')",
                rusqlite::params![workspace_id, event_id, at],
            )
            .expect("seed run audit");
        }
        for (run_id, workspace_id) in [
            ("jrun-replica-old", replica_id.as_str()),
            ("jrun-owner-old", owner_id.as_str()),
        ] {
            // Leave pid unset. RoutineRuns treats a terminal row whose pid is
            // still this process as a live worker and fails fixture teardown.
            db.execute(
                "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, \
                     scheduled_at, started_at, finished_at, duration_ms, created_at) \
                 VALUES (?1, ?2, 'fixture', 1, 'success', ?3, ?3, ?3, 1, ?3)",
                rusqlite::params![run_id, workspace_id, OLD],
            )
            .expect("seed run");
            db.execute(
                "INSERT INTO job_run_states (workspace_id, run_id, pipeline_state_json) \
                 VALUES (?1, ?2, ?3)",
                rusqlite::params![workspace_id, run_id, "{\"seed\":true}"],
            )
            .expect("seed run state");
        }
    }

    let replica_gc = format!("store-gc-{REPLICA}");
    let owner_gc = format!("store-gc-{OWNER}");
    let replica_ci_sweep = format!("ci-failure-sweep-{REPLICA}");
    let listed = run_json(&owner_repo, &home, &["routine", "list", "--json"]);
    let scheduled = names(&listed["routines"]);
    assert!(
        scheduled.contains(&replica_gc),
        "replica store GC did not load: {listed}"
    );
    assert!(
        scheduled.contains(&owner_gc),
        "owner store GC left the schedulable list: {listed}"
    );
    let owner_only_names = names(&listed["owner_only"]);
    assert!(
        !owner_only_names.contains(&replica_gc),
        "replica store GC was treated as owner work: {listed}"
    );
    assert!(
        !owner_only_names.contains(&owner_gc),
        "owner store GC was treated as owner work: {listed}"
    );
    for name in [&replica_ci_sweep, "store-gc-on-delivery"] {
        assert!(
            owner_only_names.iter().any(|row| row == name),
            "{name} was not kept owner-only: {listed}"
        );
    }

    let baseline = sweep(&owner_repo, &home);
    runs.retain_sweep(&baseline);
    assert_owner_work_refused(&baseline, &replica_ci_sweep);
    assert_owner_work_refused(&baseline, "store-gc-on-delivery");
    make_routine_due(&home, &replica_gc);

    let fired = sweep(&owner_repo, &home);
    runs.retain_sweep(&fired);
    assert_owner_work_refused(&fired, &replica_ci_sweep);
    assert_owner_work_refused(&fired, "store-gc-on-delivery");
    let owner_row = routine_report(&fired, &owner_gc).expect("owner store GC row");
    assert_eq!(owner_row["action"], "skipped", "{owner_row}");
    assert_eq!(
        owner_row["reason"], "disabled_in_definition",
        "owner store GC scheduling changed: {owner_row}"
    );
    let replica_row = routine_report(&fired, &replica_gc).expect("replica store GC row");
    assert!(
        matches!(
            replica_row["action"].as_str(),
            Some("fired" | "retry_fired")
        ),
        "replica store GC did not dispatch: {replica_row}"
    );
    let run_id = replica_row["run_id"]
        .as_str()
        .expect("fired replica store GC carries a run id")
        .to_string();
    let replica_orbit_dir = replica_repo
        .canonicalize()
        .expect("resolve replica checkout")
        .join(".orbit");
    let run = wait_for_terminal_run(&replica_repo, &home, &run_id);
    assert_eq!(run["run"]["state"], "success", "{run}");
    assert_eq!(
        run["pipeline_state"]["initial_input"]["__routine_dispatch_orbit_dir"],
        replica_orbit_dir.to_string_lossy().as_ref(),
        "{run}"
    );
    let sweep_report = &run["pipeline_state"]["pipeline"]["sweep"];
    assert_eq!(sweep_report["audit"]["apply"], true, "{sweep_report}");
    assert_eq!(sweep_report["runs"]["apply"], true, "{sweep_report}");
    assert!(
        sweep_report["audit"]["tables"][0]["rows_removed"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "local command audit was not pruned: {sweep_report}"
    );
    let blob_root = sweep_report["audit"]["blobs"]["root"]
        .as_str()
        .expect("blob root");
    assert!(
        blob_root.contains(
            replica_orbit_dir
                .join("state/audit")
                .to_string_lossy()
                .as_ref()
        ),
        "store GC swept a directory outside the replica checkout: {blob_root}"
    );
    assert!(
        !run["pipeline_state"].to_string().contains(REMOTE_OWNER),
        "store GC run recorded the owner: {run}"
    );
    if let Ok(registered) = fs::read_to_string(&hosts) {
        assert!(
            !registered.contains(REMOTE_OWNER),
            "store GC registered a route to the owner: {registered}"
        );
    }

    let database = home.join(".orbit/orbit.db");
    let db = rusqlite::Connection::open(&database)
        .unwrap_or_else(|error| panic!("reopen {}: {error}", database.display()));
    let count = |sql: &str| -> i64 {
        db.query_row(sql, [], |row| row.get(0))
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM audit_events WHERE execution_id = 'old-command'"),
        0,
        "old host command audit survived"
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM audit_events WHERE execution_id = 'kept-command'"),
        1,
        "command audit inside the window was deleted"
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM v2_audit_events WHERE event_id = 'replica-old'"),
        0
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM v2_audit_events WHERE event_id = 'replica-kept'"),
        1
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM v2_audit_events WHERE event_id = 'owner-old'"),
        1,
        "the owner checkout's run audit was pruned"
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM job_run_states WHERE run_id = 'jrun-replica-old'"),
        0
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM job_runs WHERE run_id = 'jrun-replica-old' \
             AND archived_at IS NOT NULL"
        ),
        1,
        "the replica run row was deleted instead of archived"
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM job_run_states WHERE run_id = 'jrun-owner-old'"),
        1,
        "the owner checkout's run state was pruned"
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM job_runs WHERE run_id = 'jrun-owner-old' AND archived_at IS NULL"
        ),
        1
    );
    drop(runs);
}

fn exercise_routine_settlement(assertion_failure: bool) {
    let temp = tempdir().expect("tempdir");
    let temp_path = temp.path().to_owned();
    let home = temp.path().join("home");
    let owner_repo = temp.path().join("owner");
    let replica_repo = temp.path().join("replica");
    fs::create_dir_all(&home).expect("create home");
    crate::git_repo::SeededRepo::new(&owner_repo)
        .readme("# replica routines\n")
        .build();
    crate::git_repo::SeededRepo::new(&replica_repo)
        .readme("# replica routines\n")
        .build();

    run_success(
        &owner_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "replica-routines-host",
            "--task-prefix",
            "RR",
        ],
    );

    fixture_crew::configure_sol(&home.join(".orbit"));
    run_success(&owner_repo, &home, &["workspace", "init", "--name", OWNER]);
    run_success(
        &replica_repo,
        &home,
        &[
            "workspace",
            "init",
            "--name",
            REPLICA,
            "--role",
            "replica",
            "--owner",
            REMOTE_OWNER,
        ],
    );

    // Own the temporary roots before any worker can be submitted. Discovery
    // on drop also covers a sweep whose CLI output/assertions fail before its
    // submitted IDs can be read.
    let mut runs = RoutineRuns::new(temp, &home, &[&owner_repo, &replica_repo]);
    run_success(
        &owner_repo,
        &home,
        &[
            "config",
            "set",
            "workflow.resource_throttle.enabled",
            "false",
            "--global",
        ],
    );
    for repo in [&owner_repo, &replica_repo] {
        let shown = run_json(repo, &home, &["workspace", "show", "--format", "json"]);
        assert_eq!(shown["registered"], true, "{shown}");
        for (field, expected) in [
            ("repo_root", repo.canonicalize().expect("fixture checkout")),
            (
                "orbit_dir",
                repo.canonicalize()
                    .expect("fixture checkout")
                    .join(".orbit"),
            ),
        ] {
            assert_eq!(
                shown["checkout"][field],
                expected.to_string_lossy().as_ref(),
                "{shown}"
            );
        }
    }

    // Every replica-side candidate is switched on, so only the replica rule
    // can keep the owner work from firing. host-health seeds disabled, like
    // every shipped default, and is switched on here for the replica check.
    let replica_host_health =
        fs::read_to_string(replica_repo.join(".orbit/auto_tasks/host-health.yaml"))
            .expect("replica seeds host-health");
    assert!(
        replica_host_health.contains("enabled: false"),
        "the replica's seeded host-health is disabled: {replica_host_health}"
    );
    enable_auto_task(&replica_repo, "host-health.yaml");
    enable_routine(&replica_repo, "worktree_gc.yaml");
    enable_routine(&replica_repo, "ci_failure_sweep.yaml");
    enable_auto_task(&replica_repo, "qa-sweep.yaml");
    enable_routine(&owner_repo, "worktree_gc.yaml");
    zero_worktree_gc_age_floor(&home);
    let replica_worktree = seed_replica_worktree(&replica_repo, &home);
    #[cfg(unix)]
    runs.hold_owner(&owner_repo);

    let replica_gc = format!("worktree-gc-{REPLICA}");
    let replica_ci_sweep = format!("ci-failure-sweep-{REPLICA}");
    let owner_gc = format!("worktree-gc-{OWNER}");
    let owner_ci_sweep = format!("ci-failure-sweep-{OWNER}");

    // Discovery: the replica GC is listed beside the owner's routines; the
    // replica's CI-failure sweep is listed as owner work with the owner named.
    let listed = run_json(&owner_repo, &home, &["routine", "list", "--json"]);
    let scheduled = names(&listed["routines"]);
    for name in [&replica_gc, &owner_gc, &owner_ci_sweep] {
        assert!(scheduled.contains(name), "{name} not listed: {listed}");
    }
    assert!(!scheduled.contains(&replica_ci_sweep), "{listed}");
    let owner_only = listed["owner_only"]
        .as_array()
        .expect("owner_only array")
        .iter()
        .find(|row| row["name"] == replica_ci_sweep.as_str())
        .unwrap_or_else(|| panic!("replica CI-failure sweep not listed as owner-only: {listed}"));
    assert_eq!(owner_only["owner_machine"], REMOTE_OWNER, "{owner_only}");
    assert!(
        owner_only["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(REMOTE_OWNER)),
        "the refusal names the owner: {owner_only}"
    );

    // An owner-only routine never fires here, so a pause is refused rather
    // than recorded as if it changed something.
    let paused = command(&owner_repo, &home)
        .args(["routine", "pause", &replica_ci_sweep])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    assert!(
        String::from_utf8_lossy(&paused).contains(REMOTE_OWNER),
        "pause refusal names the owner: {}",
        String::from_utf8_lossy(&paused)
    );
    run_success(&owner_repo, &home, &["routine", "pause", &replica_gc]);
    run_success(&owner_repo, &home, &["routine", "resume", &replica_gc]);

    // First observation baselines the cursors; then both GC routines are due.
    let baseline = sweep(&owner_repo, &home);
    runs.retain_sweep(&baseline);
    assert_owner_work_refused(&baseline, &replica_ci_sweep);
    make_routine_due(&home, &replica_gc);
    make_routine_due(&home, &owner_gc);

    let fired = sweep(&owner_repo, &home);
    runs.retain_sweep(&fired);
    assert_owner_work_refused(&fired, &replica_ci_sweep);
    for name in [&replica_gc, &owner_gc] {
        let report = routine_report(&fired, name)
            .unwrap_or_else(|| panic!("{name} was not evaluated: {fired}"));
        assert!(
            matches!(report["action"].as_str(), Some("fired" | "retry_fired")),
            "{name} did not dispatch on its due pass: {report}"
        );
    }
    // Owner evaluation is unchanged: its disabled CI-failure sweep is evaluated as
    // a disabled routine, not deferred to anyone.
    let owner_ci_sweep_row =
        routine_report(&fired, &owner_ci_sweep).expect("owner CI-failure sweep row");
    assert_eq!(
        owner_ci_sweep_row["action"], "skipped",
        "{owner_ci_sweep_row}"
    );
    assert_eq!(
        owner_ci_sweep_row["reason"], "disabled_in_definition",
        "{owner_ci_sweep_row}"
    );
    assert_no_replica_auto_task(&fired);

    // The replica GC run executes in the replica checkout and settles there.
    let gc_run_id = routine_report(&fired, &replica_gc).expect("replica GC row")["run_id"]
        .as_str()
        .expect("fired replica GC carries a run id")
        .to_string();
    let owner_run_id = routine_report(&fired, &owner_gc).expect("owner GC row")["run_id"]
        .as_str()
        .expect("fired owner GC carries a run id")
        .to_string();
    #[cfg(unix)]
    runs.wait_owner_ready();
    let replica_orbit_dir = replica_repo
        .canonicalize()
        .expect("resolve replica checkout")
        .join(".orbit");
    let run = wait_for_terminal_run(&replica_repo, &home, &gc_run_id);
    assert_eq!(run["run"]["state"], "success", "{run}");
    assert_eq!(
        run["pipeline_state"]["initial_input"]["__routine_dispatch_orbit_dir"],
        replica_orbit_dir.to_string_lossy().as_ref(),
        "{run}"
    );
    // This task's foreign prefix has no owner admission or mirror here, so
    // GC retains it without querying an owner whose namespace it cannot verify.
    let reports = run["pipeline_state"]["pipeline"]["reap"]["reports"]
        .as_array()
        .unwrap_or_else(|| panic!("reap reports array: {run}"));
    let retained = reports
        .iter()
        .find(|report| report["task_id"] == "RM-00001")
        .unwrap_or_else(|| panic!("seeded replica worktree was not classified: {run}"));
    assert_eq!(
        retained["action"], "skipped:task_prefix_unroutable",
        "{retained}"
    );
    assert!(replica_worktree.exists(), "retained worktree was removed");
    // [ORB-15613] The sweep's own run view names each kept worktree with its
    // reason and the bytes it still occupies, so a leak shows without code.
    let retained_bytes = retained["retained_bytes"]
        .as_u64()
        .unwrap_or_else(|| panic!("a kept terminal worktree reports its size: {retained}"));
    assert!(retained_bytes > 0, "{retained}");
    let started = Instant::now();
    let shown = command(&replica_repo, &home)
        .args(["run", "show", &gc_run_id])
        .output()
        .expect("run fixture CLI");
    test_env::assert_step_finished("run show", started.elapsed(), &shown.status);
    let shown = String::from_utf8_lossy(&shown.assert().success().get_output().stdout).into_owned();
    let kept_path = retained["path"].as_str().expect("kept worktree path");
    assert!(
        shown.lines().any(|line| line.contains(kept_path)
            && line.contains("skipped:task_prefix_unroutable")
            && line.contains(&format!("retained_bytes={retained_bytes}"))),
        "orbit run show must list the kept worktree with its reason and size:\n{shown}"
    );

    #[cfg(unix)]
    {
        let owner = run_json(
            &owner_repo,
            &home,
            &["run", "show", &owner_run_id, "--json"],
        );
        assert_eq!(
            owner["run"]["state"], "running",
            "owner must still be held: {owner}"
        );
        assert!(
            temp_path.exists(),
            "replica completion must retain shared roots"
        );
    }

    if assertion_failure {
        let settlements = runs.settlements.clone();
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _owned_runs = runs;
            assert!(
                !assertion_failure,
                "exercise fixture assertion-failure cleanup"
            );
        }));
        assert!(panic.is_err(), "the negative control must unwind");
        let settled = settlements.lock().expect("cleanup observations");
        for id in [&gc_run_id, &owner_run_id] {
            let run = settled
                .iter()
                .find(|run| run.run_id == *id)
                .expect("cleanup observed the dispatched run");
            assert_eq!(
                run.state,
                orbit_types::workflow::JobRunState::Success,
                "{run:?}"
            );
        }
        assert!(
            !temp_path.exists(),
            "roots drop only after both workers settle"
        );
    } else {
        runs.release_owner();
        let owner = wait_for_terminal_run(&owner_repo, &home, &owner_run_id);
        assert_eq!(owner["run"]["state"], "success", "{owner}");
        // Explicit settlement checks worker exit as well as terminal history;
        // Drop repeats discovery to protect every earlier assertion.
        runs.settle().expect("settle every fixture worker");
        for run in runs
            .settlements
            .lock()
            .expect("settlement observations")
            .iter()
        {
            assert_eq!(
                run.state,
                orbit_types::workflow::JobRunState::Success,
                "{run:?}"
            );
        }
    }
}

#[test]
fn replica_auto_task_definition_mutations_refuse_without_changing_local_state() {
    if !isolated("replica_auto_task_definition_mutations_refuse_without_changing_local_state") {
        return;
    }
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let owner_repo = temp.path().join("owner");
    let replica_repo = temp.path().join("replica");
    fs::create_dir_all(&home).expect("create home");
    crate::git_repo::SeededRepo::new(&owner_repo)
        .readme("# replica routines\n")
        .build();
    crate::git_repo::SeededRepo::new(&replica_repo)
        .readme("# replica routines\n")
        .build();

    run_success(
        &owner_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "replica-auto-task-host",
            "--task-prefix",
            "RA",
        ],
    );
    fixture_crew::configure_sol(&home.join(".orbit"));
    run_success(&owner_repo, &home, &["workspace", "init", "--name", OWNER]);
    run_success(
        &replica_repo,
        &home,
        &[
            "workspace",
            "init",
            "--name",
            REPLICA,
            "--role",
            "replica",
            "--owner",
            REMOTE_OWNER,
        ],
    );

    // Model a deleted shipped default so restore would write its definition
    // and managed-asset record if the Core authority check were missing.
    fs::remove_file(replica_repo.join(".orbit/auto_tasks/friction-curation.yaml"))
        .expect("remove restore target in isolated fixture");
    let cursor_path = replica_repo.join(".orbit/state/auto-tasks.json");
    fs::create_dir_all(cursor_path.parent().expect("cursor parent"))
        .expect("create cursor directory");
    fs::write(
        &cursor_path,
        r#"{"definitions":{"doc-duties":{"baseline_at":"2026-10-05T00:00:00Z"}}}"#,
    )
    .expect("seed auto-task cursor");

    let listed = run_json(
        &replica_repo,
        &home,
        &["auto-task", "list", "--format", "json"],
    );
    assert!(listed.to_string().contains("qa-sweep"), "{listed}");
    let shown = run_json(
        &replica_repo,
        &home,
        &["auto-task", "show", "qa-sweep", "--json"],
    );
    assert_eq!(shown["name"], "qa-sweep");

    for args in [
        vec![
            "auto-task",
            "add",
            "--name",
            "replica-add-check",
            "--every-minutes",
            "60",
            "--title",
            "Must stay absent",
            "--json",
        ],
        vec![
            "auto-task",
            "update",
            "qa-sweep",
            "--description",
            "Must stay unchanged",
            "--json",
        ],
        vec!["auto-task", "toggle", "qa-sweep", "on", "--json"],
        vec!["auto-task", "delete", "doc-duties", "--json"],
        vec!["auto-task", "restore", "friction-curation", "--json"],
        vec!["auto-task", "mint", "qa-sweep", "--json"],
        // Enabled above, yet owner-pinned: a replica never mints it.
        vec!["auto-task", "mint", "host-health", "--json"],
    ] {
        let before = auto_task_state_snapshot(&replica_repo, &home);
        let mut mutation = command(&replica_repo, &home);
        if args[1] == "delete" {
            // Governed `operator`: an operator is still refused on a replica.
            mutation.env("ORBIT_OPERATOR", "1");
        }
        let output = mutation
            .args(&args)
            .output()
            .expect("run replica auto-task mutation");
        assert!(
            !output.status.success(),
            "orbit {args:?} unexpectedly succeeded"
        );
        let diagnostic = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            diagnostic.contains(REMOTE_OWNER),
            "refusal must name the owner for {args:?}: {diagnostic}"
        );
        assert_eq!(
            auto_task_state_snapshot(&replica_repo, &home),
            before,
            "refused orbit {args:?} must preserve definition bytes, cursor, managed assets, and task state"
        );
    }
}

fn auto_task_state_snapshot(repo: &Path, home: &Path) -> AutoTaskStateSnapshot {
    let definitions_dir = repo.join(".orbit/auto_tasks");
    let definitions_and_assets = fs::read_dir(&definitions_dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", definitions_dir.display()))
        .map(|entry| {
            let entry = entry.expect("read auto-task entry");
            let bytes = fs::read(entry.path())
                .unwrap_or_else(|error| panic!("read {}: {error}", entry.path().display()));
            (entry.file_name().to_string_lossy().into_owned(), bytes)
        })
        .collect();
    let cursor = fs::read(repo.join(".orbit/state/auto-tasks.json")).ok();
    let tasks = run_json(repo, home, &["task", "list", "--json"]);
    AutoTaskStateSnapshot {
        definitions_and_assets,
        cursor,
        tasks,
    }
}

fn assert_owner_work_refused(outcome: &Value, routine: &str) {
    let report = routine_report(outcome, routine)
        .unwrap_or_else(|| panic!("{routine} has no sweep row: {outcome}"));
    assert_eq!(report["action"], "skipped", "{report}");
    assert!(
        report["reason"]
            .as_str()
            .is_some_and(|reason| reason.starts_with("owner_only_in_replica:")
                && reason.contains(REMOTE_OWNER)),
        "{report}"
    );
    assert!(report["run_id"].is_null(), "{report}");
}

fn names(rows: &Value) -> Vec<String> {
    rows.as_array()
        .expect("routine rows")
        .iter()
        .filter_map(|row| row["name"].as_str().map(str::to_owned))
        .collect()
}

/// A finished run in the replica checkout naming a task, and a real, clean
/// worktree at the path GC resolves for that run.
fn seed_replica_worktree(repo: &Path, home: &Path) -> PathBuf {
    let fixture_job = repo.join("gc-fixture.yaml");
    fs::write(
        &fixture_job,
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: gc_fixture_pipeline\nspec:\n  \
         state: enabled\n  kind: workflow\n  steps:\n    - id: nap\n      default_input:\n        \
         seconds: 0\n      spec:\n        type: deterministic\n        action: sleep\n        \
         config: {}\n",
    )
    .expect("write fixture job");
    let run = run_json(
        repo,
        home,
        &[
            "run",
            "job",
            fixture_job.to_str().expect("utf-8 fixture path"),
            "--input",
            "task_id=RM-00001",
            "--input",
            "crew=sol",
            "--wait",
            "--json",
        ],
    );
    assert_eq!(run["state"], "success", "fixture run: {run}");
    let run_id = run["run_id"].as_str().expect("fixture run id");
    let worktree = repo
        .join(".orbit/state/worktrees")
        .join(format!("orbit-{run_id}"));
    crate::git_repo::run(
        repo,
        &[
            "worktree",
            "add",
            "-b",
            "orbit/gc-fixture",
            worktree.to_str().expect("utf-8 worktree path"),
            "HEAD",
        ],
    );
    worktree
}

fn workspace_id(repo: &Path) -> String {
    let config: Value = serde_yaml::from_slice(
        &fs::read(repo.join(".orbit/config.yaml")).expect("read workspace config"),
    )
    .expect("parse workspace config");
    config["workspace_id"]
        .as_str()
        .expect("workspace_id")
        .to_owned()
}

fn enable_routine(repo: &Path, file: &str) {
    let path = repo.join(".orbit/routines").join(file);
    let content = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let mut updated = content.replace("enabled: false", "enabled: true");
    updated = updated
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("cron:") {
                "  cron: \"* * * * *\"".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&path, updated + "\n")
        .unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
}

fn enable_auto_task(repo: &Path, file: &str) {
    let path = repo.join(".orbit/auto_tasks").join(file);
    let content = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    assert!(
        content.lines().any(|line| line.trim() == "enabled: false"),
        "seeded {file} must start disabled so the edit is observable: {content}"
    );
    let updated = content.replacen("enabled: false", "enabled: true", 1);
    assert_ne!(
        updated, content,
        "enable_auto_task did not change seeded {file}"
    );
    assert!(
        updated.lines().any(|line| line.trim() == "enabled: true")
            && !updated.lines().any(|line| line.trim() == "enabled: false"),
        "enable_auto_task must leave {file} enabled: {updated}"
    );
    fs::write(&path, &updated).unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
    let written = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("reread {}: {error}", path.display()));
    assert_eq!(
        written, updated,
        "enable_auto_task write did not stick for {file}"
    );
}

/// Drop the seeded job's whole-worktree age floor so a just-finished fixture
/// run is old enough to classify. Only the `older_than_hours` key changes;
/// `scratch_older_than_hours` keeps its seeded value.
fn zero_worktree_gc_age_floor(home: &Path) {
    let path = home.join(".orbit/resources/jobs/worktree_gc_pipeline.yaml");
    let content = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let scratch_before = exact_key_line(&content, "scratch_older_than_hours:");
    let updated = rewrite_older_than_hours_floor(&content);
    assert_ne!(
        updated,
        content,
        "older_than_hours floor must change in {}",
        path.display()
    );
    assert_eq!(
        exact_key_line(&updated, "scratch_older_than_hours:"),
        scratch_before,
        "scratch_older_than_hours must stay at its seeded value in {}",
        path.display()
    );
    assert!(
        sets_exact_key(&updated, "older_than_hours:", "0"),
        "expected an older_than_hours: 0 key in {}",
        path.display()
    );
    fs::write(&path, updated).unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
}

/// `orbit clock tick --format json` folds auto-tasks into `reports` (`kind:
/// auto_task`) and counts mints in `minted`. A replica is never evaluated.
fn assert_no_replica_auto_task(fired: &Value) {
    let reports = fired["reports"]
        .as_array()
        .unwrap_or_else(|| panic!("sweep json has no reports array: {fired}"));
    let replica_auto: Vec<_> = reports
        .iter()
        .filter(|row| row["kind"] == "auto_task" && row["source"] == REPLICA)
        .collect();
    assert!(
        replica_auto.is_empty(),
        "a replica never evaluates or mints auto-tasks: {replica_auto:?}"
    );
    let minted = fired["minted"]
        .as_u64()
        .unwrap_or_else(|| panic!("sweep json minted count is missing: {fired}"));
    let minted_rows = reports
        .iter()
        .filter(|row| row["kind"] == "auto_task" && row["action"] == "minted")
        .count() as u64;
    assert_eq!(
        minted, minted_rows,
        "minted must count auto_task rows with action minted: {fired}"
    );
    assert_eq!(
        minted, 0,
        "this fixture mints no auto-task, and a replica never can: {fired}"
    );
}

fn exact_key_line(content: &str, key: &str) -> Option<String> {
    content
        .lines()
        .find(|line| line.trim_start().starts_with(key))
        .map(str::to_string)
}

fn sets_exact_key(content: &str, key: &str, value: &str) -> bool {
    content.lines().any(|line| {
        line.trim_start()
            .strip_prefix(key)
            .is_some_and(|rest| rest.trim() == value)
    })
}

/// Rewrite a numeric `older_than_hours` default to 0. A longer key such as
/// `scratch_older_than_hours` does not match, and a templated passthrough
/// (`older_than_hours: "{{ input.older_than_hours }}"`) is not an integer.
fn rewrite_older_than_hours_floor(content: &str) -> String {
    let mut replaced = false;
    let mut updated = content
        .lines()
        .map(|line| {
            let trimmed = line.trim_start();
            let Some(value) = trimmed.strip_prefix("older_than_hours:") else {
                return line.to_string();
            };
            if value.trim().parse::<u64>().is_err() {
                return line.to_string();
            }
            replaced = true;
            let indent = &line[..line.len() - trimmed.len()];
            format!("{indent}older_than_hours: 0")
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        replaced,
        "found no numeric older_than_hours default to rewrite: {content}"
    );
    if content.ends_with('\n') {
        updated.push('\n');
    }
    updated
}

fn sweep(cwd: &Path, home: &Path) -> Value {
    run_json(cwd, home, &["clock", "tick", "--format", "json"])
}

fn routine_report<'a>(outcome: &'a Value, routine: &str) -> Option<&'a Value> {
    outcome["reports"]
        .as_array()?
        .iter()
        .find(|report| report["routine"].as_str() == Some(routine))
}

fn make_routine_due(home: &Path, routine: &str) {
    let database = home.join(".orbit/orbit.db");
    let connection = rusqlite::Connection::open(&database)
        .unwrap_or_else(|error| panic!("open {}: {error}", database.display()));
    let baseline_at = (Utc::now() - ChronoDuration::minutes(1)).to_rfc3339();
    let updated = connection
        .execute(
            "UPDATE routine_cursors SET baseline_at = ?1, last_slot = NULL WHERE routine_name = ?2",
            rusqlite::params![baseline_at, routine],
        )
        .unwrap_or_else(|error| panic!("backdate cursor {routine}: {error}"));
    assert_eq!(updated, 1, "expected a recorded cursor for {routine}");
}

fn wait_for_terminal_run(repo: &Path, home: &Path, run_id: &str) -> Value {
    let deadline = Instant::now() + test_env::FIXTURE_STEP_DEADLINE;
    loop {
        let run = run_json(repo, home, &["run", "show", run_id, "--json"]);
        let terminal = matches!(
            run["run"]["state"].as_str(),
            Some("success" | "failed" | "cancelled" | "timeout" | "interrupted" | "held")
        );
        if terminal || Instant::now() >= deadline {
            return run;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn run_success(cwd: &Path, home: &Path, args: &[&str]) {
    let started = Instant::now();
    let output = command(cwd, home)
        .args(args)
        .output()
        .expect("run fixture CLI");
    test_env::assert_step_finished(&args.join(" "), started.elapsed(), &output.status);
    output.assert().success();
}

fn run_json(cwd: &Path, home: &Path, args: &[&str]) -> Value {
    let started = Instant::now();
    let output = command(cwd, home)
        .args(args)
        .output()
        .expect("run fixture CLI");
    test_env::assert_step_finished(&args.join(" "), started.elapsed(), &output.status);
    let output = output.assert().success().get_output().stdout.clone();
    serde_json::from_slice(&output).unwrap_or_else(|error| {
        panic!(
            "parse JSON from `orbit {}`: {error}\nstdout:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&output)
        )
    })
}

fn command(cwd: &Path, home: &Path) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .timeout(test_env::FIXTURE_STEP_DEADLINE);
    command
}

fn isolated(name: &str) -> bool {
    #[cfg(unix)]
    if crate::workflow_gate::wait_if_requested() {
        // The owner checks these after release. Deleting the shared roots
        // when the replica finishes would fail this supervised step and the
        // subsequent successful-terminal assertions.
        let home = std::env::var_os("HOME").expect("owner's isolated home");
        assert!(
            Path::new(&home).join(".orbit/orbit.db").is_file(),
            "owner resumes before HOME teardown"
        );
        assert!(
            std::env::current_dir()
                .expect("owner checkout still exists")
                .join(".orbit")
                .is_dir(),
            "owner resumes before checkout teardown"
        );
        std::process::exit(0);
    }
    const MARKER: &str = "ORBIT_REPLICA_ROUTINES_CHILD";
    if std::env::var(MARKER).ok().as_deref() == Some(name) {
        return true;
    }
    let temp = tempdir().expect("child test output");
    let qualified = format!("replica_routines::{name}");
    let mut child = std::process::Command::new(std::env::current_exe().expect("test executable"));
    test_env::clear_inherited_authority(|key| {
        child.env_remove(key);
    });
    child
        .args(["--exact", &qualified, "--nocapture", "--test-threads=1"])
        .env(MARKER, name);
    let output = test_env::run_child_test(&mut child, &qualified, temp.path());
    test_env::assert_child_test_passed(&qualified, output.status, &output.stdout, &output.stderr);
    false
}
