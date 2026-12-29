//! Graceful and forced drain cancel.

use orbit_core::app::run::JobRunCancelOutcome;
use orbit_core::test_support::{deliver_recorded_pull_settlements, pending_pull_settlements};
use orbit_engine::HostEnvironment;

use super::*;

/// A dead owner cannot authorize releasing the ownership of a live provider,
/// or of the live child of a shell or script step.
/// Corrupting one audit row deterministically fails the actual store read while
/// leaving cancellation audit writes available; no timing race is needed.
#[cfg(unix)]
#[test]
fn cancellation_retains_claim_and_reservation_until_provider_teardown_is_confirmed() {
    if !isolated(
        module_path!(),
        "cancellation_retains_claim_and_reservation_until_provider_teardown_is_confirmed",
    ) {
        return;
    }
    use orbit_common::process::identity::{ProcessLiveness, probe_process_liveness};
    use orbit_store::contract::V2AuditEventInsertParams;

    const PROVIDER: &str = "cli_invocation_process";
    let cases = vec![
        (PROVIDER, None, false),
        (PROVIDER, Some("legacy-unversioned"), false),
        (PROVIDER, None, true),
        ("step_process_started", None, false),
    ];
    #[cfg(target_os = "linux")]
    let cases = {
        let mut cases = cases;
        cases.push((
            PROVIDER,
            Some("ps-lstart-utc-v2:pidns=foreign:provider-start"),
            false,
        ));
        cases
    };

    for (kind, identity, audit_fault) in cases {
        let pair = Pair::new(1);
        let drain = pair.run_drain();
        let mut owner = std::process::Command::new("true").spawn().unwrap();
        let owner_pid = owner.id();
        assert!(owner.wait().unwrap().success());
        assert_eq!(
            probe_process_liveness(owner_pid, None),
            ProcessLiveness::Exited
        );
        let leaf = pair.launched_leaf(&drain, 1, owner_pid);
        let task = pair.claimed_task(&leaf);
        let mut provider = ProviderFixture::spawn();
        let unrelated = ProviderFixture::spawn();
        let pid = provider.0.id();
        let event_id = "cancel-provider";
        let payload = json!({
            "schemaVersion": 1,
            "event_type": "fixture",
            "agent_identity": "fixture",
            "event_id": event_id,
            "ts": Utc::now().to_rfc3339(),
            "run_id": leaf,
            "parent_event_id": "provider-invocation",
            "step_id": "agent_implement",
            "provider": "codex",
            "body_kind": kind,
            "pid": pid,
            "pid_start_time": identity,
        });
        pair.follower
            .stored()
            .insert_v2_audit_event(&V2AuditEventInsertParams {
                workspace_id: pair.follower.base().workspace_id().unwrap(),
                event_id: event_id.into(),
                source: "v2_envelope".into(),
                schema_version: 1,
                event_type: "activity.progress".into(),
                ts: Utc::now(),
                run_id: leaf.clone(),
                agent_identity: "fixture".into(),
                parent_event_id: Some("provider-invocation".into()),
                workspace_path: None,
                payload_json: payload.to_string(),
            })
            .unwrap();
        let database = orbit_config::resolved_audit_db_path(
            &orbit_common::Env::capture(),
            &orbit_config::ConfigRoots::new(
                pair.follower.base().global_root(),
                pair.follower_repo.join(".orbit"),
            ),
        )
        .unwrap();
        let connection = rusqlite::Connection::open(database).unwrap();
        if audit_fault {
            assert_eq!(connection.execute(
                "UPDATE v2_audit_events SET schema_version = 'unreadable' WHERE event_id = ?1 AND run_id = ?2",
                rusqlite::params![event_id, leaf],
            ).unwrap(), 1);
            assert!(matches!(
                pair.follower.stored().collect_run_provider_processes(&leaf),
                Err(OrbitError::Store(_))
            ));
        } else if kind == PROVIDER {
            let processes = pair
                .follower
                .stored()
                .collect_run_provider_processes(&leaf)
                .unwrap();
            assert_eq!(processes.len(), 1);
            assert!(!processes[0].finished);
            assert_ne!(processes[0].liveness, ProcessLiveness::Exited);
        }
        let claim_before = pair.owner_claim_for_leaf(&leaf);
        let locks_before = orbit_core::adapter::tool_execution::run_tool(
            &pair.wire.owner,
            "orbit.task.locks",
            json!({}),
        )
        .unwrap();
        assert!(
            locks_before["by_reservation"]
                .as_array()
                .unwrap()
                .iter()
                .any(|reservation| reservation["reservation_id"]
                    == claim_before["claim"]["reservation_id"]),
            "fixture owns an active reservation: {locks_before}"
        );

        let error = orbit_core::app::run::cancel_job_run_with_reason(
            &pair.follower,
            &leaf,
            "operator",
            "fixture",
            Some("stop provider"),
        )
        .expect_err("unconfirmed provider teardown must fail cancellation");
        let OrbitError::RunProviderTeardownUnconfirmed {
            pid: failed_pid,
            reason,
        } = error
        else {
            panic!("unexpected cancellation failure: {error}");
        };
        assert_eq!(failed_pid, (!audit_fault).then_some(pid));
        assert!(!reason.is_empty());
        assert_eq!(pair.run_state(&leaf), JobRunState::Running);
        assert_eq!(pair.owner_status(&task), "in-progress");
        let claim_after = pair.owner_claim_for_leaf(&leaf);
        for field in ["claim", "bound_run", "settlement", "last_event"] {
            assert_eq!(
                claim_after[field], claim_before[field],
                "claim must remain owned: {field}"
            );
        }
        assert_eq!(
            orbit_core::adapter::tool_execution::run_tool(
                &pair.wire.owner,
                "orbit.task.locks",
                json!({})
            )
            .unwrap(),
            locks_before,
            "reservation must remain active"
        );
        assert_eq!(pair.admission(&leaf).settlement, None);
        assert!(pair.wire.calls("orbit.drain.claim.settle").is_empty());
        assert_eq!(probe_process_liveness(pid, None), ProcessLiveness::Alive);
        assert_eq!(
            probe_process_liveness(unrelated.0.id(), None),
            ProcessLiveness::Alive
        );

        // Reap the provider and restore trustworthy audit evidence. Cancellation
        // may now finish, but the unrelated process must still be untouched.
        provider.0.kill().unwrap();
        provider.0.wait().unwrap();
        let mut restored = payload;
        restored["pid_start_time"] = Value::Null;
        assert_eq!(connection.execute(
            "UPDATE v2_audit_events SET schema_version = 1, payload_json = ?1 WHERE event_id = ?2 AND run_id = ?3",
            rusqlite::params![restored.to_string(), event_id, leaf],
        ).unwrap(), 1);
        let cancelled = orbit_core::app::run::cancel_job_run(&pair.follower, &leaf).unwrap();
        assert_eq!(cancelled.outcome, JobRunCancelOutcome::Cancelled);
        assert_eq!(cancelled.signal_outcome.as_deref(), Some("already_exited"));
        assert_eq!(pair.run_state(&leaf), JobRunState::Cancelled);
        assert_eq!(pair.admission(&leaf).phase, LocalPullPhase::Settled);
        assert!(!pair.wire.calls("orbit.drain.claim.settle").is_empty());
        let locks_after = orbit_core::adapter::tool_execution::run_tool(
            &pair.wire.owner,
            "orbit.task.locks",
            json!({}),
        )
        .unwrap();
        assert!(
            locks_after["by_reservation"]
                .as_array()
                .unwrap()
                .iter()
                .all(|reservation| reservation["reservation_id"]
                    != claim_before["claim"]["reservation_id"]),
            "confirmed teardown releases the reservation: {locks_after}"
        );
        assert_eq!(
            probe_process_liveness(unrelated.0.id(), None),
            ProcessLiveness::Alive
        );
    }
}

