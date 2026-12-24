//! The owner's landing of an accepted handoff across provider transport
//! failures, through the real provider adapter and its failure classifier.
//!
//! A transport failure (a TLS handshake timeout, a reset connection) before
//! any external write retries the same handoff with bounded backoff and lands
//! once the provider recovers. A run that still fails, on that or on a
//! permanent refusal, records a stop with its error instead of leaving the
//! attempt dispatched. A failed merge request is never resent: its intent
//! stays unresolved, and the next attempt reconciles it first. A merge the
//! provider refuses because the base moved (HTTP 405) was never applied, so
//! the run resolves its intent as unmerged and asks again on fresh evidence,
//! up to the same attempt ceiling `pr_complete` uses.

#[path = "pending_check_run.rs"]
mod pending_check_run;
#[path = "quota.rs"]
mod quota;

use orbit_engine::HandoffLandingStep;
use orbit_types::workflow::DeliveryRefusal;
use orbit_types::workflow::handoff::{LandingStopEvidence, LandingWaitGate};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::accepted_landing::{AcceptedLanding, NEW, accepted_landing, setup};
use super::*;

const TLS: &str = "Post \"https://api.github.com/graphql\": net/http: TLS handshake timeout";

const RESET: &str = "Get \"https://api.github.com/repos/orbit/test/pulls/42\": read tcp \
                     10.0.0.2:51234->140.82.112.6:443: read: connection reset by peer";

const BAD_CREDENTIALS: &str = "gh: Bad credentials (HTTP 401)";

/// `gh` on a host with no route to GitHub: the GraphQL dial never connects.
const UNREACHABLE: &str = "Post \"https://api.github.com/graphql\": dial tcp 172.182.252.137:443: connect: network is unreachable";

/// Only the PR status read carries this field list.
const STATUS_READ: &str = "--json number,state,isDraft";

const REQUIRED_READ: &str = "isRequired(pullRequestNumber";

const MERGE_WRITE: &str = "pulls/42/merge";

/// The first provider call of the verdict's required-check policy read.
const POLICY_READ: &str = "rules/branches/agent-main";

const REST_RATE_LIMIT: &str = "gh: API rate limit exceeded for user ID 270255973. (HTTP 403)";

const INTENT: &str = "accepted-fixture:42";

/// The intent id of the second merge request after one base-modified refusal.
const RETRY_INTENT: &str = "accepted-fixture:42:2";

const BASE_MODIFIED_405: &str =
    "gh: Base branch was modified. Review and try the merge again. (HTTP 405)";

/// One landing run with a check budget, so status reads carry a deadline and
/// get no in-process retry from the provider adapter. The budget fits both
/// backoffs, which a retry must start within. Returns the run's outcome and
/// the backoff waits it asked for, in seconds.
fn land(host: &AcceptedLanding) -> (Result<Value, OrbitError>, Vec<u64>) {
    land_with_wait(host, 120, |_| {})
}

fn land_with_wait(
    host: &AcceptedLanding,
    max_wait_seconds: u64,
    on_wait: impl Fn(Duration) + 'static,
) -> (Result<Value, OrbitError>, Vec<u64>) {
    let waits = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let captured = waits.clone();
    let outcome = orbit_engine::test_support::with_vcs_retry_wait(
        move |wait| {
            captured.borrow_mut().push(wait.as_secs());
            on_wait(wait);
        },
        || {
            execute_deterministic_action(
                host,
                "handoff_land",
                &json!({}),
                &json!({"handoff_id":"accepted-fixture","run_id":RUN_ID,"max_wait_seconds":max_wait_seconds}),
                false,
                &HashMap::new(),
                None,
            )
        },
    );
    let waits = waits.borrow().clone();
    (outcome, waits)
}

#[test]
fn required_check_transport_preserves_retry_budget_and_merge_authority() {
    isolated(
        "landing_transport::required_check_transport_preserves_retry_budget_and_merge_authority",
        |sandbox| {
            // The first status is BLOCKED. Only the required-check GraphQL
            // read fails, then recovers with pending exact-head evidence.
            // The same accepted head becomes clean on the normal check poll.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, REQUIRED_READ, TLS, false);
                fs::write(fx.forge.join("gates-pending"), "pending").unwrap();
                let pending = fx.forge.join("gates-pending");
                let (outcome, waits) = land_with_wait(&host, 120, move |wait| {
                    if wait == Duration::from_secs(30) {
                        fs::remove_file(&pending).unwrap();
                    }
                });

                assert_eq!(
                    waits,
                    [20, 30],
                    "owner retry followed by normal check polling"
                );
                assert_eq!(
                    outcome.expect("recovered exact-head checks land")["phase"],
                    "landed"
                );
                assert_eq!(
                    calls(&fx, REQUIRED_READ),
                    4,
                    "required-check evidence recovers, is rechecked on the mergeable head \
                     and its base is reread before the merge"
                );
                assert_eq!(mutations(&fx), "merge\n");
                assert_eq!(steps(&host), landed_steps());
            });

            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, REQUIRED_READ, TLS, true);
                fs::write(fx.forge.join("gates-pending"), "pending").unwrap();
                let (outcome, waits) = land(&host);

                outcome.expect_err("persistent required-check transport failure stops");
                assert_eq!(calls(&fx, REQUIRED_READ), 3);
                assert_eq!(calls(&fx, STATUS_READ), 3);
                assert_eq!(waits, [20, 60]);
                assert!(mutations(&fx).is_empty());
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }]
                );
                let evidence = host.updates.lock().unwrap()[0].evidence.clone();
                assert!(
                    evidence.contains("after 3 tries")
                        && evidence.contains("TLS handshake timeout"),
                    "{evidence}"
                );
            });

            for refusal in [
                BAD_CREDENTIALS,
                "gh: Resource not accessible by integration (HTTP 403)",
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = faulty_landing(row, REQUIRED_READ, refusal, true);
                    fs::write(fx.forge.join("gates-pending"), "pending").unwrap();
                    let (outcome, waits) = land(&host);

                    outcome.expect_err("permanent required-check refusal stops immediately");
                    assert_eq!(calls(&fx, REQUIRED_READ), 1);
                    assert!(waits.is_empty());
                    assert!(mutations(&fx).is_empty());
                    assert_eq!(
                        steps(&host),
                        [HandoffLandingStep::Stop { repairable: false }]
                    );
                    assert!(host.updates.lock().unwrap()[0].evidence.contains(refusal));
                });
            }

            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, "unused-fault", TLS, false);
                fs::write(fx.forge.join("gates-pending"), "pending").unwrap();
                fs::write(
                    fx.forge.join("required-rollup-truncated"),
                    "invalid evidence",
                )
                .unwrap();
                let (outcome, waits) = land(&host);

                outcome.expect_err("invalid required-check evidence grants no authority");
                assert_eq!(calls(&fx, REQUIRED_READ), 1);
                assert!(waits.is_empty());
                assert!(mutations(&fx).is_empty());
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }]
                );
            });

            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, REQUIRED_READ, TLS, true);
                fs::write(fx.forge.join("gates-pending"), "pending").unwrap();
                let (outcome, waits) = land_with_wait(&host, 10, |_| {});

                outcome.expect_err("the backoff cannot extend the overall deadline");
                assert_eq!(calls(&fx, REQUIRED_READ), 1);
                assert!(waits.is_empty());
                assert!(mutations(&fx).is_empty());
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }]
                );
            });
        },
    );
}

