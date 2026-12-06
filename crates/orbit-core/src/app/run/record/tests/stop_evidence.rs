//! Fail-closed validation of a worker's stop evidence [ORB-32007].
//!
//! A reboot signals the supervisor with its worker, so nobody records the
//! worker's exit and its scope is gone. The worker's own stop evidence,
//! bound to its run, pid and start identity, is what remains. Only evidence
//! that passes every check is a host-manager stop. The reconciliation
//! boundary itself is covered in `tests/runtime/worker_exit_diagnostic.rs`;
//! this table covers each crafted rejection, including a scope breach no
//! boundary test can produce without a real cgroup.

use orbit_types::workflow::JobRun;
use std::os::unix::fs::PermissionsExt;

use super::reconcile::{mark_running, spawn_process};
use super::run::{insert_pending_run, test_runtime};
use crate::OrbitRuntime;
use crate::app::run::record::worker_exit::{StopDisposition, judge_stop_evidence};
use crate::app::run::{
    SIGNAL_SENDER_MARKER, STOP_EVIDENCE_HEADER, ScopeEvidence, StopEvidenceHeader,
    stop_evidence_path,
};
use crate::application::run_isolated_test;

/// Stop evidence as a worker writes it: the binding header, then the
/// handler's line.
fn evidence(header: &StopEvidenceHeader, signal_line: Option<&str>) -> String {
    let mut text = format!(
        "{STOP_EVIDENCE_HEADER}{}\n",
        serde_json::to_string(header).expect("header json")
    );
    if let Some(line) = signal_line {
        text.push_str(&format!("\n{SIGNAL_SENDER_MARKER}{line}\n"));
    }
    text
}

fn header_of(run: &JobRun) -> StopEvidenceHeader {
    StopEvidenceHeader {
        run_id: run.run_id.clone(),
        worker_pid: run.pid.expect("worker pid"),
        pid_start_time: run.pid_start_time.clone(),
    }
}

fn signal_line(signal: i32, worker_pid: u32, uid: u32, comm: &str) -> String {
    format!(
        " signal={signal} worker_pid={worker_pid} sender_pid=1 sender_uid={uid} sender_comm={comm}"
    )
}

/// Valid evidence that the host manager sent `run`'s worker SIGTERM.
pub(super) fn systemd_sigterm(run: &JobRun) -> String {
    let pid = run.pid.expect("worker pid");
    evidence(
        &header_of(run),
        Some(&signal_line(libc::SIGTERM, pid, 0, "systemd")),
    )
}

/// Write `text` as `run`'s stop evidence, private as the worker creates it.
pub(super) fn write_stop_evidence(runtime: &OrbitRuntime, run: &JobRun, text: &str) {
    let path = stop_evidence_path(&runtime.paths().logs_dir, &run.run_id).expect("path");
    std::fs::create_dir_all(path.parent().expect("logs dir")).expect("logs dir");
    std::fs::write(&path, text).expect("write evidence");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
}

/// A running run whose worker is dead, with no exit row.
fn dead_worker_run(runtime: &OrbitRuntime) -> JobRun {
    let run = insert_pending_run(runtime, "task_pr_pipeline");
    let mut owner = spawn_process();
    let running = mark_running(runtime, &run, &owner);
    owner.kill().expect("end owner");
    owner.wait().expect("reap owner");
    running
}

