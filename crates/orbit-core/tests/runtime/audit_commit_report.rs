//! A committed tool mutation stays a success when its audit insert fails
//! [ORB-16383].
//!
//! The audit row is written after the tool's own store commits, in the global
//! audit database. Reporting that insert as a call failure makes a caller
//! that retries errors create a second object. The failure here is a trigger,
//! so the test does not hold a database lock or wait out a busy timeout.
//!
//! An audit insert that loses only to another writer's SQLite lock is retried
//! once. The busy result is told apart by its typed lock-busy class, not by
//! SQLite's message text, so that case holds a real writer lock.
//!
//! A mutating call reserves its audit record before it runs. A reservation
//! that cannot be made refuses the call with nothing changed; completion
//! writes the row and deletes the reservation together; and a reservation
//! whose process ended is marked unresolved and kept: no row is guessed for
//! it and nothing runs it again.

use orbit_core::adapter::command::{GlobalCallEffect, GlobalToolCall, ToolEntryPoint};
use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_core::runtime::audit::reservation::{AuditReservationPass, AuditReservationState};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::prelude::*;

pub(super) const FAILED_AUDIT_TITLE: &str = "audit insert fails after the task commits";

const NORMAL_TITLE: &str = "audit insert commits with the task";

fn committed_task_add_stays_success_when_its_audit_insert_fails() {
    let (_root, runtime, repo_root, database) = test_runtime();
    install_audit_failure(&database);

    let failed = add_unless_the_call_reports_failure(&runtime, &repo_root, FAILED_AUDIT_TITLE);
    let id = failed["id"]
        .as_str()
        .expect("success names the committed task")
        .to_string();
    assert_eq!(failed["audit_warning"]["code"], "audit_row_unpersisted");
    assert_eq!(
        failed["audit_warning"]["committed"]["tool"],
        "orbit.task.add"
    );
    assert_eq!(failed["audit_warning"]["committed"]["id"], id);
    let message = failed["audit_warning"]["message"]
        .as_str()
        .expect("warning message");
    assert!(
        message.contains(&id) && message.contains("injected audit write failure"),
        "the warning must name the committed task and the audit failure: {message}"
    );
    assert!(
        failed.get("code").is_none(),
        "the success document must not carry an error code: {failed}"
    );

    let stored = task::get_task(runtime.stored(), &id).expect("the task was committed");
    assert_eq!(stored.title, FAILED_AUDIT_TITLE);
    let committed = tasks_titled(&runtime, FAILED_AUDIT_TITLE);
    assert_eq!(
        committed,
        vec![id.clone()],
        "a caller that saw this success must not have retried into a second task"
    );
    assert_eq!(
        audit_rows(&runtime).len(),
        0,
        "the forced audit failure must not leave a row for the call"
    );
    let reserved = reservation_ids(&database);
    assert_eq!(
        reserved.len(),
        1,
        "the call whose row failed keeps its reservation"
    );

    clear_audit_failure(&database);
    let normal = add_unless_the_call_reports_failure(&runtime, &repo_root, NORMAL_TITLE);
    assert!(
        normal.get("audit_warning").is_none(),
        "a persisted audit row is not a warning: {normal}"
    );
    let rows = audit_rows(&runtime);
    assert_eq!(
        rows.len(),
        1,
        "the call whose audit insert succeeded has exactly one row: {rows:?}"
    );
    assert_eq!(tasks_titled(&runtime, NORMAL_TITLE).len(), 1);
    assert_eq!(tasks_titled(&runtime, FAILED_AUDIT_TITLE), vec![id.clone()]);
    assert_eq!(
        reservation_ids(&database),
        reserved,
        "a completed call leaves no reservation of its own"
    );

    // A reservation is pending while its process runs, and a pass leaves it.
    assert_eq!(
        reservation_states(&runtime),
        vec![AuditReservationState::Pending]
    );
    assert_eq!(resolve(&runtime), AuditReservationPass::default());
    assert_eq!(reservation_ids(&database), reserved);

    // Once its process has ended, a read reports it unresolved and writes
    // nothing; a pass marks it once and keeps it.
    mark_reservations_ended(&database);
    assert_eq!(
        reservation_states(&runtime),
        vec![AuditReservationState::Unresolved]
    );
    assert!(unresolved_stamps(&database).iter().all(Option::is_none));
    assert_eq!(
        resolve(&runtime),
        AuditReservationPass {
            cleared: 0,
            marked_unresolved: 1
        }
    );
    assert_eq!(
        reservation_ids(&database),
        reserved,
        "the reservation is kept"
    );
    let stamped = unresolved_stamps(&database);
    assert!(stamped[0].is_some(), "the reservation is marked unresolved");
    assert!(
        rows_for_execution(&runtime, &reserved[0]).is_empty(),
        "no outcome is recorded for an unresolved call"
    );
    assert_eq!(
        tasks_titled(&runtime, FAILED_AUDIT_TITLE),
        vec![id.clone()],
        "nothing runs the call again"
    );

    assert_eq!(resolve(&runtime), AuditReservationPass::default());
    assert_eq!(unresolved_stamps(&database), stamped, "marked once");
    assert_eq!(audit_rows(&runtime).len(), 1);

    // A reservation records what the call was aimed at, apart from the run's
    // own task: a task add names no identifier, and an update run for one
    // task that targets another names the task it updates.
    let normal_id = normal["id"].as_str().expect("normal task id");
    let connection = rusqlite::Connection::open(&database).expect("open audit database");
    connection
        .execute_batch(
            "CREATE TRIGGER injected_update_audit_failure
             BEFORE INSERT ON audit_events
             WHEN NEW.command = 'tool' AND NEW.tool_name = 'orbit.task.update'
             BEGIN
                 SELECT RAISE(ABORT, 'injected audit write failure');
             END;",
        )
        .expect("install update audit failure trigger");
    let scoped = orbit_common::test_env::scoped([("ORBIT_TASK_ID", Some(normal_id))]);
    let env = orbit_common::EnvSnapshot::capture();
    let updated =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context_and_env(
            &runtime,
            &env,
            orbit_core::adapter::command::ToolCommandCall {
                name: "orbit.task.update",
                input: json!({"id": id, "description": "Updated by another task's run."}),
                agent_override: None,
                model_override: Some("grok".into()),
                entry_point: orbit_core::adapter::command::ToolEntryPoint::Cli,
                session_context: orbit_types::tool::ToolSessionContext::default(),
            },
        )
        .expect("the update commits")
        .value;
    drop(scoped);
    assert_eq!(
        updated["audit_warning"]["code"], "audit_row_unpersisted",
        "{updated}"
    );
    let targets = connection
        .prepare("SELECT tool_name, task_id, target FROM audit_reservations ORDER BY tool_name")
        .expect("prepare targets")
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .expect("read targets")
        .collect::<Result<Vec<_>, _>>()
        .expect("targets");
    assert_eq!(
        targets,
        vec![
            (
                "orbit.task.add".to_string(),
                None,
                Some(orbit_store::contract::AUDIT_RESERVATION_NO_TARGET.to_string())
            ),
            (
                "orbit.task.update".to_string(),
                Some(normal_id.to_string()),
                Some(format!("id={id}"))
            ),
        ],
        "each reservation names its call's target apart from the run's task"
    );
}