/// [ORB-21458] A follower hands off seconds after its PR's checks start:
/// the rollup and the check-runs API already show the policy-required check
/// running, but the required-checks GraphQL read has not reported it as
/// required yet, so no read names a pending *required* check and the
/// current-gates missing list is empty (the check is present, not absent).
/// Landing must wait for that check, not stop the handoff; once it passes
/// the handoff lands with no operator retry. A policy-required check that
/// has failed instead still stops the handoff.
#[test]
fn owner_landing_waits_for_a_policy_required_check_the_required_read_has_not_reported() {
    isolated(
        "landing_transport::owner_landing_waits_for_a_policy_required_check_the_required_read_has_not_reported",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, mut host) = faulty_landing(row, "unused-fault", TLS, false);
                // Branch-protection required checks only: no review-owed
                // hosted check may name the pending check for this landing.
                host.context.owed_hosted_checks.clear();
                fs::write(fx.forge.join("required-pending-unreported"), "pending").unwrap();
                let pending = fx.forge.join("required-pending-unreported");
                let (outcome, waits) = land_with_wait(&host, 120, move |wait| {
                    if wait == Duration::from_secs(30) {
                        fs::remove_file(&pending).unwrap();
                    }
                });

                assert_eq!(waits, [30], "one normal check poll, no stop: {outcome:?}");
                assert_eq!(
                    outcome.expect("pending policy-required check lands once it passes")["phase"],
                    "landed"
                );
                assert_eq!(mutations(&fx), "merge\n");
                assert_eq!(steps(&host), landed_steps());
            });

            in_fresh_row(sandbox, |row| {
                let (fx, mut host) = faulty_landing(row, "unused-fault", TLS, false);
                host.context.owed_hosted_checks.clear();
                fs::write(fx.forge.join("required-failed-unreported"), "failed").unwrap();
                let (outcome, waits) = land(&host);

                outcome.expect_err("a failed policy-required check still stops the handoff");
                assert!(
                    waits.is_empty(),
                    "a failed check is not waited on: {waits:?}"
                );
                assert!(mutations(&fx).is_empty());
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }]
                );
                let evidence = host.updates.lock().unwrap()[0].evidence.clone();
                assert!(evidence.contains("cannot be merged"), "{evidence}");
            });
        },
    );
}

/// [ORB-22350] Every required check has passed and branch policy names
/// nothing missing or pending, but the provider still reads BLOCKED for a
/// few seconds after the last check goes green. Landing must re-poll the
/// merge state within its existing budget instead of holding the handoff
/// for good; a PR that stays BLOCKED still stops without merging.
#[test]
fn owner_landing_re_polls_a_blocked_merge_state_after_required_checks_pass() {
    isolated(
        "landing_transport::owner_landing_re_polls_a_blocked_merge_state_after_required_checks_pass",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, "unused-fault", TLS, false);
                fs::write(fx.forge.join("blocked-lag"), "blocked").unwrap();
                let blocked = fx.forge.join("blocked-lag");
                let (outcome, waits) = land_with_wait(&host, 120, move |wait| {
                    if wait == Duration::from_secs(30) {
                        fs::remove_file(&blocked).unwrap();
                    }
                });

                assert_eq!(waits, [30], "one normal check poll, no stop: {outcome:?}");
                assert_eq!(
                    outcome.expect("a merge state that refreshes within budget lands")["phase"],
                    "landed"
                );
                assert_eq!(mutations(&fx), "merge\n");
                assert_eq!(steps(&host), landed_steps());
            });

            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, "unused-fault", TLS, false);
                fs::write(fx.forge.join("blocked-lag"), "blocked").unwrap();
                let (outcome, waits) = land_with_wait(&host, 300, |_| {});

                let error = outcome.expect_err("a persistently BLOCKED PR still stops");
                assert!(
                    matches!(
                        error,
                        OrbitError::DeliveryRefused {
                            refusal:
                                orbit_types::workflow::DeliveryRefusal::RequirementsUnsatisfied,
                            ..
                        }
                    ),
                    "the stop keeps delivery_requirements_unsatisfied: {error}"
                );
                assert_eq!(
                    waits,
                    [30, 30, 30, 30],
                    "a bounded re-poll within the existing deadline, then the stop"
                );
                assert!(
                    mutations(&fx).is_empty(),
                    "branch protection is not bypassed"
                );
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }]
                );
                let evidence = host.updates.lock().unwrap()[0].evidence.clone();
                assert!(
                    evidence.contains("required reviews or checks are not satisfied"),
                    "{evidence}"
                );
            });
        },
    );
}

