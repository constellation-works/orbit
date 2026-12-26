//! A collector timeout is a temporary evidence gap, never a final classification.

use orbit_types::workflow::handoff::{LandingStopEvidence, LandingWaitGate};

use super::*;

#[test]
fn a_timed_out_job_log_is_read_again_and_classified() {
    for inherited in [false, true] {
        let (_sandbox, forge, candidate, base) = forge_fixture(false, false);
        forge.job(&candidate, failed(1, 11, CANDIDATE_ERROR));
        forge.job(
            &base,
            if inherited {
                failed(2, 21, CANDIDATE_ERROR)
            } else {
                passed(2, 21)
            },
        );
        forge.state.lock().unwrap().log_timeouts.insert(11, 1);
        forge.state.lock().unwrap().after_rerun = Some(failed(1, 12, CANDIDATE_ERROR));
        let (result, waits) = counted_land(&forge, json!({"max_wait_seconds":300}));
        let error = result.expect_err("the readable failure takes its classified route");
        let class = if inherited { "inherited" } else { "candidate" };
        assert!(
            error.to_string().contains(&format!("classified `{class}`")),
            "a timed-out log must be re-read before deciding the landing: {error}"
        );
        assert_eq!(waits[0], 5, "the first log retry backs off");
        assert!(forge.sent("ci.job_log").len() >= 2);
        if !inherited {
            assert_eq!(forge.steps(), vec![HandoffLandingStep::StopForRequeue]);
        }
        assert_not_sent(&forge, &["pr.merge"], class);
    }
}

#[test]
fn exhausted_transient_required_check_reads_hold_for_forge_recovery() {
    // [ORB-29163] [ORB-29422] Every transport pass loses the required-checks
    // read before any external write: the run holds with a typed waiting gate
    // instead of failing or directing operators to `orbit job resume`.
    let (_sandbox, forge, head, _) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    forge.with_state(|s| s.required_check_transients = 100);
    let (result, waits) = counted_land(&forge, json!({"max_wait_seconds": 300}));
    let error = result.expect_err("exhausted transient reads hold the landing");
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                ..
            }
        ),
        "the held run records ForgeObservationUnavailable: {error}"
    );
    assert!(
        error.to_string().contains("after 3 tries")
            && error
                .to_string()
                .contains("no merge or other external write was sent")
            && error.to_string().contains("the candidate stays in review")
            && !error.to_string().contains("orbit job resume")
            && !error.to_string().contains("resuming the held run"),
        "the hold names its exhaustion and clean stop without job resume guidance: {error}"
    );
    assert_eq!(
        waits,
        vec![20, 60],
        "the two transport backoffs run between the three passes"
    );
    assert_eq!(
        forge.sent("pr.required_checks").len(),
        3,
        "one required-checks read per transport pass"
    );
    assert_not_sent(
        &forge,
        &["ci.rerun_failed", "pr.update_branch", "pr.merge"],
        "held before any write",
    );
    assert_eq!(
        forge.steps(),
        vec![STOP],
        "the held attempt records its stop"
    );
    let LandingStopEvidence::OwnerRefusal(refusal) =
        LandingStopEvidence::parse(&forge.last_evidence())
    else {
        panic!("the held landing must retain a typed refusal");
    };
    assert!(
        refusal
            .reason
            .value
            .contains("the candidate stays in review")
            && refusal.reason.value.contains("waiting-gate")
            && refusal.reason.value.contains("orbit task retry-handoff")
            && !refusal.reason.value.contains("orbit job resume")
            && !refusal.reason.value.contains("resuming the held run"),
        "the stored refusal keeps the hold disposition and waiting-gate guidance: {}",
        refusal.reason.value
    );
    let gate = refusal
        .waiting_gate
        .expect("the owner sweep needs a typed waiting gate");
    assert_eq!(gate, LandingWaitGate::ForgeObservationUnavailable);
    assert!(
        !orbit_engine::landing_wait_gate_cleared(&forge, &forge.context, gate).unwrap(),
        "still-failing required-checks observation keeps the gate closed"
    );
    assert_not_sent(
        &forge,
        &["ci.rerun_failed", "pr.update_branch", "pr.merge"],
        "waiting-gate probe must not mutate the forge before recovery",
    );
    // The forge recovers: the waiting gate clears without mutating the forge,
    // and the next attempt re-reads the checks and lands.
    forge.with_state(|s| s.required_check_transients = 0);
    assert!(
        orbit_engine::landing_wait_gate_cleared(&forge, &forge.context, gate).unwrap(),
        "a recovered forge clears the waiting gate cleanly"
    );
    assert_not_sent(
        &forge,
        &["ci.rerun_failed", "pr.update_branch", "pr.merge"],
        "waiting-gate probe must not mutate the forge after recovery",
    );
    let (resumed, resume_waits) = counted_land(&forge, json!({"max_wait_seconds": 300}));
    assert_landed(resumed, "a readable forge lets the resumed landing merge");
    assert!(resume_waits.is_empty());
    assert_eq!(forge.sent("pr.merge").len(), 1);
}