/// A mutating call whose reservation cannot be written does not run: the
/// caller is told nothing changed, and no task, row or reservation exists.
fn mutating_call_is_refused_when_its_audit_record_cannot_be_reserved() {
    let (_root, runtime, repo_root, database) = test_runtime();
    install_reservation_failure(&database);

    let error = orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.add",
        add_input(&repo_root, FAILED_AUDIT_TITLE),
        None,
        Some("grok".into()),
    )
    .expect_err("an unreserved mutating call is refused");
    let message = error.to_string();
    assert!(
        message.contains("Nothing was changed") && message.contains("orbit.db"),
        "the refusal says nothing changed and names the audit database: {message}"
    );
    assert!(tasks_titled(&runtime, FAILED_AUDIT_TITLE).is_empty());
    assert!(audit_rows(&runtime).is_empty());
    assert!(reservation_ids(&database).is_empty());
}

/// A read-only call makes no reservation, so one that could not be written
/// does not stop it. A global call reserves only when it may change
/// something: a registered read and a refusal already in hand do not.
fn read_only_call_makes_no_reservation() {
    let (root, runtime, repo_root, database) = test_runtime();
    install_reservation_failure(&database);

    // The GitHub read below must run against a fixture `gh`, never the
    // host's: the scenario child inherits the host PATH (behind an empty
    // bin) and XDG_CONFIG_HOME, so the real `gh` would read the operator's
    // stored login there and validate it against api.github.com. Point
    // PATH at only the fixture bin and the credential locations Orbit
    // forwards to a `gh` child at empty fixture dirs, as the brokered
    // builtin fixture does for its host `gh`.
    let bin = root.path().join("bin");
    let xdg_config = root.path().join("xdg-config");
    let gh_config = root.path().join("gh-config");
    for dir in [&bin, &xdg_config, &gh_config] {
        std::fs::create_dir_all(dir).expect("fixture gh directories");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(bin.join("gh"), "#!/bin/sh\necho 'fixture-gh-auth-status'\n")
            .expect("write fixture gh");
        std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755))
            .expect("make fixture gh executable");
    }
    const HOST_GH_ENV: [&str; 7] = [
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
        "GH_HOST",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ];
    let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> =
        orbit_common::EnvSnapshot::capture()
            .vars()
            .filter(|(name, _)| {
                !matches!(
                    name.to_str(),
                    Some(name)
                        if name.eq_ignore_ascii_case("PATH") || HOST_GH_ENV.contains(&name)
                )
            })
            .map(|(name, value)| (name.to_os_string(), value.to_os_string()))
            .collect();
    vars.push(("PATH".into(), bin.as_os_str().to_os_string()));
    vars.push((
        "XDG_CONFIG_HOME".into(),
        xdg_config.as_os_str().to_os_string(),
    ));
    vars.push(("GH_CONFIG_DIR".into(), gh_config.as_os_str().to_os_string()));
    let runtime = orbit_core::test_support::with_runtime_env(
        runtime,
        orbit_common::EnvSnapshot::from_vars(vars),
    );

    orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.list",
        json!({ "workspace": repo_root.to_string_lossy() }),
        None,
        Some("grok".into()),
    )
    .expect("a read-only call runs without a reservation");
    // The reads `orbit attention` gives up at its deadline: one whose process
    // then ends leaves nothing held.
    let auth_status = orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "github.auth.status",
        json!({}),
        None,
        Some("grok".into()),
    )
    .expect("a GitHub read runs without a reservation");
    // The fixture answered, so the host's `gh` and any login it holds never
    // ran. Without the fixture this answer is the host CLI's own.
    #[cfg(unix)]
    {
        assert!(
            auth_status["available"].as_bool() == Some(true)
                && auth_status["stdout"]
                    .as_str()
                    .is_some_and(|stdout| stdout.contains("fixture-gh-auth-status")),
            "the GitHub read must run the fixture gh: {auth_status}"
        );
    }
    #[cfg(not(unix))]
    {
        assert_eq!(
            auth_status["reason"], "cli_absent",
            "with only the fixture bin on PATH no host gh can run: {auth_status}"
        );
    }

    let global_root = root.path().join("global");
    let global_call =
        |effect: GlobalCallEffect,
         dispatch: fn(Value) -> Result<Value, orbit_common::OrbitError>| {
            orbit_core::adapter::command::execute_global_in_process_tool_dispatch(
                &orbit_common::EnvSnapshot::capture(),
                GlobalToolCall {
                    opener: orbit_core::composition::store_opener(),
                    global_root: &global_root,
                    name: "orbit.workspace.list",
                    input: json!({}),
                    entry_point: ToolEntryPoint::Mcp,
                    session_context: Default::default(),
                },
                effect,
                dispatch,
            )
        };
    global_call(GlobalCallEffect::ReadOnly, |_| {
        Ok(json!({ "workspaces": [] }))
    })
    .expect("a registered global read runs without a reservation");
    let refused = global_call(GlobalCallEffect::Refusal, |_| {
        Err(orbit_common::OrbitError::InvalidInput(
            "refused in hand".into(),
        ))
    })
    .expect_err("the refusal in hand is returned");
    assert!(
        refused.to_string().contains("refused in hand"),
        "a refusal is recorded without a reservation: {refused}"
    );
    let unknown = global_call(GlobalCallEffect::MayChange, |_| Ok(json!({})))
        .expect_err("a call that may change something must reserve first");
    assert!(
        unknown.to_string().contains("Nothing was changed"),
        "{unknown}"
    );
    assert!(reservation_ids(&database).is_empty());
}