/// The verdict on a mergeable head reads the base's required-check policy. A
/// read lost to the network or to quota says nothing about the candidate: it
/// merges nothing and holds on the gate the owner sweep re-observes. A
/// permission or not-found answer stops without that gate.
#[test]
fn a_lost_verdict_policy_read_holds_for_the_owner_sweep_and_a_refused_one_does_not() {
    isolated(
        "landing_transport::a_lost_verdict_policy_read_holds_for_the_owner_sweep_and_a_refused_one_does_not",
        |sandbox| {
            let gate_of = |host: &AcceptedLanding| {
                let evidence = host
                    .updates
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .evidence
                    .clone();
                let LandingStopEvidence::OwnerRefusal(refusal) =
                    LandingStopEvidence::parse(&evidence)
                else {
                    panic!("the stop records an owner landing refusal: {evidence}");
                };
                assert!(evidence.contains("required-check policy"), "{evidence}");
                refusal.waiting_gate
            };
            let cleared = |host: &AcceptedLanding| {
                orbit_engine::test_support::with_vcs_retry_wait(
                    |_| {},
                    || {
                        orbit_engine::landing_wait_gate_cleared(
                            host,
                            &host.context,
                            LandingWaitGate::ForgeObservationUnavailable,
                        )
                    },
                )
                .unwrap()
            };

            for (fault, backoffs) in [(TLS, &[20, 60][..]), (REST_RATE_LIMIT, &[][..])] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = faulty_landing(row, POLICY_READ, fault, true);

                    let (outcome, waits) = land(&host);

                    let error = outcome.expect_err("an unread policy does not land");
                    assert!(
                        matches!(
                            error,
                            OrbitError::DeliveryRefused {
                                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                                ..
                            }
                        ),
                        "{fault}: {error}"
                    );
                    assert_eq!(waits, backoffs, "{fault}");
                    assert_eq!(calls(&fx, POLICY_READ), backoffs.len() + 1, "{fault}");
                    assert!(mutations(&fx).is_empty(), "{fault}: no merge");
                    assert_eq!(
                        steps(&host),
                        [HandoffLandingStep::Stop { repairable: false }]
                    );
                    assert_eq!(
                        gate_of(&host),
                        Some(LandingWaitGate::ForgeObservationUnavailable)
                    );
                    assert!(!cleared(&host), "{fault}: the policy is still unread");

                    fs::remove_file(fx.forge.join("fault-match")).unwrap();
                    assert!(cleared(&host), "{fault}: the sweep wakes the landing");
                    host.updates.lock().unwrap().clear();

                    let (outcome, _) = land(&host);

                    assert_eq!(outcome.expect("the read recovered")["phase"], "landed");
                    assert_eq!(mutations(&fx), "merge\n");
                });
            }

            for refusal in [
                "gh: Not Found (HTTP 404)",
                "gh: Resource not accessible by integration (HTTP 403)",
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = faulty_landing(row, POLICY_READ, refusal, true);

                    let (outcome, waits) = land(&host);

                    outcome.expect_err("a refused policy read stops the landing");
                    assert!(waits.is_empty(), "{refusal}: {waits:?}");
                    assert_eq!(calls(&fx, POLICY_READ), 1, "{refusal}");
                    assert!(mutations(&fx).is_empty(), "{refusal}: no merge");
                    assert_eq!(
                        steps(&host),
                        [HandoffLandingStep::Stop { repairable: false }]
                    );
                    assert_eq!(gate_of(&host), None, "{refusal}: the sweep leaves it");
                });
            }
        },
    );
}