#[test]
fn exhausted_transient_merge_capability_reads_hold_for_forge_recovery() {
    let (_sandbox, forge, head, _) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    forge.with_state(|s| s.merge_capabilities_transients = 100);
    let (result, waits) = counted_land(&forge, json!({"max_wait_seconds": 300}));
    let error = result.expect_err("exhausted transient merge-capability reads hold the landing");
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                ..
            }
        ),
        "the held run records ForgeObservationUnavailable: {error}"
    );
    assert_eq!(waits, vec![20, 60]);
    assert_eq!(forge.sent("pr.merge_capabilities").len(), 3);
    assert_not_sent(
        &forge,
        &["ci.rerun_failed", "pr.update_branch", "pr.merge"],
        "held before any write",
    );
    let LandingStopEvidence::OwnerRefusal(refusal) =
        LandingStopEvidence::parse(&forge.last_evidence())
    else {
        panic!("the held landing must retain a typed refusal");
    };
    let gate = refusal
        .waiting_gate
        .expect("the owner sweep needs a typed waiting gate");
    assert_eq!(gate, LandingWaitGate::ForgeObservationUnavailable);
    assert!(
        !orbit_engine::landing_wait_gate_cleared(&forge, &forge.context, gate).unwrap(),
        "still-failing merge-capability observation keeps the waiting gate closed"
    );
    assert_not_sent(
        &forge,
        &["ci.rerun_failed", "pr.update_branch", "pr.merge"],
        "waiting-gate probe must not mutate the forge before recovery",
    );
    forge.with_state(|s| s.merge_capabilities_transients = 0);
    assert!(
        orbit_engine::landing_wait_gate_cleared(&forge, &forge.context, gate).unwrap(),
        "a recovered merge-capability read clears the waiting gate"
    );
    assert_not_sent(
        &forge,
        &["ci.rerun_failed", "pr.update_branch", "pr.merge"],
        "waiting-gate probe must not mutate the forge after recovery",
    );
    let (resumed, resume_waits) = counted_land(&forge, json!({"max_wait_seconds": 300}));
    assert_landed(resumed, "a readable forge lets the resumed landing merge");
    assert!(resume_waits.is_empty());
    assert_eq!(forge.sent("pr.merge").len(), 1);
}

#[test]
fn non_transient_required_check_reads_keep_their_failure() {
    let (_sandbox, forge, head, _) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    forge.with_state(|s| s.policies = vec![json!("auth")].into());
    let (result, waits) = counted_land(&forge, json!({"max_wait_seconds": 300}));
    let error = result.expect_err("a non-transient read keeps its failure");
    assert!(
        matches!(error, OrbitError::Execution(_))
            && error
                .to_string()
                .contains("required-check evidence is unavailable"),
        "a non-transient read keeps its failure: {error}"
    );
    assert!(
        forge.sent("pr.required_checks").len() == 1 && waits.is_empty(),
        "no transport retry on a non-transient failure"
    );
    assert_not_sent(&forge, &["pr.merge"], "failed before any write");
    assert_eq!(forge.steps(), vec![STOP]);
}