/// Reservations an older Orbit left for GitHub reads do not warn, while an
/// ended call that may have changed something is listed beside them, and so
/// is a read with a recorded step.
fn doctor_counts_only_reservations_of_calls_that_may_change_something() {
    use orbit_core::app::doctor::{WorkspaceDoctorStatus, doctor_report_probes};

    let (_root, runtime, _repo_root, database) = test_runtime();
    let reserve = |execution_id: &str, tool: &str| {
        rusqlite::Connection::open(&database)
            .expect("open audit database")
            .execute(
                "INSERT INTO audit_reservations
                     (execution_id, created_at, tool_name, entry_point, role, pid, records_steps)
                 VALUES (?1, '2026-01-01T00:00:00.000000Z', ?2, 'run', 'agent', 1, 1)",
                [execution_id, tool],
            )
            .expect("insert a reservation");
        mark_reservations_ended(&database);
    };
    let row = || {
        doctor_report_probes()
            .find(|probe| probe.name == "audit-reservations")
            .expect("the doctor reports audit reservations")
            .run(
                &runtime,
                &orbit_common::EnvSnapshot::capture(),
                false,
                &crate::attention_host_health::NoHost,
            )
            .remove(0)
    };

    reserve("read-list", "github.run.list");
    reserve("read-auth", "github.auth.status");
    let reads = row();
    assert_eq!(reads.status, WorkspaceDoctorStatus::Ok, "{reads:?}");
    assert!(
        reads.message.contains("2 reservation(s) of read-only"),
        "the leftovers are stated, not hidden: {reads:?}"
    );

    reserve("change", "orbit.task.add");
    reserve("unregistered", "github.unknown");
    reserve("read-stepped", "github.run.view");
    rusqlite::Connection::open(&database)
        .expect("open audit database")
        .execute(
            "INSERT INTO audit_steps (execution_id, step, recorded_at, kind, code_path, outcome)
             VALUES ('read-stepped', 1, '2026-01-01T00:00:00.000000Z', 'store_commit', 'x.rs:1',
                     'committed')",
            [],
        )
        .expect("record a step");
    let changes = row();
    assert_eq!(
        changes.status,
        WorkspaceDoctorStatus::Warning,
        "{changes:?}"
    );
    for listed in ["change (", "unregistered (", "read-stepped ("] {
        assert!(changes.message.contains(listed), "{listed}: {changes:?}");
    }
    assert!(
        changes.message.contains("3 unresolved call(s)")
            && !changes.message.contains("read-list")
            && !changes.message.contains("read-auth"),
        "{changes:?}"
    );
}