/// After an answered branch update, a status, required-check, policy or
/// merge-method read lost to transport holds immediately behind the typed
/// waiting gate without retrying the pass, sending a merge or repeating the
/// update, and the owner sweep resumes and lands it. When the branch update's
/// own request failed with an unknown outcome, the existing un-gated stop
/// applies instead.
#[test]
fn a_verdict_read_lost_after_a_branch_update_holds_only_when_the_update_was_answered() {
    isolated(
        "landing_transport::a_verdict_read_lost_after_a_branch_update_holds_only_when_the_update_was_answered",
        |sandbox| {
            let cleared = |host: &AcceptedLanding| {
                orbit_engine::test_support::with_vcs_retry_wait(
                    |_| {},
                    || {
                        orbit_engine::landing_wait_gate_cleared(
                            host,
                            &host.context,
                            LandingWaitGate::ForgeObservationUnavailable,
                        )
                    },
                )
                .unwrap()
            };

            for (label, matched, nth) in [
                ("refresh_status", STATUS_READ, "2"),
                ("poll_status", STATUS_READ, "3"),
                ("required_checks", REQUIRED_READ, "2"),
                ("emission_observe", "/check-runs?", "4"),
                ("current_gates", "/check-runs?", "5"),
                ("merge_capabilities", "autoMergeAllowed", "1"),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = setup(row, NEW);
                    let host = accepted_landing(&fx, host);
                    fs::write(fx.forge.join("fault-match"), matched).unwrap();
                    fs::write(fx.forge.join("fault-nth"), nth).unwrap();
                    fs::write(fx.forge.join("fault-stderr"), TLS).unwrap();
                    fs::write(fx.forge.join("fault-repeat"), "repeat").unwrap();

                    let (outcome, waits) = land(&host);

                    let error = outcome.expect_err("the lost post-update read holds");
                    assert!(
                        matches!(
                            error,
                            OrbitError::DeliveryRefused {
                                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                                ..
                            }
                        ),
                        "{label}: expected ForgeObservationUnavailable, got {error:?}"
                    );
                    assert!(
                        waits.iter().all(|&wait| wait < 20),
                        "{label}: holds at once without another landing pass: {waits:?}"
                    );
                    assert_eq!(
                        mutations(&fx),
                        "update\n",
                        "{label}: one branch update, no merge"
                    );
                    assert_eq!(
                        steps(&host),
                        [HandoffLandingStep::Stop { repairable: false }],
                        "{label}"
                    );
                    let evidence = host.updates.lock().unwrap()[0].evidence.clone();
                    let LandingStopEvidence::OwnerRefusal(refusal) =
                        LandingStopEvidence::parse(&evidence)
                    else {
                        panic!("{label}: expected owner landing refusal: {evidence}");
                    };
                    assert_eq!(
                        refusal.waiting_gate,
                        Some(LandingWaitGate::ForgeObservationUnavailable),
                        "{label}: {evidence}"
                    );
                    assert_eq!(
                        refusal.observation["passes"], 1,
                        "{label}: single pass only: {evidence}"
                    );

                    fs::remove_file(fx.forge.join("fault-match")).unwrap();
                    assert!(cleared(&host), "{label}: owner sweep wakes next attempt");
                    host.updates.lock().unwrap().clear();

                    let (resumed, _) = land(&host);
                    assert_eq!(
                        resumed.unwrap_or_else(|e| panic!("{label}: {e}"))["phase"],
                        "landed",
                        "{label}"
                    );
                    assert_eq!(
                        mutations(&fx),
                        "update\nmerge\n",
                        "{label}: next attempt lands without repeating the branch update"
                    );
                });
            }

            // A branch update whose own request failed leaves an unknown write
            // outcome: a subsequent lost verdict read keeps the un-gated stop.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = setup(row, NEW);
                let host = accepted_landing(&fx, host);
                fs::write(fx.forge.join("no-apply"), "fail").unwrap();
                fs::write(fx.forge.join("fault-match"), STATUS_READ).unwrap();
                fs::write(fx.forge.join("fault-nth"), "2").unwrap();
                fs::write(fx.forge.join("fault-stderr"), TLS).unwrap();
                fs::write(fx.forge.join("fault-repeat"), "repeat").unwrap();

                let (outcome, waits) = land(&host);

                let error = outcome.expect_err("a failed branch update stops without holding");
                assert!(
                    !matches!(
                        error,
                        OrbitError::DeliveryRefused {
                            refusal: DeliveryRefusal::ForgeObservationUnavailable,
                            ..
                        }
                    ),
                    "unknown-outcome branch update must not hold: {error:?}"
                );
                assert!(waits.is_empty(), "{waits:?}");
                assert_eq!(mutations(&fx), "update\n", "one update, no merge");
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }]
                );
                let evidence = host.updates.lock().unwrap()[0].evidence.clone();
                assert!(
                    !evidence.contains("forge_observation_unavailable"),
                    "no waiting gate recorded: {evidence}"
                );
            });
        },
    );
}

fn steps(host: &AcceptedLanding) -> Vec<HandoffLandingStep> {
    host.updates
        .lock()
        .unwrap()
        .iter()
        .map(|update| update.step.clone())
        .collect()
}

fn landed_steps() -> Vec<HandoffLandingStep> {
    vec![
        HandoffLandingStep::PublishIntent {
            intent_id: INTENT.into(),
        },
        HandoffLandingStep::ResolveIntent {
            intent_id: INTENT.into(),
            merged: true,
        },
        HandoffLandingStep::Complete,
    ]
}

fn calls(fx: &Fixture, needle: &str) -> usize {
    fs::read_to_string(fx.forge.join("calls"))
        .unwrap_or_default()
        .lines()
        .filter(|call| call.contains(needle))
        .count()
}

fn mutations(fx: &Fixture) -> String {
    fs::read_to_string(fx.forge.join("mutations")).unwrap_or_default()
}

/// A checked, mergeable pull request whose `matched` provider call fails
/// with `stderr`, once or (with `repeat`) every time.
fn faulty_landing(
    row: &Path,
    matched: &str,
    stderr: &str,
    repeat: bool,
) -> (Fixture, AcceptedLanding) {
    let (fx, host) = setup(row, NEW);
    let host = accepted_landing(&fx, host);
    fs::write(fx.forge.join("base-applied"), "current").unwrap();
    fs::write(fx.forge.join("fault-match"), matched).unwrap();
    fs::write(fx.forge.join("fault-stderr"), stderr).unwrap();
    if repeat {
        fs::write(fx.forge.join("fault-repeat"), "repeat").unwrap();
    }
    (fx, host)
}

/// The owner's task store stayed locked past its deadline.
fn task_store_busy() -> OrbitError {
    OrbitError::StorageLockBusy {
        layer: orbit_common::StorageLayer::Store,
        message: "timed out after 30000ms acquiring task commit boundary".into(),
    }
}