#[test]
fn exhausted_log_reads_keep_a_waiting_gate_that_clears_while_ci_is_red() {
    // `max_wait_seconds` 0 and 300 hold from `landing_log_read_wait`; 6 expires
    // the deadline after one backoff and holds from `LandingPoll::timeout`.
    for (max_wait_seconds, retries_spent) in [
        (0, false),
        (0, true),
        (6, false),
        (6, true),
        (300, false),
        (300, true),
    ] {
        let (_sandbox, mut forge, candidate, base) = forge_fixture(false, false);
        forge.context.automatic_retries_spent = retries_spent;
        forge.job(&candidate, failed(1, 11, CANDIDATE_ERROR));
        forge.job(&base, passed(2, 21));
        forge.state.lock().unwrap().log_timeouts.insert(11, 100);
        let clock = std::rc::Rc::new(std::cell::Cell::new(1_000_u64));
        let now = clock.clone();
        let recorded = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let captured = recorded.clone();
        let result = orbit_engine::test_support::with_prerequisite_clock(
            move || now.get(),
            |_, _| {},
            || {
                orbit_engine::test_support::with_vcs_retry_wait(
                    move |duration| {
                        captured.borrow_mut().push(duration.as_secs());
                        // One extra second models provider work taking this poll
                        // past the deadline immediately after the first backoff.
                        clock.set(clock.get() + duration.as_millis() as u64 + 1_000);
                    },
                    || land_with(&forge, json!({"max_wait_seconds":max_wait_seconds})),
                )
            },
        );
        let waits = recorded.borrow().clone();
        let error = result.expect_err("unavailable evidence holds the landing");
        assert!(
            matches!(
                error,
                OrbitError::DeliveryRefused {
                    refusal: DeliveryRefusal::ForgeObservationUnavailable,
                    ..
                }
            ),
            "the held run remains resumable: {error}"
        );
        assert_eq!(
            waits,
            match max_wait_seconds {
                0 => vec![],
                6 => vec![5],
                _ => vec![5, 10, 20],
            }
        );
        assert_eq!(
            forge.sent("ci.job_log").len(),
            if max_wait_seconds == 6 {
                1
            } else {
                waits.len() + 1
            },
            "the expired deadline must not start another provider read"
        );
        assert_not_sent(
            &forge,
            &["ci.rerun_failed", "pr.update_branch", "pr.merge"],
            "missing logs",
        );
        let LandingStopEvidence::OwnerRefusal(refusal) =
            LandingStopEvidence::parse(&forge.last_evidence())
        else {
            panic!("the public landing must retain a typed waiting gate");
        };
        let gate = refusal.waiting_gate.expect("the owner sweep needs a gate");
        assert_eq!(gate, LandingWaitGate::JobLogsUnavailable);
        let reason = &refusal.reason.value;
        assert_eq!(
            reason.contains("the owner will re-read the logs and resume"),
            !retries_spent,
            "the sweep re-reads logs only while an automatic attempt remains: {reason}"
        );
        assert_eq!(
            reason.contains("automatic landing attempts for this handoff are used up"),
            retries_spent,
            "the spent notice follows the automatic attempts: {reason}"
        );
        assert!(
            reason.contains("the candidate stays in review")
                && (!retries_spent || reason.contains("orbit task retry-handoff")),
            "{reason}"
        );
        assert!(!orbit_engine::landing_wait_gate_cleared(&forge, &forge.context, gate).unwrap());
        forge.state.lock().unwrap().log_timeouts.clear();
        assert!(
            orbit_engine::landing_wait_gate_cleared(&forge, &forge.context, gate).unwrap(),
            "a readable red log must wake classification without waiting for green CI"
        );
        forge.state.lock().unwrap().after_rerun = Some(failed(1, 12, CANDIDATE_ERROR));
        let error = land_now(&forge).expect_err("the resumed landing requeues the candidate");
        assert!(
            error.to_string().contains("classified `candidate`"),
            "{error}"
        );
        assert_eq!(
            forge.steps().last(),
            Some(&HandoffLandingStep::StopForRequeue)
        );
    }
}

#[test]
fn stale_log_read_gap_clears_when_later_poll_observes_pending_checks() {
    let (_sandbox, forge, candidate, base) = forge_fixture(false, false);
    forge.job(&candidate, failed(1, 11, CANDIDATE_ERROR));
    forge.job(&base, passed(2, 21));
    forge.with_state(|s| {
        s.log_timeouts.insert(11, 100);
        s.observations = VecDeque::from([
            json!({}),
            json!({
                "mergeStateStatus": "PENDING",
                "statusCheckRollup": [check_run("clippy", "CI", "IN_PROGRESS", "")],
            }),
        ]);
        s.policies = VecDeque::from([
            pending_policy(&candidate, "COMPLETED", true),
            pending_policy(&candidate, "IN_PROGRESS", true),
        ]);
    });
    let clock = Arc::new(AtomicU64::new(1_000));
    let now = clock.clone();
    let recorded = Rc::new(RefCell::new(Vec::new()));
    let captured = recorded.clone();
    let result = with_prerequisite_clock(
        move || now.load(Ordering::SeqCst),
        |_, _| {},
        || {
            with_vcs_retry_wait(
                move |duration| {
                    captured.borrow_mut().push(duration.as_secs());
                    clock.fetch_add(duration.as_millis() as u64, Ordering::SeqCst);
                },
                || {
                    land_with(
                        &forge,
                        json!({"max_wait_seconds": 10, "poll_interval_seconds": 5}),
                    )
                },
            )
        },
    );
    let waits = recorded.borrow().clone();
    let error = result.expect_err("pending checks at deadline must time out");
    assert_eq!(
        waits,
        vec![5, 5],
        "poll 1 backs off on log read, then poll 2 waits on pending checks"
    );
    assert_eq!(forge.sent("ci.job_log").len(), 1);
    assert_eq!(forge.sent("pr.status").len(), 2);
    assert_not_sent(
        &forge,
        &["ci.rerun_failed", "pr.update_branch", "pr.merge"],
        "pending checks after cleared log-read gap",
    );
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::RequirementsUnsatisfied,
                ..
            }
        ),
        "pending-check timeout must record RequirementsUnsatisfied, not stale log gap: {error}"
    );
    let error_text = error.to_string();
    assert!(
        !error_text.contains("waiting for failed-job logs"),
        "stale poll-1 log gap must not leak into timeout message: {error_text}"
    );
    assert!(
        error_text.contains("did not reach a merged state within 10s"),
        "timeout must report the landing deadline wait: {error_text}"
    );
    let LandingStopEvidence::OwnerRefusal(refusal) =
        LandingStopEvidence::parse(&forge.last_evidence())
    else {
        panic!("pending-check timeout must retain a typed refusal");
    };
    assert_eq!(
        refusal.waiting_gate,
        Some(LandingWaitGate::RequiredChecksPending),
        "pending-check timeout must use RequiredChecksPending gate"
    );
    assert!(
        !refusal.reason.value.contains("waiting for failed-job logs"),
        "stored refusal must not carry stale log-gap message: {}",
        refusal.reason.value
    );
    assert!(
        refusal.observation.get("log_read_gap").is_none(),
        "log_read_gap key must be removed from diagnostic, not left present: {}",
        refusal.observation
    );
}