/// Fixture children are always killed and reaped, including assertion unwinds.
#[cfg(unix)]
struct ProviderFixture(std::process::Child);

#[cfg(unix)]
impl ProviderFixture {
    fn spawn() -> Self {
        use std::os::unix::process::CommandExt;
        Self(
            std::process::Command::new("sleep")
                .arg("600")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .process_group(0)
                .spawn()
                .unwrap(),
        )
    }
}

#[cfg(unix)]
impl Drop for ProviderFixture {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

/// An agent process group whose leader exited before the cancel cannot be
/// proven to belong to the run: it gets no signal, cancellation fails, and
/// the run retains its owner claim and task reservation until the group ends.
#[cfg(unix)]
#[test]
fn headless_agent_group_fails_cancel_and_retains_claim_and_reservation() {
    if !isolated(
        module_path!(),
        "headless_agent_group_fails_cancel_and_retains_claim_and_reservation",
    ) {
        return;
    }
    use orbit_common::process::identity::{
        ProbeOutcome, ProcessLiveness, probe_process_liveness, probe_process_start_identity,
    };
    use orbit_common::test_env::create_fixture_fifo;
    use orbit_store::contract::V2AuditEventInsertParams;
    use std::fs::OpenOptions;
    use std::io::{ErrorKind, Read as _};
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::process::CommandExt as _;
    use std::time::{Duration, Instant};

    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let mut owner = std::process::Command::new("true").spawn().unwrap();
    let owner_pid = owner.id();
    assert!(owner.wait().unwrap().success());
    assert_eq!(
        probe_process_liveness(owner_pid, None),
        ProcessLiveness::Exited
    );
    let leaf = pair.launched_leaf(&drain, 1, owner_pid);
    let task = pair.claimed_task(&leaf);

    let marks_dir = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let alive_path = marks_dir.path().join("alive");
    let hold_path = marks_dir.path().join("hold");
    create_fixture_fifo(&alive_path).unwrap();
    create_fixture_fifo(&hold_path).unwrap();
    let alive = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&alive_path)
        .unwrap();
    let hold = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&hold_path)
        .unwrap();
    let group_running = || match (&alive).read(&mut [0; 16]) {
        Ok(bytes) => bytes > 0,
        Err(error) => {
            assert_eq!(error.kind(), ErrorKind::WouldBlock, "{error}");
            true
        }
    };

    // Spawn an agent leader in its own process group whose child stays alive
    // in that group while holding `alive` open and blocking on `hold`.
    let mut agent = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            &format!(
                "exec 3>\"{alive}\"\n(trap '' TERM; echo up >&3; exec /bin/cat \"{hold}\")",
                alive = alive_path.display(),
                hold = hold_path.display(),
            ),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let agent_pid = agent.id();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !(&alive).read(&mut [0; 16]).is_ok_and(|bytes| bytes > 0) {
        assert!(Instant::now() < deadline, "agent child never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let ProbeOutcome::Token(agent_token) = probe_process_start_identity(agent_pid) else {
        panic!("agent start identity must be readable");
    };

    let event_id = "cancel-headless-agent";
    let payload = json!({
        "schemaVersion": 1,
        "event_type": "fixture",
        "agent_identity": "fixture",
        "event_id": event_id,
        "ts": Utc::now().to_rfc3339(),
        "run_id": leaf,
        "parent_event_id": "provider-invocation",
        "step_id": "agent_implement",
        "provider": "codex",
        "body_kind": "cli_invocation_process",
        "pid": agent_pid,
        "pid_start_time": agent_token,
    });
    pair.follower
        .stored()
        .insert_v2_audit_event(&V2AuditEventInsertParams {
            workspace_id: pair.follower.base().workspace_id().unwrap(),
            event_id: event_id.into(),
            source: "v2_envelope".into(),
            schema_version: 1,
            event_type: "activity.progress".into(),
            ts: Utc::now(),
            run_id: leaf.clone(),
            agent_identity: "fixture".into(),
            parent_event_id: Some("provider-invocation".into()),
            workspace_path: None,
            payload_json: payload.to_string(),
        })
        .unwrap();

    // End and reap the agent leader before the cancel; its child stays alive
    // in the process group the leader led.
    agent.kill().unwrap();
    agent.wait().unwrap();
    assert_eq!(
        probe_process_liveness(agent_pid, Some(&agent_token)),
        ProcessLiveness::Exited
    );
    assert!(group_running(), "agent child must still hold the group");

    let claim_before = pair.owner_claim_for_leaf(&leaf);
    let locks_before = orbit_core::adapter::tool_execution::run_tool(
        &pair.wire.owner,
        "orbit.task.locks",
        json!({}),
    )
    .unwrap();
    assert!(
        locks_before["by_reservation"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reservation| reservation["reservation_id"]
                == claim_before["claim"]["reservation_id"]),
        "fixture owns an active reservation: {locks_before}"
    );

    let error = orbit_core::app::run::cancel_job_run_with_reason(
        &pair.follower,
        &leaf,
        "operator",
        "fixture",
        Some("stop headless agent"),
    )
    .expect_err("a headless agent group must fail cancellation");
    assert!(
        matches!(
            error,
            OrbitError::RunCancellationIncomplete {
                pid,
                pgid: Some(pgid),
                term_sent: false,
                kill_sent: false,
                leader_alive: false,
                group_alive: true,
            } if pid == agent_pid && pgid == agent_pid as libc::pid_t
        ),
        "unexpected cancellation failure: {error}"
    );
    assert!(
        group_running(),
        "a headless group must receive no signal during a refused cancel"
    );
    assert_eq!(pair.run_state(&leaf), JobRunState::Running);
    assert_eq!(pair.owner_status(&task), "in-progress");
    let claim_after = pair.owner_claim_for_leaf(&leaf);
    for field in ["claim", "bound_run", "settlement", "last_event"] {
        assert_eq!(
            claim_after[field], claim_before[field],
            "claim must remain owned: {field}"
        );
    }
    assert_eq!(
        orbit_core::adapter::tool_execution::run_tool(
            &pair.wire.owner,
            "orbit.task.locks",
            json!({})
        )
        .unwrap(),
        locks_before,
        "reservation must remain active"
    );
    assert_eq!(pair.admission(&leaf).settlement, None);
    assert!(pair.wire.calls("orbit.drain.claim.settle").is_empty());

    // Once the surviving program ends, cancellation finishes cleanly and
    // releases both the claim and the reservation.
    drop(hold);
    let deadline = Instant::now() + Duration::from_secs(15);
    while group_running() {
        assert!(Instant::now() < deadline, "agent child never exited");
        std::thread::sleep(Duration::from_millis(20));
    }
    let cancelled = orbit_core::app::run::cancel_job_run(&pair.follower, &leaf).unwrap();
    assert_eq!(cancelled.outcome, JobRunCancelOutcome::Cancelled);
    assert_eq!(cancelled.provider_processes_stopped, 0);
    assert_eq!(pair.run_state(&leaf), JobRunState::Cancelled);
    assert_eq!(pair.admission(&leaf).phase, LocalPullPhase::Settled);
    assert!(!pair.wire.calls("orbit.drain.claim.settle").is_empty());
    let locks_after = orbit_core::adapter::tool_execution::run_tool(
        &pair.wire.owner,
        "orbit.task.locks",
        json!({}),
    )
    .unwrap();
    assert!(
        locks_after["by_reservation"]
            .as_array()
            .unwrap()
            .iter()
            .all(|reservation| reservation["reservation_id"]
                != claim_before["claim"]["reservation_id"]),
        "confirmed teardown releases the reservation: {locks_after}"
    );
}