#[test]
fn a_held_landing_promises_the_waiting_gate_only_when_its_stop_was_recorded() {
    isolated(
        "landing_transport::a_held_landing_promises_the_waiting_gate_only_when_its_stop_was_recorded",
        |sandbox| {
            // The stop persists: its typed waiting gate is what the owner
            // sweep reads, so the hold may promise the re-observation.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, STATUS_READ, TLS, true);

                let (outcome, _) = land(&host);

                let held = outcome.expect_err("an unreachable forge holds the landing");
                let message = held.to_string();
                assert!(
                    matches!(
                        held,
                        OrbitError::DeliveryRefused {
                            refusal: DeliveryRefusal::ForgeObservationUnavailable,
                            ..
                        }
                    ) && message.contains("owner waiting-gate sweep will re-observe the forge")
                        && !message.contains("no stop or waiting gate was recorded"),
                    "{message}"
                );
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }]
                );
                let evidence = host.updates.lock().unwrap()[0].evidence.clone();
                let LandingStopEvidence::OwnerRefusal(refusal) =
                    LandingStopEvidence::parse(&evidence)
                else {
                    panic!("the hold records an owner landing refusal: {evidence}");
                };
                assert_eq!(
                    refusal.waiting_gate,
                    Some(LandingWaitGate::ForgeObservationUnavailable),
                    "{evidence}"
                );
                assert!(mutations(&fx).is_empty(), "nothing merged");
            });

            // The stop write loses to the same lock: no stopped attempt or
            // typed gate exists, so the hold names the owner outbox and the
            // explicit retry instead, keeps the candidate and merges nothing.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, STATUS_READ, TLS, true);
                host.fail_next_stop_with(task_store_busy());

                let (outcome, _) = land(&host);

                let held = outcome.expect_err("the unrecorded stop still holds the landing");
                let message = held.to_string();
                assert!(
                    matches!(
                        held,
                        OrbitError::DeliveryRefused {
                            refusal: DeliveryRefusal::ForgeObservationUnavailable,
                            ..
                        }
                    ) && message.contains("the candidate stays in review")
                        && message.contains("no stop or waiting gate was recorded")
                        && message.contains("owner's landing outbox reopens the handoff")
                        && message.contains("`orbit task retry-handoff`")
                        && !message.contains("will re-observe the forge"),
                    "{message}"
                );
                assert!(steps(&host).is_empty(), "no stop was recorded");
                assert!(mutations(&fx).is_empty(), "nothing merged");
            });
        },
    );
}

#[test]
fn owner_landing_retries_transport_failures_and_never_leaves_a_failed_run_dispatched() {
    isolated(
        "landing_transport::owner_landing_retries_transport_failures_and_never_leaves_a_failed_run_dispatched",
        |sandbox| {
            // One transport failure on the status read before any write: the
            // same handoff is read again after one backoff and lands.
            for stderr in [TLS, RESET] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = faulty_landing(row, STATUS_READ, stderr, false);

                    let (outcome, waits) = land(&host);

                    let landed = outcome.unwrap_or_else(|error| panic!("{stderr}: {error}"));
                    assert_eq!(landed["phase"], "landed", "{stderr}");
                    assert!(fx.forge.join("fault-hit").exists(), "{stderr}");
                    assert_eq!(waits, [20], "{stderr}: one bounded backoff");
                    assert_eq!(mutations(&fx), "merge\n", "{stderr}: one merge");
                    assert_eq!(steps(&host), landed_steps(), "{stderr}: no stop recorded");
                });
            }

            // A provider that stays down: a bounded number of reads, then a
            // durable stop naming the error, and no merge.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, STATUS_READ, TLS, true);

                let (outcome, waits) = land(&host);

                let error = outcome.expect_err("an unrecovered provider stops the landing");
                assert_eq!(calls(&fx, STATUS_READ), 3, "three passes, no more");
                assert_eq!(waits, [20, 60]);
                assert!(mutations(&fx).is_empty());
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }]
                );
                let evidence = host.updates.lock().unwrap()[0].evidence.clone();
                assert!(
                    evidence.contains("after 3 tries")
                        && evidence.contains("TLS handshake timeout"),
                    "the stop names the provider error: {evidence}"
                );
                assert!(
                    error.to_string().contains("TLS handshake timeout"),
                    "{error}"
                );
            });

            // A permanent refusal is not retried, and still settles the attempt.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, STATUS_READ, BAD_CREDENTIALS, true);

                let (outcome, waits) = land(&host);

                outcome.expect_err("a credential refusal stops the landing");
                assert_eq!(
                    calls(&fx, STATUS_READ),
                    1,
                    "no retry of a permanent refusal"
                );
                assert!(waits.is_empty());
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }]
                );
                let evidence = host.updates.lock().unwrap()[0].evidence.clone();
                assert!(evidence.contains("Bad credentials"), "{evidence}");
            });

            // A transport failure on the merge request itself may have been
            // applied: the run neither resends it nor stops past the intent.
            // The next attempt reconciles the intent before it merges.
            in_fresh_row(sandbox, |row| {
                let (fx, mut host) = faulty_landing(row, MERGE_WRITE, TLS, false);

                let (outcome, waits) = land(&host);

                outcome.expect_err("an unconfirmed merge fails the run");
                assert_eq!(calls(&fx, MERGE_WRITE), 1, "the merge is sent once");
                assert!(waits.is_empty(), "a write is never retried blindly");
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::PublishIntent {
                        intent_id: INTENT.into()
                    }],
                    "the intent stays unresolved for reconciliation"
                );

                host.updates.lock().unwrap().clear();
                host.context.unresolved_merge_intent = Some(INTENT.into());
                let (outcome, _) = land(&host);

                assert_eq!(outcome.expect("the provider recovered")["phase"], "landed");
                let mut reconciled = vec![HandoffLandingStep::ResolveIntent {
                    intent_id: INTENT.into(),
                    merged: false,
                }];
                reconciled.extend(landed_steps());
                assert_eq!(steps(&host), reconciled, "reconciled before merging again");
                assert_eq!(mutations(&fx), "merge\n");
            });
        },
    );
}

