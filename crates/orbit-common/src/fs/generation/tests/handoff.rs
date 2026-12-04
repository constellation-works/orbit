//! Which handover probe answers a long-lived process remembers.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::fs::generation::GENERATION_CONTRACT;
use crate::fs::generation::handoff::{
    HandoverCandidate, PROBE_TIMEOUT, RESUME_MCP_STDIO, judge_candidate,
};

/// The budget a held probe must exceed. Its candidate sleeps past it, so the
/// timeout outcome does not depend on how fast the host runs.
const TIMEOUT: Duration = Duration::from_millis(300);

/// The budget an answering probe gets. It is a hang guard, not a race: the poll
/// returns as soon as the script exits, so a passing run pays nothing, and a
/// loaded host (or macOS holding a new image on its first exec) still gets its
/// answer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// Write an executable shell script. The returned path is stable across later
/// calls that leave the script alone, so its cache key does not change.
fn install(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

fn contract(admission: &str, resume: &str) -> String {
    format!(r#"echo '{{"admission_contract":"{admission}","resume":[{resume}]}}'"#)
}

fn runs(counter: &Path) -> usize {
    std::fs::read_to_string(counter).map_or(0, |log| log.lines().count())
}

/// A timed-out probe says nothing about the candidate: the next idle boundary
/// asks again and, once the candidate answers, hands over.
#[test]
fn a_probe_that_times_out_is_retried_at_the_next_boundary() {
    let dir = tempfile::tempdir().expect("tempdir");
    let counter = dir.path().join("runs");
    let ready = dir.path().join("ready");
    // The same script and so the same cache key throughout: the first exec is
    // held (it sleeps past the timeout), a later one answers.
    let body = format!(
        "echo run >> '{counter}'\nif [ ! -e '{ready}' ]; then exec sleep 30; fi\n{answer}",
        counter = counter.display(),
        ready = ready.display(),
        answer = contract(GENERATION_CONTRACT, &format!(r#""{RESUME_MCP_STDIO}""#)),
    );
    let candidate = install(dir.path(), "orbit", &body);
    let refused = Mutex::new(None);

    assert_eq!(
        judge_candidate(&refused, candidate.clone(), Some(RESUME_MCP_STDIO), TIMEOUT),
        None
    );
    assert!(refused.lock().unwrap().is_none(), "a timeout was cached");

    std::fs::write(&ready, "").expect("ready");
    // The held call has returned, so its child is reaped and the count is final.
    let held_runs = runs(&counter);
    assert_eq!(
        judge_candidate(
            &refused,
            candidate.clone(),
            Some(RESUME_MCP_STDIO),
            ANSWER_TIMEOUT
        ),
        Some(candidate)
    );
    assert_eq!(
        runs(&counter),
        held_runs + 1,
        "the answering call did not probe the candidate exactly once"
    );
}

/// A candidate that writes more than any OS pipe buffer to stdout before it
/// exits is read while it runs, so the probe returns well inside its timeout
/// instead of leaving the child blocked on a full pipe until the timeout kills it.
#[test]
fn a_probe_writing_past_the_pipe_buffer_returns_before_the_timeout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ran = dir.path().join("ran");
    // 4 MiB: past any pipe an unread process can fill (an unprivileged pipe
    // holds at most `pipe-max-size`, 1 MiB by default) and past the 64 KiB
    // retained prefix. The marker shows the candidate ran, so a spawn that
    // failed cannot pass as a quick refusal.
    let body = format!(
        "echo run > '{ran}'\nhead -c 4194304 /dev/zero",
        ran = ran.display()
    );
    let candidate = install(dir.path(), "orbit", &body);
    let started = Instant::now();
    assert!(HandoverCandidate::probe(&candidate).is_none());
    assert!(
        started.elapsed() < PROBE_TIMEOUT,
        "the probe waited out its timeout on a full stdout pipe"
    );
    assert!(ran.exists(), "the candidate never ran");
}

/// A completed refusal — wrong contract, missing resume capability, or a
/// binary that predates `--contract` and exits non-zero — is not re-probed
/// until the installation changes.
#[test]
fn a_completed_refusal_is_not_probed_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let counter = dir.path().join("runs");
    let log = format!("echo run >> '{}'\n", counter.display());
    let cases = [
        (
            "wrong-contract",
            contract(
                "compatibility-generation-v0",
                &format!(r#""{RESUME_MCP_STDIO}""#),
            ),
        ),
        (
            "no-capability",
            contract(GENERATION_CONTRACT, r#""drain-adopt-v1""#),
        ),
        ("old-binary", "exit 2".to_string()),
    ];
    for (name, answer) in cases {
        std::fs::write(&counter, "").expect("reset counter");
        let candidate = install(dir.path(), name, &format!("{log}{answer}"));
        let refused = Mutex::new(None);
        for _ in 0..3 {
            assert_eq!(
                judge_candidate(
                    &refused,
                    candidate.clone(),
                    Some(RESUME_MCP_STDIO),
                    ANSWER_TIMEOUT
                ),
                None,
                "{name}"
            );
        }
        assert_eq!(runs(&counter), 1, "{name} was probed again");
    }
}
