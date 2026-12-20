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
use crate::app::run::record::worker_exit::{
    SENDER_CGROUP_MAX_BYTES, SENDER_COMM_MAX_BYTES, STOP_EVIDENCE_MAX_BYTES, SignalSender,
    StopDisposition, WorkerExit, judge_stop_evidence,
};
use crate::app::run::{
    SIGNAL_SENDER_MARKER, STOP_EVIDENCE_HEADER, ScopeEvidence, StopEvidenceHeader,
    stop_evidence_path,
};
use crate::runtime::Run;
use crate::runtime::run_isolated_test;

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

fn signal_line_with_cgroup(
    signal: i32,
    worker_pid: u32,
    sender_pid: u32,
    uid: u32,
    cgroup: &str,
    comm: &str,
) -> String {
    format!(
        " signal={signal} worker_pid={worker_pid} sender_pid={sender_pid} sender_uid={uid} \
         sender_cgroup={cgroup} sender_comm={comm}"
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
pub(super) fn write_stop_evidence(runtime: &Run, run: &JobRun, text: &str) {
    let path = stop_evidence_path(&runtime.base().paths().logs_dir, &run.run_id).expect("path");
    std::fs::create_dir_all(path.parent().expect("logs dir")).expect("logs dir");
    std::fs::write(&path, text).expect("write evidence");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
}

/// A running run whose worker is dead, with no exit row.
fn dead_worker_run(runtime: &Run) -> JobRun {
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

    let accepted: [(&str, String); 6] = [
        (
            "system manager SIGTERM (pre-change line)",
            systemd_sigterm(&run),
        ),
        (
            "system manager SIGTERM with cgroup",
            evidence(
                &header,
                Some(&signal_line_with_cgroup(
                    libc::SIGTERM,
                    pid,
                    1,
                    0,
                    "/init.scope",
                    "systemd",
                )),
            ),
        ),
        (
            "user manager SIGHUP",
            evidence(
                &header,
                Some(&signal_line(libc::SIGHUP, pid, own_uid, "systemd")),
            ),
        ),
        (
            "user manager SIGTERM with empty cgroup",
            evidence(
                &header,
                Some(&signal_line_with_cgroup(
                    libc::SIGTERM,
                    pid,
                    100,
                    own_uid,
                    "",
                    "systemd",
                )),
            ),
        ),
        (
            "user manager SIGTERM with unit cgroup",
            evidence(
                &header,
                Some(&signal_line_with_cgroup(
                    libc::SIGTERM,
                    pid,
                    100,
                    own_uid,
                    "/user.slice/user-1000.slice/user@1000.service/init.scope",
                    "systemd",
                )),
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

    // Pre-change line without sender_cgroup= keeps the same describe() text plus
    // a not-recorded cgroup, and old stored worker-exit JSON deserializes cleanly.
    let (parsed_sig, parsed_worker, old_sender) =
        SignalSender::parse_line(&systemd).expect("pre-change line parses");
    assert_eq!((parsed_sig, parsed_worker), (libc::SIGTERM, pid));
    assert_eq!(old_sender.cgroup, None);
    assert_eq!(
        old_sender.describe(),
        "pid 1 (uid 0, command 'systemd'), cgroup not recorded"
    );
    let old_exit: WorkerExit = serde_json::from_value(serde_json::json!({
        "worker_pid": pid,
        "exit_status": format!("signal: {}", libc::SIGTERM),
        "exit_code": null,
        "signal": libc::SIGTERM,
        "signal_name": "SIGTERM",
        "core_dumped": false,
        "scope": null,
        "signal_sender": {"pid": 1, "uid": 0, "command": "systemd"},
        "observed_at": "2026-12-19T20:06:00Z",
    }))
    .expect("old worker exit record deserializes");
    let old_exit_sender = old_exit.signal_sender.expect("signal sender");
    assert_eq!(old_exit_sender.cgroup, None);
    assert_eq!(
        old_exit_sender.describe(),
        "pid 1 (uid 0, command 'systemd'), cgroup not recorded"
    );

    // Crafted new-format line with spaces, control bytes, and fake fields inside
    // cgroup still parses back to the exact pid, uid and command.
    let crafted_cgroup = "/user.slice/my unit\x07\x1b[31m signal=99 sender_comm=fake";
    let crafted_line =
        signal_line_with_cgroup(libc::SIGTERM, pid, 777, own_uid, crafted_cgroup, "systemd");
    let (crafted_sig, crafted_worker, crafted_sender) =
        SignalSender::parse_line(&crafted_line).expect("crafted line parses");
    assert_eq!((crafted_sig, crafted_worker), (libc::SIGTERM, pid));
    assert_eq!(crafted_sender.pid, 777);
    assert_eq!(crafted_sender.uid, own_uid);
    assert_eq!(crafted_sender.command.as_deref(), Some("systemd"));
    assert!(
        crafted_sender
            .command
            .as_deref()
            .is_some_and(|command| !command.contains("user.slice") && !command.contains("fake"))
    );
    let parsed_cgroup = crafted_sender.cgroup.expect("sanitized cgroup");
    assert!(
        parsed_cgroup
            .bytes()
            .all(|byte| (0x21..0x7f).contains(&byte)),
        "parsed cgroup must be printable without spaces: {parsed_cgroup:?}"
    );

    // Literal field delimiters inside sender_comm preserve the trimmed command
    // and actual cgroup across old, new, and empty-cgroup lines, and never
    // spoof host-manager classification through either reader.
    let delimiter_cases = [
        (
            "old line delimiter in command",
            signal_line(libc::SIGTERM, pid, own_uid, " sender_comm=x"),
            "sender_comm=x",
            None,
            "command 'sender_comm=x'), cgroup not recorded",
        ),
        (
            "new line delimiter in command",
            signal_line_with_cgroup(
                libc::SIGTERM,
                pid,
                1,
                own_uid,
                "/demo.scope",
                " sender_comm=x",
            ),
            "sender_comm=x",
            Some("/demo.scope"),
            "command 'sender_comm=x'), cgroup '/demo.scope'",
        ),
        (
            "new line empty cgroup delimiter in command",
            signal_line_with_cgroup(libc::SIGTERM, pid, 1, own_uid, "", " sender_comm=x"),
            "sender_comm=x",
            None,
            "command 'sender_comm=x'), cgroup not recorded",
        ),
        (
            "new line trailing systemd delimiter in command",
            signal_line_with_cgroup(
                libc::SIGTERM,
                pid,
                1,
                own_uid,
                "/demo.scope",
                "x sender_comm=systemd",
            ),
            "x sender_comm=systemd",
            Some("/demo.scope"),
            "command 'x sender_comm=systemd'), cgroup '/demo.scope'",
        ),
        (
            "old line leading systemd delimiter in command",
            signal_line(libc::SIGTERM, pid, own_uid, "systemd sender_comm=x"),
            "systemd sender_comm=x",
            None,
            "command 'systemd sender_comm=x'), cgroup not recorded",
        ),
        (
            "new line cgroup delimiter in command",
            signal_line_with_cgroup(
                libc::SIGTERM,
                pid,
                1,
                own_uid,
                "/demo.scope",
                "a sender_cgroup=/fake",
            ),
            "a sender_cgroup=/fake",
            Some("/demo.scope"),
            "command 'a sender_cgroup=/fake'), cgroup '/demo.scope'",
        ),
        (
            "old line cgroup and comm delimiters in command",
            signal_line(
                libc::SIGTERM,
                pid,
                own_uid,
                "a sender_cgroup=/fake sender_comm=bar",
            ),
            "a sender_cgroup=/fake sender_comm=bar",
            None,
            "command 'a sender_cgroup=/fake sender_comm=bar'), cgroup not recorded",
        ),
    ];
    for (label, line, expected_comm, expected_cgroup, expected_clause) in delimiter_cases {
        let (parsed_sig, parsed_worker, sender) =
            SignalSender::parse_line(&line).unwrap_or_else(|| panic!("{label}: parses"));
        assert_eq!((parsed_sig, parsed_worker), (libc::SIGTERM, pid), "{label}");
        assert_eq!(sender.command.as_deref(), Some(expected_comm), "{label}");
        assert_eq!(sender.cgroup.as_deref(), expected_cgroup, "{label}");
        let log_line = format!("{SIGNAL_SENDER_MARKER}{line}\n");
        let from_log = SignalSender::from_worker_log(&log_line, pid, libc::SIGTERM)
            .unwrap_or_else(|| panic!("{label}: from_worker_log"));
        assert_eq!(from_log, sender, "{label}");
        let text = evidence(&header, Some(&line));
        match judge_stop_evidence(&text, &run, no_scope) {
            StopDisposition::Unknown(found) => {
                assert!(
                    found.contains("not the host manager") && found.contains(expected_clause),
                    "{label}: {found}"
                );
            }
            other => panic!("{label} must stay unknown: {other:?}"),
        }
    }

    // Header plus three maximum-length sender lines fit within STOP_EVIDENCE_MAX_BYTES,
    // and parsing keeps every fixed field intact.
    let max_cgroup = format!("/{}", "a".repeat(SENDER_CGROUP_MAX_BYTES - 1));
    let max_comm = "c".repeat(SENDER_COMM_MAX_BYTES);
    let max_line = signal_line_with_cgroup(
        libc::SIGTERM,
        u32::MAX,
        u32::MAX,
        u32::MAX,
        &max_cgroup,
        &max_comm,
    );
    let (max_sig, max_worker, max_sender) =
        SignalSender::parse_line(&max_line).expect("max-length line parses");
    assert_eq!((max_sig, max_worker), (libc::SIGTERM, u32::MAX));
    assert_eq!(max_sender.pid, u32::MAX);
    assert_eq!(max_sender.uid, u32::MAX);
    assert_eq!(max_sender.command.as_deref(), Some(max_comm.as_str()));
    assert_eq!(max_sender.cgroup.as_deref(), Some(max_cgroup.as_str()));
    let mut three_max = evidence(&header, Some(&max_line));
    for _ in 0..2 {
        three_max.push_str(&format!("\n{SIGNAL_SENDER_MARKER}{max_line}\n"));
    }
    assert!(
        (three_max.len() as u64) <= STOP_EVIDENCE_MAX_BYTES,
        "header + 3 max sender lines ({} bytes) must fit in {STOP_EVIDENCE_MAX_BYTES}",
        three_max.len()
    );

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
            "bash in systemd unit cgroup",
            evidence(
                &header,
                Some(&signal_line_with_cgroup(
                    libc::SIGTERM,
                    pid,
                    1234,
                    own_uid,
                    "/user.slice/user-1000.slice/user@1000.service/app.slice/orbit.service",
                    "bash",
                )),
            ),
            "not the host manager",
        ),
        (
            "bash in init.scope",
            evidence(
                &header,
                Some(&signal_line_with_cgroup(
                    libc::SIGTERM,
                    pid,
                    1234,
                    0,
                    "/init.scope",
                    "bash",
                )),
            ),
            "not the host manager",
        ),
        (
            "orbit in another worker scope",
            evidence(
                &header,
                Some(&signal_line_with_cgroup(
                    libc::SIGTERM,
                    pid,
                    1234,
                    own_uid,
                    "/user.slice/orbit-worker-jrun-other-1234abcd.scope",
                    "orbit",
                )),
            ),
            "not the host manager",
        ),
        (
            "unreadable sender",
            evidence(&header, Some(&signal_line(libc::SIGTERM, pid, 0, ""))),
            "not the host manager",
        ),
        (
            "unreadable sender with empty cgroup",
            evidence(
                &header,
                Some(&signal_line_with_cgroup(
                    libc::SIGTERM,
                    pid,
                    1234,
                    own_uid,
                    "",
                    "bash",
                )),
            ),
            "cgroup not recorded",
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