/// Each check on the evidence's content: only a bound, well-formed,
/// `systemd`-sent captured signal with no observed breach is a host stop.
#[test]
fn stop_evidence_is_a_host_stop_only_when_every_check_passes() {
    if run_isolated_test(std::any::type_name_of_val(
        &stop_evidence_is_a_host_stop_only_when_every_check_passes,
    )) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let run = dead_worker_run(&runtime);
    let pid = run.pid.expect("pid");
    assert!(
        run.pid_start_time.is_some(),
        "the run records start identity"
    );
    // SAFETY: geteuid only reads this process's effective user id.
    let own_uid = unsafe { libc::geteuid() };
    let foreign_uid = if own_uid == 4242 { 4243 } else { 4242 };
    let systemd = signal_line(libc::SIGTERM, pid, 0, "systemd");
    let header = header_of(&run);
    let with = |edit: fn(&mut StopEvidenceHeader)| {
        let mut header = header_of(&run);
        edit(&mut header);
        evidence(&header, Some(&systemd))
    };
    let no_scope = || Ok(None);

    let accepted: [(&str, String); 3] = [
        ("system manager SIGTERM", systemd_sigterm(&run)),
        (
            "user manager SIGHUP",
            evidence(
                &header,
                Some(&signal_line(libc::SIGHUP, pid, own_uid, "systemd")),
            ),
        ),
        (
            "last of two captured lines",
            format!(
                "{}{SIGNAL_SENDER_MARKER}{systemd}\n",
                evidence(&header, Some(&signal_line(libc::SIGINT, pid, 0, "orbit")))
            ),
        ),
    ];
    for (label, text) in accepted {
        assert!(
            judge_stop_evidence(&text, &run, no_scope).is_host_manager_stop(),
            "{label}: {:?}",
            judge_stop_evidence(&text, &run, no_scope)
        );
    }

    let rejected: Vec<(&str, String, &str)> = vec![
        ("empty", String::new(), "malformed"),
        ("garbage header", "not evidence\n".into(), "malformed"),
        (
            "truncated signal line",
            format!(
                "{}{SIGNAL_SENDER_MARKER} signal=15\n",
                evidence(&header, None)
            ),
            "malformed",
        ),
        (
            "trailing foreign line",
            format!("{}unexpected\n", systemd_sigterm(&run)),
            "malformed",
        ),
        (
            "wrong run",
            with(|header| header.run_id = "jrun-other".into()),
            "another run",
        ),
        (
            "wrong pid",
            with(|header| header.worker_pid += 1),
            "another worker pid",
        ),
        (
            "wrong start identity",
            with(|header| header.pid_start_time = Some("0".into())),
            "start identity",
        ),
        (
            "missing start identity",
            with(|header| header.pid_start_time = None),
            "start identity",
        ),
        (
            "no captured signal",
            evidence(&header, None),
            "captured no terminating signal",
        ),
        (
            "signal for another pid",
            evidence(
                &header,
                Some(&signal_line(libc::SIGTERM, pid + 1, 0, "systemd")),
            ),
            "another worker pid",
        ),
        (
            "uncapturable signal",
            evidence(
                &header,
                Some(&signal_line(libc::SIGKILL, pid, 0, "systemd")),
            ),
            "not a captured terminating signal",
        ),
        (
            "generic SIGTERM sender",
            evidence(&header, Some(&signal_line(libc::SIGTERM, pid, 0, "orbit"))),
            "not the host manager",
        ),
        (
            "unreadable sender",
            evidence(&header, Some(&signal_line(libc::SIGTERM, pid, 0, ""))),
            "not the host manager",
        ),
        (
            "foreign uid",
            evidence(
                &header,
                Some(&signal_line(libc::SIGTERM, pid, foreign_uid, "systemd")),
            ),
            "not the host manager",
        ),
    ];
    for (label, text, reason) in rejected {
        match judge_stop_evidence(&text, &run, no_scope) {
            StopDisposition::Unknown(found) => {
                assert!(found.contains(reason), "{label}: {found}");
            }
            other => panic!("{label} must stay unknown: {other:?}"),
        }
    }

    let scope = |oom_kills, tasks_refused| ScopeEvidence {
        unit: "orbit-worker-test.scope".into(),
        unit_result: None,
        oom_kills: Some(oom_kills),
        tasks_refused: Some(tasks_refused),
    };
    let valid = systemd_sigterm(&run);
    for (label, observed) in [("oom kill", scope(1, 0)), ("task limit", scope(0, 1))] {
        assert_eq!(
            judge_stop_evidence(&valid, &run, || Ok(Some(observed))),
            StopDisposition::Unknown(
                "the worker scope recorded a memory or task-limit breach".into()
            ),
            "{label}"
        );
    }
    assert!(
        judge_stop_evidence(&valid, &run, || Ok(Some(scope(0, 0)))).is_host_manager_stop(),
        "a scope with zero counters is no breach"
    );
    assert!(
        matches!(
            judge_stop_evidence(&valid, &run, || Err("store closed".into())),
            StopDisposition::Unknown(reason) if reason.contains("unreadable")
        ),
        "unreadable scope evidence fails closed"
    );
}
