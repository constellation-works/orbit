//! The owner's landing of an accepted handoff when GitHub quota runs out,
//! through the real provider adapter and the host's quota guard.
//!
//! Exhausted quota says nothing about the candidate. A merge the guard refused
//! before dispatch was never sent: its intent resolves as unmerged and the run
//! holds on the forge-observation waiting gate, which clears only once reads
//! are admitted again. A rate-limited status read holds the same way. A merge
//! that may have reached GitHub keeps its intent open, and the next attempt
//! reconciles it against the pull request before any later write.

use orbit_engine::landing_wait_gate_cleared;
use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore};
use orbit_types::workflow::DeliveryRefusal;
use orbit_types::workflow::handoff::{LandingStopEvidence, LandingWaitGate};

use super::*;

const GRAPHQL_RATE_LIMIT: &str = "GraphQL: API rate limit already exceeded for user ID 270255973.";

const REST_RATE_LIMIT: &str = "gh: API rate limit exceeded for user ID 270255973. (HTTP 403)";

const NOT_FOUND: &str = "gh: Not Found (HTTP 404)";

/// GitHub's executor fault on the rollup query, which the status read answers
/// from the REST check endpoints.
const EXECUTOR_FAULT: &str = "GraphQL: Something went wrong while executing your query. \
                              Please include `ABCD:1234` when reporting this issue.";

/// Core calls left before the delivery reserve: the host keeps this many for
/// the mutation and the read that confirms it.
const RESERVE: u64 = 100;

fn now() -> u64 {
    u64::try_from(Utc::now().timestamp()).unwrap()
}

/// What GitHub's free `rate_limit` endpoint reports for this credential.
fn quota_capacity(fx: &Fixture, reset: u64, core: u64, graphql: u64) {
    fs::write(
        fx.forge.join("merge-quota-limit"),
        json!({"resources": {
            "core": {"limit": 5000, "remaining": core, "reset": reset},
            "graphql": {"limit": 5000, "remaining": graphql, "reset": reset},
        }})
        .to_string(),
    )
    .unwrap();
}

/// Exhaust `resources` for this host's credential until `reset`, as an
/// independent consumer's rate-limited answer would.
fn exhaust(store: &GithubQuotaStore, resources: &[&str], now: u64, reset: u64) {
    let account = github_quota::inherited_account_key(&orbit_common::Env::capture());
    for resource in resources {
        store.record_throttle(
            &GithubQuotaPolicy::default(),
            &account,
            resource,
            &orbit_common::ProviderReadThrottle {
                reset_epoch_seconds: Some(reset),
                ..Default::default()
            },
            now,
        );
    }
}

fn guarded<T>(store: &GithubQuotaStore, body: impl FnOnce() -> T) -> T {
    github_quota::with_scoped_guard(store.clone(), GithubQuotaPolicy::default(), body)
}

fn gate_cleared(host: &AcceptedLanding) -> bool {
    landing_wait_gate_cleared(
        host,
        &host.context,
        LandingWaitGate::ForgeObservationUnavailable,
    )
    .unwrap_or_else(|error| panic!("the gate observation is read-only: {error}"))
}

fn assert_quota_held(error: &OrbitError, host: &AcceptedLanding, quota: &str) {
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                ..
            }
        ),
        "quota exhaustion holds the run instead of failing it: {error}"
    );
    let message = error.to_string();
    assert!(
        message.contains(&format!("GitHub {quota} quota is exhausted"))
            && message.contains("no merge request reached GitHub")
            && !message.contains("the landing run failed"),
        "{message}"
    );
    let evidence = host
        .updates
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .evidence
        .clone();
    let LandingStopEvidence::OwnerRefusal(refusal) = LandingStopEvidence::parse(&evidence) else {
        panic!("the hold records an owner landing refusal: {evidence}");
    };
    assert_eq!(
        refusal.waiting_gate,
        Some(LandingWaitGate::ForgeObservationUnavailable),
        "the owner sweep resumes the held candidate: {evidence}"
    );
    assert!(!refusal.repairable, "{evidence}");
    assert_eq!(
        refusal.accepted["candidate"]["value"].as_str(),
        Some(host.context.candidate.candidate.commit.as_str()),
        "the reviewed candidate is preserved: {evidence}"
    );
}