/// A foreground run owner inherits its caller's group. Cancelling that run
/// must leave other members alive, including when the canceller shares it.
#[cfg(unix)]
#[test]
fn cancelling_a_shared_group_owner_stops_only_the_owner() {
    if !isolated(
        module_path!(),
        "cancelling_a_shared_group_owner_stops_only_the_owner",
    ) {
        return;
    }
    let pair = Pair::new(0);
    for (shares_canceller_group, force_kill) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        let sibling = if shares_canceller_group {
            // SAFETY: getpgrp takes no arguments, has no preconditions and cannot fail.
            Worker::spawn_in_group(unsafe { libc::getpgrp() })
        } else {
            Worker::spawn()
        };
        // SAFETY: getpgid reads no memory; `sibling` is this test's live, unreaped child.
        let pgid = unsafe { libc::getpgid(sibling.pid as libc::pid_t) };
        assert!(pgid > 1);
        let owner = if force_kill {
            term_ignoring_owner(pgid)
        } else {
            Worker::spawn_in_group(pgid)
        };
        // SAFETY: getpgid reads no memory; `owner` is this test's live, unreaped child.
        assert_eq!(unsafe { libc::getpgid(owner.pid as libc::pid_t) }, pgid);
        assert_ne!(owner.pid, pgid as u32, "the owner must not lead the group");
        if force_kill {
            // A stopped owner that ignores TERM can only be ended by KILL.
            // Observe the stop before cancelling; the reaper waits only for exit.
            assert_eq!(
                // SAFETY: `owner` is this test's unreaped child, so the pid names only it.
                unsafe { libc::kill(owner.pid as libc::pid_t, libc::SIGSTOP) },
                0
            );
            let mut status = 0;
            assert_eq!(
                // SAFETY: `status` is a live local and `owner` is this test's unreaped child.
                unsafe { libc::waitpid(owner.pid as libc::pid_t, &mut status, libc::WUNTRACED) },
                owner.pid as libc::pid_t
            );
            assert!(libc::WIFSTOPPED(status));
        }
        let run = pair.run_drain_with_worker(owner.pid);

        let cancel = orbit_core::app::run::cancel_job_run_with_options(
            &pair.follower,
            &run,
            "operator",
            "cli",
            None,
            true,
        )
        .expect("a shared-group owner can be stopped independently");

        assert_eq!(cancel.outcome, JobRunCancelOutcome::Cancelled);
        assert_eq!(
            cancel.signal_outcome.as_deref(),
            Some(if force_kill {
                "killed_owner"
            } else {
                "terminated_owner"
            })
        );
        assert_eq!(pair.run_state(&run), JobRunState::Cancelled);
        assert!(owner.stopped(), "cancellation must stop and reap the owner");
        assert!(
            orbit_common::process::identity::process_is_alive(sibling.pid),
            "cancellation must never signal a sibling sharing the owner's group"
        );
    }
}