/// [ORB-21765] A merge the provider refuses because the base moved (HTTP 405,
/// base modified) was never applied. The run resolves its intent as unmerged
/// and asks again on fresh evidence, as `pr_complete` does, under the same
/// attempt ceiling.
#[test]
fn owner_landing_retries_a_base_modified_merge_refusal_on_fresh_evidence() {
    isolated(
        "landing_transport::owner_landing_retries_a_base_modified_merge_refusal_on_fresh_evidence",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, MERGE_WRITE, BASE_MODIFIED_405, false);

                let (outcome, waits) = land(&host);

                let landed = outcome
                    .unwrap_or_else(|error| panic!("a base-modified refusal is retried: {error}"));
                assert_eq!(landed["phase"], "landed");
                assert_eq!(
                    calls(&fx, MERGE_WRITE),
                    2,
                    "one refused merge, then the landing merge"
                );
                assert_eq!(waits, [30], "one normal check poll before asking again");
                assert_eq!(mutations(&fx), "merge\n", "only the accepted merge lands");
                assert_eq!(
                    steps(&host),
                    [
                        HandoffLandingStep::PublishIntent {
                            intent_id: INTENT.into()
                        },
                        HandoffLandingStep::ResolveIntent {
                            intent_id: INTENT.into(),
                            merged: false,
                        },
                        HandoffLandingStep::PublishIntent {
                            intent_id: RETRY_INTENT.into()
                        },
                        HandoffLandingStep::ResolveIntent {
                            intent_id: RETRY_INTENT.into(),
                            merged: true,
                        },
                        HandoffLandingStep::Complete,
                    ],
                    "the refused intent is resolved as unmerged before the retry publishes its own"
                );
            });

            // Every request is refused: the attempt ceiling stops the landing
            // after three refused merges, each intent resolved and none merged.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, MERGE_WRITE, BASE_MODIFIED_405, true);

                let (outcome, waits) = land(&host);

                outcome.expect_err("the attempt ceiling stops a persistent base race");
                assert_eq!(
                    calls(&fx, MERGE_WRITE),
                    3,
                    "three requests, then the ceiling"
                );
                assert_eq!(waits, [30, 30], "a poll between refused requests only");
                assert!(mutations(&fx).is_empty(), "no merge landed");
                let recorded = steps(&host);
                assert_eq!(
                    recorded.last(),
                    Some(&HandoffLandingStep::Stop { repairable: false }),
                    "the ceiling records a stop"
                );
                let stop = host
                    .updates
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .evidence
                    .clone();
                assert!(stop.contains("Base branch was modified"), "{stop}");
                let resolved = recorded
                    .iter()
                    .filter(|step| {
                        matches!(
                            step,
                            HandoffLandingStep::ResolveIntent { merged: false, .. }
                        )
                    })
                    .count();
                assert_eq!(
                    resolved, 3,
                    "every refused intent is resolved before the stop"
                );
            });

            // A 10-second budget runs out during the retry wait after the
            // first base-modified refusal resolved its intent. The next loop
            // pass hits ensure_within_deadline before reading another status,
            // and must not blame owed checks that already passed on this head.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, MERGE_WRITE, BASE_MODIFIED_405, false);
                assert!(
                    !host.context.owed_hosted_checks.is_empty(),
                    "the fixture owes a hosted check that already passed on the pinned head"
                );
                let configured_owed = host.context.owed_hosted_checks.clone();
                let (outcome, waits) = orbit_engine::test_support::with_prerequisite_clock(
                    || 1_000_000,
                    |_, _| {},
                    || land_with_wait(&host, 10, |_| {}),
                );

                let error = outcome.expect_err("the exhausted retry wait stops the landing");
                let message = error.to_string();
                assert_eq!(waits, [10], "default 30s poll capped to remaining 10s");
                assert_eq!(calls(&fx, MERGE_WRITE), 1, "no second merge request");
                assert!(mutations(&fx).is_empty(), "no merge landed");
                assert!(
                    message.contains("did not reach a merged state within 10s"),
                    "{message}"
                );
                assert!(
                    !message.contains("owed hosted checks not yet passed"),
                    "{message}"
                );
                for check in &configured_owed {
                    assert!(
                        !message.contains(check),
                        "passed owed check {check:?} blamed in error: {message}"
                    );
                }
                assert_eq!(
                    steps(&host),
                    [
                        HandoffLandingStep::PublishIntent {
                            intent_id: INTENT.into()
                        },
                        HandoffLandingStep::ResolveIntent {
                            intent_id: INTENT.into(),
                            merged: false,
                        },
                        HandoffLandingStep::Stop { repairable: false },
                    ],
                    "resolved-unmerged intent followed by Stop"
                );
                let stop_raw = host.updates.lock().unwrap()[2].evidence.clone();
                let stop: Value = serde_json::from_str(&stop_raw).expect("valid stop json");
                let reason = stop["reason"]["value"].as_str().unwrap_or_default();
                assert!(
                    reason.contains("did not reach a merged state within 10s"),
                    "{reason}"
                );
                assert!(
                    !reason.contains("owed hosted checks not yet passed"),
                    "{reason}"
                );
                for check in &configured_owed {
                    assert!(
                        !reason.contains(check),
                        "passed owed check {check:?} blamed in stop reason: {reason}"
                    );
                }
                let owner_owed: Vec<&str> = stop["owner_owed"]["items"]
                    .as_array()
                    .expect("owner_owed items")
                    .iter()
                    .filter_map(|item| item["value"].as_str())
                    .collect();
                let expected_owed: Vec<&str> = configured_owed.iter().map(String::as_str).collect();
                assert_eq!(
                    owner_owed, expected_owed,
                    "structured owner_owed inventory still lists every configured check"
                );
            });
        },
    );
}

