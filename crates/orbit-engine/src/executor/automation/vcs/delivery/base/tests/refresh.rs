//! Expired deadlines on skipped base-update reservations do not abort retries.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::{HandoffCandidate, HandoffDelivery};
use orbit_types::workflow::{
    DeliveryRefusal, PR_BASE_UPDATE_RESERVED_EVENT, PrBaseUpdateReservation,
};
use serde_json::{Value, json};
use std::path::Path;

use crate::executor::automation::vcs::delivery::base::refresh::{
    BaseRefreshOwner, RefreshStep, recover,
};
use crate::executor::automation::vcs::operations::completion_deadline::with_prerequisite_clock;
use crate::executor::automation::vcs::pr::PullRequestStatus;
use crate::impl_test_host;

const REPO: &str = "owner/repo";

const PR_NUMBER: u64 = 42;

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const BASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

const TREE: &str = "cccccccccccccccccccccccccccccccccccccccc";

const NOW_MS: u64 = 1_800_000_000_000;

struct HistoryHost {
    history: Vec<TaskHistoryEntry>,
}

impl_test_host! { impl HostEnvironment for HistoryHost {} }

impl_test_host! { impl RuntimeHostRunSettings for HistoryHost {} }

impl_test_host! { impl ReviewGate for HistoryHost {} }

impl_test_host! {
    impl RunLifecycle for HistoryHost {
        fn get_task_history(&self, _task_id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            Ok(self.history.clone())
        }
    }
}

fn candidate() -> HandoffCandidate {
    HandoffCandidate {
        repository: REPO.into(),
        source_branch: "task/example".into(),
        base_branch: "agent-main".into(),
        landing_branch: "agent-main".into(),
        candidate: SourceRevision {
            commit: HEAD.into(),
            tree: TREE.into(),
        },
        base: SourceRevision {
            commit: BASE.into(),
            tree: TREE.into(),
        },
        delivery: HandoffDelivery::PullRequest { number: PR_NUMBER },
    }
}

fn reservation_history(cause: &str, deadline_ms: u64) -> Vec<TaskHistoryEntry> {
    let reservation = PrBaseUpdateReservation {
        execution: "handoff-1".into(),
        repository: REPO.into(),
        pr_number: PR_NUMBER.to_string(),
        head_sha: HEAD.into(),
        head_branch: "task/example".into(),
        base_branch: "agent-main".into(),
        base_sha: BASE.into(),
        deadline_ms,
        evidence: json!({ "cause": cause }),
    };
    vec![TaskHistoryEntry {
        actor: None,
        at: Utc::now(),
        by: "system".into(),
        event: PR_BASE_UPDATE_RESERVED_EVENT.into(),
        note: Some(serde_json::to_string(&reservation).expect("serialize reservation")),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    }]
}

fn run_recover(cause: &str, prior_deadline_ms: u64) -> Result<RefreshStep, OrbitError> {
    let status = json!({
        "number": PR_NUMBER,
        "state": "OPEN",
        "headRefOid": HEAD,
        "headRefName": "task/example",
        "baseRefName": "agent-main"
    });
    run_recover_on(cause, prior_deadline_ms, status, false)
}

fn run_recover_on(
    cause: &str,
    prior_deadline_ms: u64,
    pull_request: Value,
    diagnose: bool,
) -> Result<RefreshStep, OrbitError> {
    let host = HistoryHost {
        history: reservation_history(cause, prior_deadline_ms),
    };
    let candidate = candidate();
    let tasks = vec!["ORB-1".to_string()];
    let status = PullRequestStatus::from_status_response(&json!({ "pull_request": pull_request }));
    with_prerequisite_clock(
        || NOW_MS,
        |_, _| {},
        || {
            recover(
                &host,
                BaseRefreshOwner {
                    workspace: Path::new("/not-a-checkout"),
                    tasks: &tasks,
                    execution: "handoff-2",
                    candidate: &candidate,
                    handoff_id: Some("handoff-2"),
                    on_branch_update: None,
                },
                &status,
                NOW_MS + 60_000,
                diagnose,
            )
        },
    )
}

#[test]
fn expired_skipped_reservation_returns_none_and_non_skipped_expires() {
    let expired = NOW_MS - 1_000;
    for cause in ["inherited", "auto_fix_landed"] {
        let step = run_recover(cause, expired)
            .unwrap_or_else(|error| panic!("{cause} should ignore expired deadline: {error:?}"));
        assert!(
            matches!(step, RefreshStep::None),
            "{cause} should return RefreshStep::None"
        );
    }

    let err = match run_recover("absent_emission", expired) {
        Ok(_) => panic!("non-skipped expired reservation must fail"),
        Err(error) => error,
    };
    assert!(
        matches!(
            err,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::CompletionBudgetExpired,
                ..
            }
        ),
        "expected CompletionBudgetExpired, got {err:?}"
    );
}

/// A reservation that manages its own retries is not a missing one: diagnosing
/// an absent check is for a pull request that has no reservation at all. The
/// host here answers no provider call, so reading emission evidence would fail.
#[test]
fn a_skipped_reservation_is_never_diagnosed_as_an_absent_check() {
    for cause in ["base_inherited_refresh", "inherited", "auto_fix_landed"] {
        for review in ["REVIEW_REQUIRED", "APPROVED"] {
            let blocked = json!({
                "number": PR_NUMBER,
                "state": "OPEN",
                "headRefOid": HEAD,
                "headRefName": "task/example",
                "baseRefName": "agent-main",
                "mergeStateStatus": "BLOCKED",
                "reviewDecision": review,
                "statusCheckRollup": [{
                    "__typename": "CheckRun",
                    "name": "ci",
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS"
                }]
            });
            let step = run_recover_on(cause, NOW_MS + 60_000, blocked, true)
                .unwrap_or_else(|error| panic!("{cause}, {review}: {error:?}"));
            assert!(matches!(step, RefreshStep::None), "{cause}, {review}");
        }
    }
}