#[test]
fn a_locally_refused_merge_holds_until_quota_returns_then_merges_the_reviewed_head_once() {
    isolated(
        "landing_transport::quota::a_locally_refused_merge_holds_until_quota_returns_then_merges_the_reviewed_head_once",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, "unused-fault", TLS, false);
                let (now, reset) = (now(), now() + 300);
                quota_capacity(&fx, reset, 4000, 4000);
                let held = GithubQuotaStore::new(fx.forge.join("quota-held"));
                // Another consumer exhausts the credential's core quota after
                // every status, check and capability read admitted this merge.
                let exhausted = held.clone();
                host.before_merge(move || {
                    exhaust(&exhausted, &[github_quota::RESOURCE_CORE], now, reset);
                });

                let (outcome, waits) = guarded(&held, || land(&host));

                let error = outcome.expect_err("an unsent merge holds the landing");
                assert!(waits.is_empty(), "no in-run retry: {waits:?}");
                assert_quota_held(&error, &host, "`core` API");
                assert_eq!(calls(&fx, MERGE_WRITE), 0, "the guard sent no merge");
                assert!(mutations(&fx).is_empty());
                assert!(!fx.forge.join("merged").exists());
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
                    "the unsent intent is discharged before the held stop"
                );
                let resolved = host.updates.lock().unwrap()[1].evidence.clone();
                assert!(resolved.contains("merge_unsent"), "{resolved}");

                // The owner sweep does not wake the attempt while the quota
                // stays exhausted.
                assert!(!guarded(&held, || gate_cleared(&host)));
                assert_eq!(calls(&fx, MERGE_WRITE), 0);

                // Capacity returns. The gate clears, and the next attempt
                // rechecks the pinned head before its single merge.
                let restored = GithubQuotaStore::new(fx.forge.join("quota-restored"));
                assert!(guarded(&restored, || gate_cleared(&host)));
                let reads = calls(&fx, STATUS_READ);
                host.updates.lock().unwrap().clear();

                let (outcome, _) = guarded(&restored, || land(&host));

                let landed = outcome.unwrap_or_else(|error| panic!("capacity restored: {error}"));
                assert_eq!(landed["phase"], "landed");
                assert!(calls(&fx, STATUS_READ) > reads, "the head was rechecked");
                assert_eq!(mutations(&fx), "merge\n", "merged once");
                assert_eq!(calls(&fx, MERGE_WRITE), 1);
                let merge = fs::read_to_string(fx.forge.join("calls"))
                    .unwrap()
                    .lines()
                    .find(|call| call.contains(MERGE_WRITE))
                    .unwrap()
                    .to_string();
                assert!(
                    merge.contains(&format!("sha={}", fx.candidate)),
                    "the merge is leased to the reviewed head: {merge}"
                );
                assert_eq!(steps(&host), landed_steps());
            });
        },
    );
}

#[test]
fn a_rate_limited_status_read_holds_and_a_permanent_failure_still_fails() {
    isolated(
        "landing_transport::quota::a_rate_limited_status_read_holds_and_a_permanent_failure_still_fails",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, STATUS_READ, GRAPHQL_RATE_LIMIT, true);

                let (outcome, waits) = land(&host);

                let error = outcome.expect_err("a rate-limited status read holds");
                assert!(waits.is_empty(), "no transport backoff: {waits:?}");
                // GitHub's GraphQL answer names the account, not the resource.
                assert_quota_held(&error, &host, "API");
                assert!(error.to_string().contains(GRAPHQL_RATE_LIMIT), "{error}");
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }]
                );
                assert_eq!(calls(&fx, MERGE_WRITE), 0);
                assert!(mutations(&fx).is_empty());

                // Still rate-limited: the gate stays closed.
                assert!(!gate_cleared(&host));

                fs::remove_file(fx.forge.join("fault-match")).unwrap();
                assert!(gate_cleared(&host));
                host.updates.lock().unwrap().clear();

                let (outcome, _) = land(&host);

                assert_eq!(outcome.expect("capacity restored")["phase"], "landed");
                assert_eq!(mutations(&fx), "merge\n");
                assert_eq!(steps(&host), landed_steps());
            });

            in_fresh_row(sandbox, |row| {
                let (fx, host) = faulty_landing(row, STATUS_READ, NOT_FOUND, true);

                let (outcome, waits) = land(&host);

                let error = outcome.expect_err("a permanent refusal fails the landing");
                assert!(
                    !matches!(error, OrbitError::DeliveryRefused { .. }),
                    "a permanent failure is not held: {error}"
                );
                assert!(waits.is_empty());
                assert_eq!(calls(&fx, STATUS_READ), 1);
                assert_eq!(
                    steps(&host),
                    [HandoffLandingStep::Stop { repairable: false }]
                );
                let evidence = host.updates.lock().unwrap()[0].evidence.clone();
                assert!(
                    evidence.contains("the landing run failed") && evidence.contains("HTTP 404"),
                    "{evidence}"
                );
                assert!(
                    !matches!(
                        LandingStopEvidence::parse(&evidence),
                        LandingStopEvidence::OwnerRefusal(_)
                    ),
                    "no waiting gate: {evidence}"
                );
            });
        },
    );
}