/// When the loop hits `ensure_within_deadline` after observing a mix of passed
/// and still-waiting owed checks on the same head, the outstanding-check
/// clause names only the still-waiting check while the structured `owner_owed`
/// inventory still lists every configured check.
#[test]
fn loop_deadline_names_only_waiting_owed_checks() {
    isolated(
        "landing_transport::loop_deadline_names_only_waiting_owed_checks",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, mut host) = faulty_landing(row, "unused-fault", TLS, false);
                host.context.owed_hosted_checks = vec!["test".into(), "optional".into()];
                fx.script_checks(&["optional_pending"]);

                let (outcome, waits) = orbit_engine::test_support::with_prerequisite_clock(
                    || 1_000_000,
                    |_, _| {},
                    || land_with_wait(&host, 10, |_| {}),
                );

                let error = outcome.expect_err("the exhausted wait stops the landing");
                let message = error.to_string();
                assert_eq!(waits, [10], "default 30s poll capped to remaining 10s");
                assert!(mutations(&fx).is_empty(), "no merge request was sent");
                assert!(
                    message.contains("did not reach a merged state within 10s"),
                    "{message}"
                );
                assert!(
                    message.contains("owed hosted checks not yet passed: optional)"),
                    "{message}"
                );
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }],
                    "deadline stop recorded without a merge intent"
                );
                let stop_raw = host.updates.lock().unwrap()[0].evidence.clone();
                let stop: Value = serde_json::from_str(&stop_raw).expect("valid stop json");
                let reason = stop["reason"]["value"].as_str().unwrap_or_default();
                assert!(
                    reason.contains("owed hosted checks not yet passed: optional)"),
                    "{reason}"
                );
                let owner_owed: Vec<&str> = stop["owner_owed"]["items"]
                    .as_array()
                    .expect("owner_owed items")
                    .iter()
                    .filter_map(|item| item["value"].as_str())
                    .collect();
                assert_eq!(
                    owner_owed,
                    vec!["test", "optional"],
                    "structured owner_owed inventory still lists every configured check"
                );
            });
        },
    );
}

/// An accepted merge whose request ran past the landing deadline is confirmed
/// before any stop. A stop recorded while the merge intent is open is refused
/// by the store, which would fail a merge GitHub accepted and completed.
/// Runs a 10s landing whose merge request reports a clock a minute past the
/// deadline, as a slow request does, and returns the landing's outcome.
fn land_when_merge_runs_past_the_deadline(host: &AcceptedLanding) -> Result<Value, OrbitError> {
    let start = 1_000_000_u64;
    let clock = Arc::new(AtomicU64::new(start));
    let sent = Arc::clone(&clock);
    host.before_merge(move || sent.store(start + 60_000, Ordering::SeqCst));
    let read = Arc::clone(&clock);
    orbit_engine::test_support::with_prerequisite_clock(
        move || read.load(Ordering::SeqCst),
        |_, _| {},
        || land_with_wait(host, 10, |_| {}).0,
    )
}

#[test]
fn an_accepted_merge_crossing_the_deadline_is_confirmed_before_stop() {
    isolated(
        "landing_transport::an_accepted_merge_crossing_the_deadline_is_confirmed_before_stop",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, "unused-fault", TLS, false);

                let landed = land_when_merge_runs_past_the_deadline(&host)
                    .unwrap_or_else(|error| panic!("accepted merge: {error}"));

                assert_eq!(landed["phase"], "landed", "{landed}");
                assert_eq!(calls(&fx, MERGE_WRITE), 1, "merged once");
                assert_eq!(mutations(&fx), "merge\n");
                assert_eq!(
                    steps(&host),
                    landed_steps(),
                    "the confirmed merge resolves its intent; no stop is recorded"
                );
            });

            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, "unused-fault", TLS, false);
                // Accepted, yet the pull request still reads open: the intent
                // resolves as unmerged, so the timeout stop can be recorded.
                fs::write(fx.forge.join("accepted-unread"), "unread").unwrap();

                let error = land_when_merge_runs_past_the_deadline(&host)
                    .expect_err("an unread merge does not complete");

                assert!(
                    error
                        .to_string()
                        .contains("did not reach a merged state within 10s"),
                    "{error}"
                );
                assert!(
                    !error
                        .to_string()
                        .contains("owed hosted checks not yet passed"),
                    "{error}"
                );
                assert_eq!(calls(&fx, MERGE_WRITE), 1, "never resent");
                assert_eq!(
                    steps(&host),
                    [
                        HandoffLandingStep::PublishIntent {
                            intent_id: INTENT.into()
                        },
                        HandoffLandingStep::ResolveIntent {
                            intent_id: INTENT.into(),
                            merged: false,
                        },
                        HandoffLandingStep::Stop { repairable: false },
                    ],
                    "the intent resolves before the stop"
                );
                let resolved = host.updates.lock().unwrap()[1].evidence.clone();
                assert!(resolved.contains("landing deadline"), "{resolved}");
                let stopped = host.updates.lock().unwrap()[2].evidence.clone();
                assert!(
                    !stopped.contains("owed hosted checks not yet passed"),
                    "{stopped}"
                );
            });
        },
    );
}