/// An owner that ignores TERM, so a stop must escalate to KILL on every
/// platform. The disposition is installed before exec and survives it, and
/// `spawn` returns only once exec has completed, so no stop can race setup.
#[cfg(unix)]
fn term_ignoring_owner(pgid: libc::pid_t) -> Worker {
    use std::os::unix::process::CommandExt;

    let mut command = std::process::Command::new("sleep");
    command.arg("600").process_group(pgid);
    // Safety: the closure runs in the forked child before exec and calls only
    // the async-signal-safe `signal`.
    unsafe {
        command.pre_exec(|| {
            if libc::signal(libc::SIGTERM, libc::SIG_IGN) == libc::SIG_ERR {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Worker::spawn_command(command)
}

/// Held actual waits prove that normal, error and unwind cleanup cannot
/// release fixture resources before the child has been reaped and joined.
fn worker_cleanup_retains_completion_and_joins_the_reaper() {
    use std::sync::mpsc;

    struct Resources {
        pid: u32,
        completion: Arc<std::sync::OnceLock<std::io::Result<std::process::ExitStatus>>>,
    }
    impl Drop for Resources {
        fn drop(&mut self) {
            assert!(
                self.completion.get().is_some_and(Result::is_ok),
                "fixture resources require successful owned-child reaping"
            );
            assert_worker_absent(self.pid);
        }
    }
    // Rust drops fields in declaration order: the worker must complete before
    // its fixture resources go away, including while unwinding an assertion.
    struct Fixture {
        _worker: Worker,
        _resources: Resources,
    }

    for path in ["normal", "error", "unwind"] {
        let (entered, on_entered) = mpsc::channel();
        let (release, on_release) = mpsc::channel();
        let mut command = std::process::Command::new("sleep");
        command.arg("600");
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let worker = Worker::spawn_command_with_reap_hook(command, move || {
            let _ = entered.send(());
            // Disconnect also releases the hold if the control itself unwinds.
            let _ = on_release.recv_timeout(WORKER_WAIT_BUDGET);
        });
        assert!(worker.running());
        let pid = worker.pid;
        let completion = Arc::clone(&worker.completion);
        let fixture = Fixture {
            _worker: worker,
            _resources: Resources {
                pid,
                completion: Arc::clone(&completion),
            },
        };
        let (returned, on_returned) = mpsc::channel();
        let cleanup = std::thread::spawn(move || {
            // The fixture is moved into the closure and fully dropped there;
            // no state protected by the JoinHandle is reused after an unwind.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || -> Result<(), &'static str> {
                    let _fixture = fixture;
                    match path {
                        "error" => Err("controlled fixture error"),
                        "unwind" => panic!("controlled fixture unwind"),
                        _ => Ok(()),
                    }
                },
            ));
            returned.send(result).unwrap();
        });
        on_entered.recv_timeout(WORKER_WAIT_BUDGET).unwrap();
        assert!(completion.get().is_none(), "actual child wait is held");
        assert!(matches!(
            on_returned.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        release.send(()).unwrap();
        let result = on_returned.recv_timeout(WORKER_WAIT_BUDGET).unwrap();
        match path {
            "error" => assert_eq!(result.unwrap(), Err("controlled fixture error")),
            "unwind" => assert!(result.is_err()),
            _ => assert_eq!(result.unwrap(), Ok(())),
        }
        cleanup.join().unwrap();
        assert_worker_absent(pid);
    }

    let cleanup_signals = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = Arc::clone(&cleanup_signals);
    let worker =
        Worker::spawn_command_with_reap_hook(std::process::Command::new("true"), move || {
            observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
    for _ in 0..3 {
        assert!(
            worker.stopped(),
            "successful terminal result remains available"
        );
        assert!(
            !worker.running(),
            "terminal completion cannot become running"
        );
    }
    let pid = worker.pid;
    assert_worker_absent(pid);
    drop(worker);
    assert_eq!(
        cleanup_signals.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "already-reaped cleanup must not enter the signalling path"
    );
    assert_worker_absent(pid);
}

fn assert_worker_absent(pid: u32) {
    #[cfg(unix)]
    assert_eq!(
        orbit_common::process::identity::probe_process_liveness(pid, None),
        orbit_common::process::identity::ProcessLiveness::Exited,
        "owned child must be absent, not merely awaiting reap"
    );
    #[cfg(not(unix))]
    let _ = pid;
    #[cfg(target_os = "linux")]
    assert!(
        !Path::new("/proc").join(pid.to_string()).exists(),
        "reaped child has no proc entry"
    );
}

/// [ORB-13892] Cancelling a running pull drain is graceful. The request
/// returns at once naming the leaf it waits for; the drain's next pass stops
/// requesting and returns the claim it never launched to the owner's backlog
/// with a comment naming the drain, while the launched leaf keeps running.
/// Once that leaf hands off, the next pass delivers it and the drain ends
/// `cancelled`.
fn a_graceful_drain_cancel_releases_unlaunched_claims_and_waits_for_running_leaves() {
    let pair = Pair::new(3);
    let drain = pair.run_drain();
    let running = pair.running_leaf(&drain, 2);
    let queued = pair.queued_leaf(&drain, 2);
    let (running_task, queued_task) = (pair.claimed_task(&running), pair.claimed_task(&queued));

    let cancel = orbit_core::app::run::cancel_job_run_with_options(
        &pair.follower,
        &drain,
        "operator",
        "cli",
        Some("host maintenance"),
        false,
    )
    .expect("cancel");
    assert_eq!(cancel.outcome, JobRunCancelOutcome::Cancelling);
    let waiting: Vec<_> = cancel
        .waiting_leaves
        .iter()
        .map(|leaf| leaf.leaf_run_id.as_str())
        .collect();
    assert_eq!(waiting, vec![running.as_str()]);
    assert_eq!(pair.run_state(&drain), JobRunState::Running);

    let waits = pair.pass_with(&drain, 2);
    assert_eq!(waits["cancelling"], true, "{waits}");
    assert_eq!(waits["done"], false, "{waits}");
    assert!(waits["error"].is_null(), "{waits}");
    assert_eq!(
        waits["waiting_leaves"][0]["leaf_run_id"],
        running.as_str(),
        "{waits}"
    );
    assert_eq!(
        pair.wire.calls("orbit.task.pull").len(),
        2,
        "no new request"
    );
    assert_eq!(
        pair.owner_status(&queued_task),
        "backlog",
        "the unlaunched claim is released"
    );
    let released = pair.owner_task(&queued_task);
    assert!(comments_of(&released).contains(&drain), "{released:#}");
    assert!(
        comments_of(&released).contains("host maintenance"),
        "{released:#}"
    );
    assert_eq!(pair.run_state(&queued), JobRunState::Cancelled);
    assert_eq!(
        pair.run_state(&running),
        JobRunState::Running,
        "the launched leaf keeps going"
    );
    assert_eq!(pair.owner_status(&running_task), "in-progress");
    assert_eq!(pair.run_state(&drain), JobRunState::Running);

    pair.leaf_hands_off(&running);
    let done = pair.pass_with(&drain, 2);
    assert_eq!(done["done"], true, "{done}");
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert!(
        settles
            .iter()
            .any(|settle| settle["run_id"] == running.as_str()
                && settle["settlement"].get("AcceptHandoff").is_some()),
        "the leaf's own success is delivered: {settles:?}"
    );
    assert_eq!(pair.run_state(&drain), JobRunState::Cancelled);
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        0
    );
    let state = orbit_core::app::run::read_run_state(pair.follower.stored(), &drain)
        .unwrap()
        .expect("state");
    assert!(
        state.drain_cancelling(),
        "the cancel request stays on record"
    );
}

/// A drain owner that cannot be confirmed stopped must keep every carried
/// claim and leave both the drain and its leaves unfinalized.
fn a_forced_drain_cancel_refuses_an_unconfirmed_drain_owner() {
    let pair = Pair::new(2);
    let drain = pair.run_drain();
    let (running, worker) = pair.running_leaf_with_worker(&drain, 2);
    let queued = pair.queued_leaf(&drain, 2);
    let claims_before = crate::claim_read::without_age(pair.owner_claims());
    let state_before =
        orbit_core::app::run::read_run_state(pair.follower.stored(), &drain).unwrap();

    let error = orbit_core::app::run::cancel_job_run_with_options(
        &pair.follower,
        &drain,
        "operator",
        "cli",
        None,
        true,
    )
    .expect_err("an unconfirmed drain stop cannot release claims");
    assert!(matches!(error, OrbitError::Execution(_)), "{error}");
    let diagnostic = error.to_string();
    assert!(diagnostic.contains(&drain), "{diagnostic}");
    assert!(diagnostic.contains("stopped"), "{diagnostic}");
    assert!(diagnostic.contains("self_not_signalled"), "{diagnostic}");
    assert_eq!(pair.run_state(&drain), JobRunState::Running);
    assert_eq!(
        orbit_core::app::run::read_run_state(pair.follower.stored(), &drain).unwrap(),
        state_before
    );
    assert!(worker.os_alive(), "the leaf is never signalled");
    assert_eq!(pair.run_state(&running), JobRunState::Running);
    assert_eq!(pair.run_state(&queued), JobRunState::Pending);
    for leaf in [&running, &queued] {
        assert_eq!(pair.admission(leaf).settlement, None);
        assert_eq!(pair.owner_status(&pair.claimed_task(leaf)), "in-progress");
    }
    assert_eq!(
        crate::claim_read::without_age(pair.owner_claims()),
        claims_before
    );
    assert!(pair.wire.calls("orbit.drain.claim.settle").is_empty());
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        0
    );
}

/// An owner that already exited still permits forced leaf cancellation and
/// delivery of both launched and unlaunched claim releases.
fn a_forced_drain_cancel_accepts_an_already_exited_drain_owner() {
    let pair = Pair::new(2);
    let drain_worker = Worker::spawn();
    let drain = pair.run_drain_with_worker(drain_worker.pid);
    let (running, worker) = pair.running_leaf_with_worker(&drain, 2);
    let queued = pair.queued_leaf(&drain, 2);
    assert!(
        std::process::Command::new("kill")
            .args(["-9", &drain_worker.pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        drain_worker.stopped(),
        "the owner has exited and been reaped"
    );

    let cancel = orbit_core::app::run::cancel_job_run_with_options(
        &pair.follower,
        &drain,
        "operator",
        "cli",
        None,
        true,
    )
    .expect("an already-exited owner permits forced cancellation");
    assert_eq!(cancel.signal_outcome.as_deref(), Some("already_exited"));
    assert_eq!(cancel.outcome, JobRunCancelOutcome::Cancelled);
    assert_eq!(cancel.forced_runs, vec![running.clone()]);
    assert!(cancel.unstopped_leaves.is_empty(), "{cancel:?}");
    assert!(worker.stopped());
    assert_eq!(pair.run_state(&drain), JobRunState::Cancelled);
    for leaf in [&running, &queued] {
        assert_eq!(pair.run_state(leaf), JobRunState::Cancelled);
        assert_eq!(pair.owner_status(&pair.claimed_task(leaf)), "backlog");
        assert_eq!(pair.admission(leaf).phase, LocalPullPhase::Settled);
    }
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 2, "{settles:?}");
    assert!(
        settles
            .iter()
            .all(|settle| settle["settlement"].get("Release").is_some())
    );
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        0
    );
}

/// [ORB-13892] `force` stops a running leaf instead of waiting for it: its
/// claim is released before the leaf is cancelled, and both the running and
/// the unlaunched claim go back to the owner's backlog with a comment naming
/// the drain and the reason.
fn a_forced_drain_cancel_stops_running_leaves_and_returns_their_tasks_to_backlog() {
    let pair = Pair::new(2);
    let drain_worker = Worker::spawn();
    let drain = pair.run_drain_with_worker(drain_worker.pid);
    let (running, worker) = pair.running_leaf_with_worker(&drain, 2);
    let queued = pair.queued_leaf(&drain, 2);

    let cancel = orbit_core::app::run::cancel_job_run_with_options(
        &pair.follower,
        &drain,
        "operator",
        "cli",
        Some("host maintenance"),
        true,
    )
    .expect("forced cancel");
    assert_eq!(cancel.outcome, JobRunCancelOutcome::Cancelled);
    assert!(
        drain_worker.stopped(),
        "the drain worker stops before release"
    );
    assert!(
        matches!(
            cancel.signal_outcome.as_deref(),
            Some(
                "terminated_process_group"
                    | "killed_process_group"
                    | "terminated_owner"
                    | "killed_owner"
            )
        ),
        "{cancel:?}"
    );
    assert_eq!(cancel.forced_runs, vec![running.clone()]);
    assert!(cancel.unstopped_leaves.is_empty(), "{cancel:?}");
    assert!(worker.stopped(), "the leaf's worker is stopped");
    assert_eq!(pair.run_state(&drain), JobRunState::Cancelled);
    for leaf in [&running, &queued] {
        assert_eq!(pair.run_state(leaf), JobRunState::Cancelled, "{leaf}");
        let task = pair.claimed_task(leaf);
        let owner = pair.owner_task(&task);
        assert_eq!(owner["status"], "backlog", "{owner:#}");
        assert!(comments_of(&owner).contains(&drain), "{owner:#}");
        assert!(
            comments_of(&owner).contains("host maintenance"),
            "{owner:#}"
        );
    }
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert!(
        settles
            .iter()
            .all(|settle| settle["settlement"].get("Release").is_some()),
        "nothing is failed: {settles:?}"
    );
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        0
    );
}

/// [ORB-13892] `force` stops only what the cancelled drain carries: a leaf
/// another live drain for the same owner admitted keeps running, and its
/// task stays claimed.
fn a_forced_drain_cancel_leaves_another_live_drains_leaves_alone() {
    let pair = Pair::new(2);
    let drain_worker = Worker::spawn();
    let cancelled = pair.run_owner_drain(drain_worker.pid);
    let other = pair.run_owner_drain(std::process::id());
    let (mine, my_worker) = pair.running_leaf_with_worker(&cancelled, 2);
    let (theirs, their_worker) = pair.running_leaf_with_worker(&other, 2);

    let cancel = orbit_core::app::run::cancel_job_run_with_options(
        &pair.follower,
        &cancelled,
        "operator",
        "cli",
        None,
        true,
    )
    .expect("forced cancel");
    assert_eq!(cancel.forced_runs, vec![mine.clone()]);
    assert!(my_worker.stopped());
    assert_eq!(pair.owner_status(&pair.claimed_task(&mine)), "backlog");

    assert!(
        their_worker.os_alive(),
        "another drain's leaf is not signalled"
    );
    assert_eq!(pair.run_state(&theirs), JobRunState::Running);
    assert_eq!(pair.run_state(&other), JobRunState::Running);
    assert_eq!(
        pair.owner_status(&pair.claimed_task(&theirs)),
        "in-progress"
    );
    assert_eq!(pair.admission(&theirs).settlement, None);
}

/// [ORB-13892] A leaf `force` cannot stop and see gone keeps its claim: no
/// release is recorded or sent, the cancel reports it as unstopped, and the
/// leaf's own outcome still reaches the owner when it ends.
fn a_forced_drain_cancel_keeps_the_claim_of_a_leaf_it_cannot_confirm_stopped() {
    let pair = Pair::new(1);
    let drain_worker = Worker::spawn();
    let drain = pair.run_drain_with_worker(drain_worker.pid);
    // Its worker is this process, which a cancel never signals.
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);

    let cancel = orbit_core::app::run::cancel_job_run_with_options(
        &pair.follower,
        &drain,
        "operator",
        "cli",
        None,
        true,
    )
    .expect("forced cancel");
    assert!(cancel.forced_runs.is_empty(), "{cancel:?}");
    assert_eq!(cancel.unstopped_leaves.len(), 1, "{cancel:?}");
    assert_eq!(cancel.unstopped_leaves[0].leaf_run_id, leaf);
    assert!(
        cancel.unstopped_leaves[0].reason.contains("claim stays"),
        "{cancel:?}"
    );
    assert_eq!(pair.run_state(&drain), JobRunState::Cancelled);
    assert_eq!(pair.run_state(&leaf), JobRunState::Running);
    assert_eq!(
        pair.admission(&leaf).settlement,
        None,
        "nothing was released"
    );
    assert_eq!(pair.owner_status(&task), "in-progress");
    assert!(pair.wire.calls("orbit.drain.claim.settle").is_empty());

    pair.leaf_hands_off(&leaf);
    deliver_recorded_pull_settlements(&pair.follower);
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 1, "{settles:?}");
    assert!(
        settles[0]["settlement"].get("AcceptHandoff").is_some(),
        "{settles:?}"
    );
}