/// Apply the squash GitHub would have applied for a merge whose answer was
/// lost: the base moves to the candidate's tree and the PR reads merged.
fn apply_merge_remotely(fx: &Fixture) {
    let remote = fs::read_to_string(fx.forge.join("remote")).unwrap();
    let remote = Path::new(remote.trim());
    let base = git(remote, &["rev-parse", &format!("refs/heads/{BASE}")]);
    let head = git(remote, &["rev-parse", &format!("refs/heads/{BRANCH}")]);
    let tree = git(remote, &["rev-parse", &format!("{head}^{{tree}}")]);
    let landed = git(
        remote,
        &[
            "-c",
            "user.name=Forge",
            "-c",
            "user.email=forge@example.invalid",
            "commit-tree",
            &tree,
            "-p",
            &base,
            "-m",
            "Squash PR 42",
        ],
    );
    git(
        remote,
        &["update-ref", &format!("refs/heads/{BASE}"), &landed, &base],
    );
    fs::write(fx.forge.join("merged"), format!("{landed}\n")).unwrap();
}

#[test]
fn a_possibly_sent_merge_is_reconciled_through_its_intent_and_never_sent_twice() {
    isolated(
        "landing_transport::quota::a_possibly_sent_merge_is_reconciled_through_its_intent_and_never_sent_twice",
        |sandbox| {
            for applied in [false, true] {
                in_fresh_row(sandbox, |row| {
                    // GitHub answered the merge itself with a rate limit: the
                    // request reached the provider, so it may have applied.
                    let (fx, mut host) = faulty_landing(row, MERGE_WRITE, REST_RATE_LIMIT, false);

                    let (outcome, waits) = land(&host);

                    let error = outcome.expect_err("an unconfirmed merge does not complete");
                    assert!(
                        !matches!(error, OrbitError::DeliveryRefused { .. }),
                        "a possibly sent merge is not proof of an unsent request: {error}"
                    );
                    assert!(waits.is_empty(), "a write is never retried blindly");
                    assert_eq!(calls(&fx, MERGE_WRITE), 1);
                    assert_eq!(
                        steps(&host),
                        [HandoffLandingStep::PublishIntent {
                            intent_id: INTENT.into()
                        }],
                        "the intent stays open for reconciliation"
                    );
                    if applied {
                        apply_merge_remotely(&fx);
                    }
                    host.updates.lock().unwrap().clear();
                    host.context.unresolved_merge_intent = Some(INTENT.into());

                    // While quota stays exhausted the reconciliation read is
                    // refused locally: nothing is resolved and nothing written.
                    let (now, reset) = (now(), now() + 300);
                    quota_capacity(&fx, reset, 4000, 4000);
                    let held = GithubQuotaStore::new(fx.forge.join("quota-held"));
                    exhaust(
                        &held,
                        &[github_quota::RESOURCE_CORE, github_quota::RESOURCE_GRAPHQL],
                        now,
                        reset,
                    );
                    let (outcome, _) = guarded(&held, || land(&host));
                    outcome.expect_err("an unreadable intent stays unresolved");
                    assert!(steps(&host).is_empty(), "{:?}", steps(&host));
                    assert_eq!(calls(&fx, MERGE_WRITE), 1);

                    let (outcome, _) = land(&host);

                    assert_eq!(outcome.expect("the intent reconciles")["phase"], "landed");
                    if applied {
                        assert_eq!(
                            calls(&fx, MERGE_WRITE),
                            1,
                            "the applied merge is not resent"
                        );
                        assert_eq!(
                            steps(&host),
                            [
                                HandoffLandingStep::ResolveIntent {
                                    intent_id: INTENT.into(),
                                    merged: true,
                                },
                                HandoffLandingStep::Complete,
                            ]
                        );
                    } else {
                        assert_eq!(calls(&fx, MERGE_WRITE), 2);
                        assert_eq!(mutations(&fx), "merge\n", "merged once");
                        let mut reconciled = vec![HandoffLandingStep::ResolveIntent {
                            intent_id: INTENT.into(),
                            merged: false,
                        }];
                        reconciled.extend(landed_steps());
                        assert_eq!(steps(&host), reconciled, "reconciled before the merge");
                    }
                });
            }
        },
    );
}