#[test]
fn stale_log_read_gap_clears_when_later_poll_enters_merge_and_times_out() {
    let (_sandbox, forge, candidate, base) = forge_fixture(false, false);
    forge.job(&candidate, failed(1, 11, CANDIDATE_ERROR));
    forge.job(&base, passed(2, 21));
    let clock = Arc::new(AtomicU64::new(1_000_000));
    forge.with_state(|s| {
        s.log_timeouts.insert(11, 100);
        s.observations = VecDeque::from([
            json!({}),
            json!({
                "mergeStateStatus": "CLEAN",
                "statusCheckRollup": [check_run("clippy", "CI", "COMPLETED", "SUCCESS")],
            }),
        ]);
        s.merge_in_progress = Some(false);
        s.in_progress_clock = Some((clock.clone(), 2_000_000));
    });
    let now = clock.clone();
    let wait_clock = clock.clone();
    let recorded = Rc::new(RefCell::new(Vec::new()));
    let captured = recorded.clone();
    let result = with_prerequisite_clock(
        move || now.load(Ordering::SeqCst),
        |_, _| {},
        || {
            with_vcs_retry_wait(
                move |duration| {
                    captured.borrow_mut().push(duration.as_secs());
                    wait_clock.fetch_add(duration.as_millis() as u64, Ordering::SeqCst);
                },
                || {
                    land_with(
                        &forge,
                        json!({"max_wait_seconds": 15, "poll_interval_seconds": 5}),
                    )
                },
            )
        },
    );
    let waits = recorded.borrow().clone();
    let error = result.expect_err("post-merge-intent deadline must time out");
    assert_eq!(
        waits,
        vec![5],
        "poll 1 takes the log-read backoff before poll 2 enters request_merge"
    );
    assert_eq!(forge.sent("ci.job_log").len(), 1);
    assert_eq!(forge.sent("pr.merge").len(), 1);
    assert!(
        matches!(error, OrbitError::Execution(_)),
        "post-merge-intent timeout must be an un-gated execution stop, not a stale log-gap hold: {error}"
    );
    let error_text = error.to_string();
    assert!(
        !error_text.contains("waiting for failed-job logs"),
        "stale poll-1 log gap must not leak into post-merge timeout message: {error_text}"
    );
    assert!(
        error_text.contains("did not reach a merged state within 15s"),
        "post-merge timeout must report the landing deadline wait: {error_text}"
    );
    assert!(
        forge
            .steps()
            .iter()
            .any(|step| matches!(step, ResolveIntent { merged: false, .. })),
        "open merge intent must resolve as unmerged at deadline"
    );
    assert_eq!(forge.steps().last(), Some(&STOP));
    let LandingStopEvidence::OwnerRefusal(refusal) =
        LandingStopEvidence::parse(&forge.last_evidence())
    else {
        panic!("post-merge timeout stop must retain its refusal evidence");
    };
    assert_eq!(
        refusal.waiting_gate, None,
        "post-merge-intent timeout must be un-gated"
    );
    assert!(
        !refusal.reason.value.contains("waiting for failed-job logs"),
        "stored refusal must not carry stale log-gap message: {}",
        refusal.reason.value
    );
    assert!(
        refusal.observation.get("log_read_gap").is_none(),
        "log_read_gap key must be removed from diagnostic, not left present: {}",
        refusal.observation
    );
}