/// [ORB-13892] The existing MCP stop control takes `force`: it stops
/// admissions, cancels the drain, stops its running leaf and returns the
/// leaf's task to the owner's backlog.
fn the_mcp_stop_control_with_force_stops_claimed_leaves() {
    let pair = Pair::new(1);
    let drain_worker = Worker::spawn();
    let drain = pair.run_drain_with_worker(drain_worker.pid);
    let (leaf, worker) = pair.running_leaf_with_worker(&drain, 1);
    let task = pair.claimed_task(&leaf);

    let stopped = orbit_core::test_support::EngineHost::new(&pair.follower)
        .run_tool_with_context(
            "orbit.workflow.auto",
            json!({
                "workspace": pair.follower.base().workspace_id().unwrap(),
                "action": "stop",
                "force": true,
            }),
            ToolContext {
                session_context: ToolSessionContext {
                    transport: Some(McpTransport::Local),
                    effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                    ..ToolSessionContext::default()
                },
                ..ToolContext::default()
            },
        )
        .expect("forced stop");
    assert_eq!(stopped["outcome"], "force_cancelled", "{stopped:#}");
    assert_eq!(stopped["coordinators"][0]["run_id"], drain.as_str());
    assert_eq!(
        stopped["coordinators"][0]["forced_runs"],
        json!([leaf]),
        "{stopped:#}"
    );
    assert!(worker.stopped());
    assert_eq!(pair.run_state(&drain), JobRunState::Cancelled);
    assert_eq!(pair.run_state(&leaf), JobRunState::Cancelled);
    assert_eq!(pair.owner_status(&task), "backlog");
}