/// A completed call leaves one row and no reservation.
fn completed_call_leaves_one_row_and_no_reservation() {
    let (_root, runtime, repo_root, database) = test_runtime();
    let added = add_unless_the_call_reports_failure(&runtime, &repo_root, NORMAL_TITLE);
    assert!(added.get("audit_warning").is_none(), "{added}");
    assert_eq!(audit_rows(&runtime).len(), 1);
    assert!(reservation_ids(&database).is_empty());
}

/// Passes running together mark an ended reservation once and write no row,
/// and a reservation whose own call's row exists is only deleted. A row under
/// the same execution id from another process clears nothing.
fn concurrent_resolution_marks_once_and_writes_no_row() {
    let (_root, runtime, repo_root, database) = test_runtime();
    install_audit_failure(&database);
    add_unless_the_call_reports_failure(&runtime, &repo_root, FAILED_AUDIT_TITLE);
    clear_audit_failure(&database);
    let reserved = reservation_ids(&database);
    assert_eq!(reserved.len(), 1);

    add_unless_the_call_reports_failure(&runtime, &repo_root, NORMAL_TITLE);
    add_unless_the_call_reports_failure(&runtime, &repo_root, NORMAL_TITLE);
    let completed = audit_rows(&runtime);
    assert_eq!(completed.len(), 2);
    // Two reservations left beside written rows: the second row is not its
    // own call's, because the reservation names another process.
    let connection = rusqlite::Connection::open(&database).expect("open audit database");
    for row in &completed {
        connection
            .execute(
                "INSERT INTO audit_reservations
                     (execution_id, created_at, tool_name, entry_point, role, pid)
                 SELECT execution_id, '2026-01-01T00:00:00.000000Z', tool_name, subcommand, role, 1
                 FROM audit_events WHERE execution_id = ?1",
                [&row.execution_id],
            )
            .expect("insert a reservation beside its row");
    }
    mark_reservations_ended(&database);
    connection
        .execute(
            "UPDATE audit_reservations SET pid = ?2 WHERE execution_id = ?1",
            rusqlite::params![completed[0].execution_id, completed[0].pid],
        )
        .expect("name the process that wrote the row");

    let barrier = std::sync::Barrier::new(2);
    let passes: Vec<AuditReservationPass> = std::thread::scope(|scope| {
        let passes: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    resolve(&runtime)
                })
            })
            .collect();
        passes
            .into_iter()
            .map(|pass| pass.join().expect("resolution pass"))
            .collect()
    });
    let cleared: u64 = passes.iter().map(|pass| pass.cleared).sum();
    let marked: u64 = passes.iter().map(|pass| pass.marked_unresolved).sum();
    assert_eq!(
        (cleared, marked),
        (1, 2),
        "each reservation is decided once"
    );
    let mut kept = vec![reserved[0].clone(), completed[1].execution_id.clone()];
    kept.sort();
    assert_eq!(reservation_ids(&database), kept);
    assert!(unresolved_stamps(&database).iter().all(Option::is_some));
    assert!(rows_for_execution(&runtime, &reserved[0]).is_empty());
    assert_eq!(audit_rows(&runtime).len(), 2);
    assert_eq!(resolve(&runtime), AuditReservationPass::default());
}