/// An accepted merge is confirmed even when Core sits at the delivery reserve
/// and the merged status read must fetch its check rollup over REST, with or
/// without a wait budget. The merge is sent once.
#[test]
fn an_accepted_merge_is_confirmed_at_the_delivery_reserve_through_the_rest_rollup() {
    isolated(
        "landing_transport::quota::an_accepted_merge_is_confirmed_at_the_delivery_reserve_through_the_rest_rollup",
        |sandbox| {
            for max_wait_seconds in [0, 120] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = faulty_landing(row, "prStatusRollup", EXECUTOR_FAULT, true);
                    fs::write(fx.forge.join("merged-omit-rollup"), "").unwrap();
                    let (now, reset) = (now(), now() + 300);
                    quota_capacity(&fx, reset, RESERVE, 4000);
                    let store = GithubQuotaStore::new(fx.forge.join("quota-reserve"));

                    let (outcome, _) =
                        guarded(&store, || land_with_wait(&host, max_wait_seconds, |_| {}));

                    let landed =
                        outcome.unwrap_or_else(|error| panic!("wait {max_wait_seconds}s: {error}"));
                    assert_eq!(landed["phase"], "landed", "{landed}");
                    assert_eq!(calls(&fx, MERGE_WRITE), 1, "merged once");
                    assert_eq!(mutations(&fx), "merge\n");
                    assert!(
                        calls(&fx, "prStatusRollup") > 0 && calls(&fx, "commits/") > 0,
                        "the confirmation took the REST rollup fallback"
                    );
                    assert_eq!(steps(&host), landed_steps());
                    let account =
                        github_quota::inherited_account_key(&orbit_common::Env::capture());
                    let core = store
                        .status(&GithubQuotaPolicy::default(), &account, now)
                        .resources
                        .into_iter()
                        .find(|resource| resource.resource == github_quota::RESOURCE_CORE)
                        .unwrap();
                    assert_eq!(core.refused.delivery_mutation, 0, "{core:?}");
                    assert!(core.calls.delivery_mutation >= 2, "{core:?}");
                });
            }
        },
    );
}

/// Only the confirmation of an accepted merge spends the reserve: an ordinary
/// status read before any merge request still stops at it, holds the landing
/// and sends nothing.
#[test]
fn an_ordinary_status_read_still_stops_at_the_delivery_reserve() {
    isolated(
        "landing_transport::quota::an_ordinary_status_read_still_stops_at_the_delivery_reserve",
        |sandbox| {
            for max_wait_seconds in [0, 120] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = faulty_landing(row, "prStatusRollup", EXECUTOR_FAULT, true);
                    fs::write(fx.forge.join("omit-rollup"), "").unwrap();
                    quota_capacity(&fx, now() + 300, RESERVE - 1, 4000);
                    let store = GithubQuotaStore::new(fx.forge.join("quota-reserve"));

                    let (outcome, _) =
                        guarded(&store, || land_with_wait(&host, max_wait_seconds, |_| {}));

                    let error = outcome.expect_err("an ordinary read stops at the reserve");
                    assert!(error.to_string().contains("delivery reserve"), "{error}");
                    assert_eq!(calls(&fx, MERGE_WRITE), 0, "wait {max_wait_seconds}s");
                    assert!(mutations(&fx).is_empty());
                    assert!(!fx.forge.join("merged").exists());
                });
            }
        },
    );
}