/// A failed detached child does not hide the parent or prevent a later child
/// from stopping. Both an unconfirmed worker and a missing run stay visible.
fn a_forced_local_drain_cancel_reports_mixed_child_outcomes() {
    let pair = Pair::new(0);
    let jobs = &pair.follower_jobs;
    let drain = jobs
        .insert_job_run("workspace_auto_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    let failed = jobs
        .insert_job_run("task_auto_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    jobs.mark_job_run_running(&failed.run_id, Utc::now(), std::process::id())
        .unwrap();
    let worker = Worker::spawn();
    let stopped = jobs
        .insert_job_run("task_auto_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    jobs.mark_job_run_running(&stopped.run_id, Utc::now(), worker.pid)
        .unwrap();
    let terminal = jobs
        .insert_job_run("task_auto_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    orbit_core::app::run::cancel_job_run(&pair.follower, &terminal.run_id).unwrap();
    let missing = "jrun-missing-child";
    let mut state = PipelineState::new(drain.run_id.clone(), drain.job_id, json!({}));
    for child in [
        failed.run_id.as_str(),
        missing,
        &stopped.run_id,
        &terminal.run_id,
    ] {
        state.record_child_dispatch(orbit_types::workflow::ChildDispatch::submitted(
            child.into(),
            "task_auto_pipeline".into(),
            "dispatch".into(),
            false,
            false,
            Utc::now(),
        ));
    }
    orbit_core::app::run::write_run_state(pair.follower.stored(), &drain.run_id, &state).unwrap();
    let cancel = orbit_core::app::run::cancel_job_run_with_options(
        &pair.follower,
        &drain.run_id,
        "operator",
        "cli",
        None,
        true,
    )
    .unwrap();
    assert_eq!(cancel.outcome, JobRunCancelOutcome::Cancelled);
    assert_eq!(cancel.final_state, "cancelled");
    assert_eq!(cancel.forced_runs, vec![stopped.run_id.clone()]);
    assert!(worker.stopped());
    assert_eq!(pair.run_state(&drain.run_id), JobRunState::Cancelled);
    assert_eq!(pair.run_state(&stopped.run_id), JobRunState::Cancelled);
    assert_eq!(pair.run_state(&failed.run_id), JobRunState::Running);
    assert_eq!(cancel.unstopped_children.len(), 2, "{cancel:?}");
    assert_eq!(cancel.unstopped_children[0].child_run_id, failed.run_id);
    assert!(
        cancel.unstopped_children[0]
            .reason
            .contains("could not confirm"),
        "{cancel:?}"
    );
    assert_eq!(cancel.unstopped_children[1].child_run_id, missing);
    assert!(!cancel.unstopped_children[1].reason.is_empty());

    // The workspace stop control is another consumer of the cancel result:
    // it must fail with the same child identity rather than drop the field.
    let another = jobs
        .insert_job_run("workspace_auto_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    let mut state = PipelineState::new(another.run_id.clone(), another.job_id, json!({}));
    state.record_child_dispatch(orbit_types::workflow::ChildDispatch::submitted(
        failed.run_id.clone(),
        "task_auto_pipeline".into(),
        "dispatch".into(),
        false,
        false,
        Utc::now(),
    ));
    orbit_core::app::run::write_run_state(pair.follower.stored(), &another.run_id, &state).unwrap();
    let error = orbit_core::test_support::EngineHost::new(&pair.follower)
        .run_tool_with_context(
            "orbit.workflow.auto",
            json!({"workspace": pair.follower.base().workspace_id().unwrap(),
        "action": "stop",
        "force": true}),
            ToolContext {
                session_context: ToolSessionContext {
                    transport: Some(McpTransport::Local),
                    effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                    ..ToolSessionContext::default()
                },
                ..ToolContext::default()
            },
        )
        .expect_err("an unconfirmed detached child makes the forced stop fail");
    assert!(matches!(error, OrbitError::Execution(_)), "{error}");
    assert!(error.to_string().contains(&failed.run_id), "{error}");
    assert!(error.to_string().contains("could not confirm"), "{error}");
    assert_eq!(pair.run_state(&another.run_id), JobRunState::Cancelled);
    assert_eq!(pair.run_state(&failed.run_id), JobRunState::Running);
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_graceful_drain_cancel_releases_unlaunched_claims_and_waits_for_running_leaves_scenarios,
    worker_cleanup_retains_completion_and_joins_the_reaper,
    a_graceful_drain_cancel_releases_unlaunched_claims_and_waits_for_running_leaves,
    a_forced_drain_cancel_refuses_an_unconfirmed_drain_owner,
    a_forced_drain_cancel_accepts_an_already_exited_drain_owner,
    a_forced_drain_cancel_stops_running_leaves_and_returns_their_tasks_to_backlog,
    a_forced_drain_cancel_leaves_another_live_drains_leaves_alone,
    a_forced_drain_cancel_keeps_the_claim_of_a_leaf_it_cannot_confirm_stopped,
    the_mcp_stop_control_with_force_stops_claimed_leaves,
    a_forced_local_drain_cancel_reports_mixed_child_outcomes
);