/// A write that succeeds but changes no row is not a reservation or a
/// completion. A reservation that inserted nothing refuses the call; a
/// completion whose row inserted nothing rolls back, keeps the reservation
/// and is reported as the usual warning.
fn audit_writes_that_change_no_row_are_refused() {
    let (_root, runtime, repo_root, database) = test_runtime();
    let connection = rusqlite::Connection::open(&database).expect("open audit database");
    connection
        .execute_batch(
            "CREATE TRIGGER ignored_reservation BEFORE INSERT ON audit_reservations
             BEGIN SELECT RAISE(IGNORE); END;",
        )
        .expect("install ignored reservation trigger");
    let error = orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.add",
        add_input(&repo_root, FAILED_AUDIT_TITLE),
        None,
        Some("grok".into()),
    )
    .expect_err("a reservation that inserted no row refuses the call");
    assert!(
        error.to_string().contains("Nothing was changed"),
        "the refusal says nothing changed: {error}"
    );
    assert!(tasks_titled(&runtime, FAILED_AUDIT_TITLE).is_empty());
    assert!(audit_rows(&runtime).is_empty());

    connection
        .execute_batch(
            "DROP TRIGGER ignored_reservation;
             CREATE TRIGGER ignored_row BEFORE INSERT ON audit_events
             WHEN NEW.tool_name = 'orbit.task.add'
             BEGIN SELECT RAISE(IGNORE); END;",
        )
        .expect("install ignored row trigger");
    let added = add_unless_the_call_reports_failure(&runtime, &repo_root, NORMAL_TITLE);
    assert_eq!(
        added["audit_warning"]["code"], "audit_row_unpersisted",
        "a completion that inserted no row is the usual warning: {added}"
    );
    assert_eq!(tasks_titled(&runtime, NORMAL_TITLE).len(), 1);
    assert!(audit_rows(&runtime).is_empty());
    assert_eq!(
        reservation_ids(&database).len(),
        1,
        "the completion rolled back and kept the reservation"
    );
}

/// A committed mutating call whose audit insert outlasts one busy timeout
/// behind another connection's writer lock retries the insert once, so the
/// row still lands. The lock is released only after the dispatcher reports
/// that its first insert lost to it, so no host speed lets the first insert
/// outwait the holder: without the retry the call returns an `audit_warning`
/// and no row.
fn audit_insert_held_out_by_a_sqlite_writer_lock_is_retried() {
    orbit_common::storage::sqlite::with_sqlite_busy_timeout(500, || {
        let (_root, runtime, repo_root, database) = test_runtime();
        let (take, take_rx) = std::sync::mpsc::channel::<()>();
        let (held, held_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            // Taken once the call has reserved its record, so only the
            // completing insert meets the lock.
            if take_rx.recv().is_err() {
                return;
            }
            let connection = rusqlite::Connection::open(&database).expect("open audit database");
            connection
                .execute_batch("BEGIN IMMEDIATE;")
                .expect("hold the audit writer lock");
            held.send(()).expect("report the held lock");
            // Released by the first insert's loss, or when the call returns.
            let _ = release_rx.recv();
            connection
                .execute_batch("ROLLBACK;")
                .expect("release the audit writer lock");
        });

        let first_attempt_lost = Arc::new(AtomicBool::new(false));
        let subscriber = tracing_subscriber::registry().with(FirstInsertLostTheLock {
            observed: first_attempt_lost.clone(),
            take: Mutex::new(Some((take, held_rx))),
            release: Mutex::new(release.clone()),
        });
        let added = tracing::subscriber::with_default(subscriber, || {
            orbit_core::adapter::command::execute_tool_command(
                &runtime,
                "orbit.task.add",
                add_input(&repo_root, FAILED_AUDIT_TITLE),
                None,
                Some("grok".into()),
            )
        });
        // A call that never reported the loss must not leave the holder blocked.
        let _ = release.send(());
        holder.join().expect("the holder releases the lock");
        let added = added.expect("a committed call succeeds behind the audit lock");

        assert!(
            first_attempt_lost.load(Ordering::SeqCst),
            "the first audit insert never reported losing the lock: {added}"
        );
        assert!(
            added.get("audit_warning").is_none(),
            "the retried insert persisted: {added}"
        );
        assert_eq!(audit_rows(&runtime).len(), 1, "exactly one audit row");
    });
}