/// `request_merge` is entered only after every owed hosted check has
/// reported an explicit success on the pinned head. A deadline that
/// crosses while `resolve_permitted_merge` runs must therefore stop the
/// landing without claiming those passed checks are still owed. The
/// prerequisite clock crosses the deadline once the capabilities read
/// has been issued, so the next `deadline_passed` check in
/// `request_merge` is the one that fires.
#[test]
fn request_merge_deadline_timeout_does_not_report_passed_owed_checks() {
    isolated(
        "landing_transport::request_merge_deadline_timeout_does_not_report_passed_owed_checks",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, "unused-fault", TLS, false);
                assert!(
                    !host.context.owed_hosted_checks.is_empty(),
                    "the fixture owes a hosted check that reports success on the pinned head"
                );
                let start = 1_000_000_u64;
                let calls_path = fx.forge.join("calls");
                let outcome = orbit_engine::test_support::with_prerequisite_clock(
                    move || {
                        let issued = fs::read_to_string(&calls_path).unwrap_or_default();
                        if issued.contains("autoMergeAllowed")
                            || issued.contains("squashMergeAllowed")
                        {
                            start + 60_000
                        } else {
                            start
                        }
                    },
                    |_, _| {},
                    || land_with_wait(&host, 10, |_| {}).0,
                );

                let error = outcome.expect_err("the request_merge deadline stops the landing");
                assert!(
                    calls(&fx, "autoMergeAllowed") + calls(&fx, "squashMergeAllowed") >= 1,
                    "the deadline crossed after resolve_permitted_merge read capabilities"
                );
                assert!(
                    error
                        .to_string()
                        .contains("did not reach a merged state within 10s"),
                    "{error}"
                );
                assert!(
                    !error
                        .to_string()
                        .contains("owed hosted checks not yet passed"),
                    "{error}"
                );
                assert!(mutations(&fx).is_empty(), "no merge request was sent");
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }],
                    "no merge intent was published before the deadline stop"
                );
                let stopped = host.updates.lock().unwrap()[0].evidence.clone();
                assert!(
                    stopped.contains("did not reach a merged state within 10s"),
                    "{stopped}"
                );
                assert!(
                    !stopped.contains("owed hosted checks not yet passed"),
                    "{stopped}"
                );
            });
        },
    );
}

/// [ORB-27445] `gh` reports a GraphQL read the host could not dial as
/// `network is unreachable`. That is a transient observation failure, as a
/// TLS handshake timeout is: a one-shot failure recovers within completion,
/// a persistent one holds before any mutation as a resumable observation, and
/// an exhausted budget holds it as a forge observation hold. None fails the
/// completion permanently.
#[test]
fn completion_retries_and_holds_a_network_unreachable_graphql_read() {
    isolated(
        "landing_transport::completion_retries_and_holds_a_network_unreachable_graphql_read",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host) = setup(row, NEW);
                fs::write(fx.forge.join("base-applied"), "current").unwrap();
                fs::write(fx.forge.join("fault-match"), "autoMergeAllowed").unwrap();
                fs::write(fx.forge.join("fault-stderr"), UNREACHABLE).unwrap();

                let completed = action(&host, "pr_complete", &fx.complete_input())
                    .expect("a one-shot unreachable read recovers within completion");

                assert!(fx.forge.join("fault-hit").exists());
                assert_eq!(
                    calls(&fx, "autoMergeAllowed"),
                    2,
                    "the failed read is retried once"
                );
                assert_eq!(completed["merge"]["merged"], true);
                assert_eq!(host.status(TASK_ID), TaskStatus::Done);
                assert_eq!(mutations(&fx), "merge\n", "one merge and no branch update");
            });

            for expired_budget in [false, true] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = setup(row, NEW);
                    fs::write(fx.forge.join("base-applied"), "current").unwrap();
                    fs::write(fx.forge.join("fault-match"), "autoMergeAllowed").unwrap();
                    fs::write(fx.forge.join("fault-stderr"), UNREACHABLE).unwrap();
                    fs::write(fx.forge.join("fault-repeat"), "repeat").unwrap();
                    let mut input = fx.complete_input();
                    input["auto_fix"] = json!(true);
                    input["max_wait_seconds"] = json!(600);
                    let hit = fx.forge.join("fault-hit");

                    let outcome = orbit_engine::test_support::with_prerequisite_clock(
                        move || {
                            let now = u64::try_from(
                                std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .unwrap()
                                    .as_millis(),
                            )
                            .unwrap();
                            // An exhausted budget runs out while the failed read is outstanding.
                            if expired_budget && hit.exists() {
                                now + 601_000
                            } else {
                                now
                            }
                        },
                        |_, _| {},
                        || action(&host, "pr_complete", &input),
                    );
                    let error = outcome.expect_err("a persistent unreachable read holds");

                    assert_eq!(
                        fx.forge_state("fault-seen").as_deref(),
                        Some("3"),
                        "three attempts before the hold"
                    );
                    if expired_budget {
                        assert!(
                            matches!(
                                error,
                                OrbitError::DeliveryRefused {
                                    refusal: orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                                    ..
                                }
                            ),
                            "an exhausted budget holds the forge observation: {error}"
                        );
                    } else {
                        let failure = error.to_string();
                        assert!(
                            failure.contains("completion_observation_unavailable:")
                                && failure.contains("network is unreachable"),
                            "a resumable observation hold names the provider error: {failure}"
                        );
                    }
                    assert!(
                        mutations(&fx).is_empty(),
                        "no merge or base update before the hold"
                    );
                });
            }
        },
    );
}