/// Has the holder take the writer lock once the call reports its reservation,
/// and releases it when the dispatcher reports that its first audit insert
/// lost to it and is retrying.
struct FirstInsertLostTheLock {
    observed: Arc<AtomicBool>,
    #[allow(clippy::type_complexity)]
    take: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    release: Mutex<std::sync::mpsc::Sender<()>>,
}

impl<S: tracing::Subscriber> Layer<S> for FirstInsertLostTheLock {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        if message
            .0
            .contains("audit record reserved before the call runs")
            && let Some((take, held)) = self.take.lock().expect("take channel").take()
        {
            take.send(()).expect("ask the holder for the lock");
            held.recv().expect("the holder takes the lock");
        }
        if *event.metadata().level() == tracing::Level::WARN
            && message
                .0
                .contains("committed tool call lost the audit-store lock")
        {
            self.observed.store(true, Ordering::SeqCst);
            let _ = self.release.lock().expect("release sender").send(());
        }
    }
}

/// The caller from the incident: a reported failure is retried once, and a
/// success is not. Retrying the success path would hide the bug.
pub(super) fn add_unless_the_call_reports_failure(
    runtime: &Run,
    repo_root: &Path,
    title: &str,
) -> Value {
    let input = add_input(repo_root, title);
    match orbit_core::adapter::command::execute_tool_command(
        runtime,
        "orbit.task.add",
        input.clone(),
        None,
        Some("grok".into()),
    ) {
        Ok(value) => value,
        Err(error) => {
            let retry = orbit_core::adapter::command::execute_tool_command(
                runtime,
                "orbit.task.add",
                input,
                None,
                Some("grok".into()),
            );
            panic!(
                "orbit.task.add reported failure after committing ({error}); \
                 retrying that failure left {:?} task(s) titled {title:?}. \
                 retry result: {retry:?}",
                tasks_titled(runtime, title)
            );
        }
    }
}

fn add_input(repo_root: &Path, title: &str) -> Value {
    json!({
        "title": title,
        "description": "Fixture for an audit insert that fails after commit.",
        "acceptance_criteria": ["The committed task is not reported as a failed call."],
        "complexity": "low",
        "workspace": repo_root.to_string_lossy(),
        "type": "bug",
        "model": "grok",
    })
}

pub(super) fn tasks_titled(runtime: &Run, title: &str) -> Vec<String> {
    task::list_tasks(runtime.stored())
        .expect("list tasks")
        .into_iter()
        .filter(|task| task.title == title)
        .map(|task| task.id)
        .collect()
}

pub(super) fn audit_rows(runtime: &Run) -> Vec<orbit_types::telemetry::AuditEvent> {
    orbit_core::app::audit::list_audit_events(
        runtime.stored(),
        None,
        Some("orbit.task.add".to_string()),
        None,
        None,
        20,
    )
    .expect("list audit rows")
}

fn resolve(runtime: &Run) -> AuditReservationPass {
    runtime
        .stored()
        .resolve_audit_reservations()
        .expect("resolve audit reservations")
}

fn reservation_states(runtime: &Run) -> Vec<AuditReservationState> {
    runtime
        .stored()
        .held_audit_reservations()
        .expect("held audit reservations")
        .into_iter()
        .map(|held| held.state)
        .collect()
}

fn unresolved_stamps(database: &Path) -> Vec<Option<String>> {
    let connection = rusqlite::Connection::open(database).expect("open audit database");
    let mut statement = connection
        .prepare("SELECT unresolved_at FROM audit_reservations ORDER BY execution_id")
        .expect("prepare stamp listing");
    statement
        .query_map([], |row| row.get(0))
        .expect("list stamps")
        .collect::<Result<_, _>>()
        .expect("read stamps")
}

pub(super) fn rows_for_execution(
    runtime: &Run,
    execution_id: &str,
) -> Vec<orbit_types::telemetry::AuditEvent> {
    audit_rows(runtime)
        .into_iter()
        .filter(|row| row.execution_id == execution_id)
        .collect()
}

pub(super) fn reservation_ids(database: &Path) -> Vec<String> {
    let connection = rusqlite::Connection::open(database).expect("open audit database");
    let mut statement = connection
        .prepare("SELECT execution_id FROM audit_reservations ORDER BY execution_id")
        .expect("prepare reservation listing");
    statement
        .query_map([], |row| row.get(0))
        .expect("list reservations")
        .collect::<Result<_, _>>()
        .expect("read reservations")
}

/// Point every reservation at a process that has exited, as when the call's
/// process ends before it completes its record.
pub(super) fn mark_reservations_ended(database: &Path) {
    let mut child = std::process::Command::new("true")
        .spawn()
        .expect("spawn a short-lived process");
    let pid = child.id();
    child.wait().expect("reap the short-lived process");
    let connection = rusqlite::Connection::open(database).expect("open audit database");
    connection
        .execute(
            "UPDATE audit_reservations SET pid = ?1, pid_start_time = NULL, host = ?2",
            rusqlite::params![
                pid,
                orbit_common::EnvSnapshot::capture()
                    .hostname()
                    .and_then(std::ffi::OsStr::to_str)
            ],
        )
        .expect("mark reservations ended");
}

fn install_reservation_failure(database: &Path) {
    let connection = rusqlite::Connection::open(database).expect("open audit database");
    connection
        .execute_batch(
            "CREATE TRIGGER injected_reservation_failure
             BEFORE INSERT ON audit_reservations
             BEGIN
                 SELECT RAISE(ABORT, 'injected reservation failure');
             END;",
        )
        .expect("install reservation failure trigger");
}

pub(super) fn test_runtime() -> (TempDir, Run, PathBuf, PathBuf) {
    crate::scenarios::require_isolated_mutable_fixture("audit_commit_report::test_runtime");
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = root.path().join("global");
    let repo_root = root.path().join("repo");
    let workspace_root = repo_root.join(".orbit");
    std::fs::create_dir_all(&global_root).expect("global root");
    std::fs::create_dir_all(&workspace_root).expect("workspace root");
    let runtime = orbit_core::composition::from_roots(&global_root, &workspace_root)
        .expect("build test runtime");
    let database = orbit_config::resolved_audit_db_path(
        &orbit_common::EnvSnapshot::capture(),
        &orbit_config::ConfigRoots::new(&global_root, &workspace_root),
    )
    .expect("audit database path");
    (root, runtime, repo_root, database)
}

pub(super) fn install_audit_failure(database: &Path) {
    let connection = rusqlite::Connection::open(database).expect("open audit database");
    connection
        .execute_batch(
            "CREATE TRIGGER injected_tool_audit_failure
             BEFORE INSERT ON audit_events
             WHEN NEW.command = 'tool' AND NEW.tool_name = 'orbit.task.add'
             BEGIN
                 SELECT RAISE(ABORT, 'injected audit write failure');
             END;",
        )
        .expect("install audit failure trigger");
}

pub(super) fn clear_audit_failure(database: &Path) {
    let connection = rusqlite::Connection::open(database).expect("open audit database");
    connection
        .execute_batch("DROP TRIGGER IF EXISTS injected_tool_audit_failure;")
        .expect("drop audit failure trigger");
}

crate::scenario_table!(
    mutable_scenarios,
    committed_task_add_stays_success_when_its_audit_insert_fails,
    audit_insert_held_out_by_a_sqlite_writer_lock_is_retried,
    mutating_call_is_refused_when_its_audit_record_cannot_be_reserved,
    read_only_call_makes_no_reservation,
    doctor_counts_only_reservations_of_calls_that_may_change_something,
    completed_call_leaves_one_row_and_no_reservation,
    concurrent_resolution_marks_once_and_writes_no_row,
    audit_writes_that_change_no_row_are_refused,
);
