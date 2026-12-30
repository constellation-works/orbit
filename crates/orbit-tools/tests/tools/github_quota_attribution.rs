//! Per-consumer GitHub quota attribution: an exhausted `core` bucket recorded
//! only per caller class could not say which call site spent it. The record
//! counts each admitted call under its class and request shape, reports the
//! calls GitHub counted that no guarded call on the host made, and keeps an
//! exhausted window's spend after the window ends.

use orbit_common::ProviderReadThrottle;
use orbit_exec::{EnvironmentMode, ExecRequest, StdinMode};
use orbit_tools::github_quota::GithubCaller::{Agent, Delivery, DeliveryMutation};
use orbit_tools::github_quota::{
    self, ConsumerCalls, FixtureGh, GithubQuotaPolicy, GithubQuotaStore, GithubResourceStatus,
    ObservedQuota, RESOURCE_CORE, RateLimitAnswer,
};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn known(core_remaining: u64, reset: u64) -> RateLimitAnswer {
    let observed = BTreeMap::from([(
        RESOURCE_CORE.to_string(),
        ObservedQuota {
            limit: 5000,
            remaining: core_remaining,
            reset_epoch_seconds: reset,
        },
    )]);
    RateLimitAnswer::Known(observed)
}

fn unknown() -> RateLimitAnswer {
    RateLimitAnswer::Unknown("not due".into())
}

fn core(store: &GithubQuotaStore, account: &str, at: u64) -> GithubResourceStatus {
    store
        .status(&GithubQuotaPolicy::default(), account, at)
        .resources
        .into_iter()
        .find(|resource| resource.resource == RESOURCE_CORE)
        .expect("core")
}

fn ranked(pairs: &[(&str, u64)]) -> Vec<ConsumerCalls> {
    pairs
        .iter()
        .map(|(consumer, calls)| ConsumerCalls {
            consumer: (*consumer).to_string(),
            calls: *calls,
        })
        .collect()
}

fn request(gh: &FixtureGh, args: &[&str]) -> ExecRequest {
    ExecRequest {
        program: gh.program(),
        args: args.iter().map(ToString::to_string).collect(),
        current_dir: None,
        timeout_ms: Some(10_000),
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::ClearAndSet(vec![
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ("GH_TOKEN".to_string(), "fixture-token".to_string()),
        ]),
        debug: false,
    }
}

/// Every guarded `gh` call is counted under its caller class and request
/// shape, so calls to one endpoint for different pull requests, runs and
/// commits add up to one consumer, ranked by spend.
#[test]
fn guarded_calls_are_attributed_to_their_caller_and_request_shape() {
    let (records, bin) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let gh = FixtureGh::create(bin.path(), false).unwrap();
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    let policy = GithubQuotaPolicy::default();
    let env = orbit_common::Env::capture();
    let calls: [(_, &[&str]); 6] = [
        (Delivery, &["api", "repos/{owner}/{repo}/pulls/11873"]),
        (Delivery, &["api", "repos/acme/widgets/pulls/11885"]),
        (
            Delivery,
            &[
                "api",
                "--jq",
                ".check_runs",
                "repos/{owner}/{repo}/commits/17fa395b5631e5e5647c88b1687d476c95b6a84b/check-runs?per_page=100",
            ],
        ),
        (
            Delivery,
            &[
                "api",
                "-X",
                "PUT",
                "repos/{owner}/{repo}/pulls/11876/merge",
                "-f",
                "merge_method=squash",
            ],
        ),
        (Agent, &["run", "view", "123", "--json", "jobs"]),
        (Agent, &["run", "view", "456"]),
    ];
    let account = github_quota::request_account_key(&env, &request(&gh, &["run", "view"]));
    let reset = now() + 1800;
    store.refresh_if_due(&policy, &account, now(), &|| known(4000, reset));
    github_quota::with_scoped_guard(store.clone(), policy, || {
        for (caller, args) in calls {
            let result = github_quota::run_gh_request(&env, caller, &request(&gh, args)).unwrap();
            assert!(result.success, "{args:?}: {}", result.stderr);
        }
    });

    let status = core(&store, &account, now());
    assert_eq!(
        status.consumers,
        ranked(&[
            ("agent run view", 2),
            ("delivery api GET repos/{owner}/{repo}/pulls/{n}", 2),
            (
                "delivery api GET repos/{owner}/{repo}/commits/{sha}/check-runs",
                1
            ),
            ("delivery api PUT repos/{owner}/{repo}/pulls/{n}/merge", 1),
        ])
    );
    assert_eq!((status.calls.delivery, status.calls.agent), (4, 2));
    // GitHub had counted 1,000 calls before any of these six were made here.
    assert_eq!(status.untracked_calls, Some(1000));
}

/// A window that ran the bucket out keeps its spend, by class and consumer,
/// after the reset starts a new window, until another window runs out.
#[test]
fn an_exhausted_windows_spend_survives_the_reset() {
    let records = TempDir::new().unwrap();
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    let policy = GithubQuotaPolicy::default();
    let (account, start) = ("github.com-test", now());
    let reset = start + 600;
    store.refresh_if_due(&policy, account, start, &|| known(4000, reset));
    let watcher = store.for_consumer("delivery api GET repos/{owner}/{repo}/pulls/{n}");
    for at in start..start + 3 {
        watcher
            .admit(&policy, account, Delivery, RESOURCE_CORE, at, &unknown)
            .unwrap();
    }
    store
        .for_consumer("agent run view")
        .admit(&policy, account, Agent, RESOURCE_CORE, start + 3, &unknown)
        .unwrap();
    let throttle = ProviderReadThrottle {
        retry_after_seconds: None,
        reset_epoch_seconds: Some(reset),
        resource: Some(RESOURCE_CORE.to_string()),
        principal: None,
        request_id: None,
        local_core_hold: None,
        local_cooldown: false,
    };
    store.record_throttle(&policy, account, RESOURCE_CORE, &throttle, start + 4);
    assert!(
        core(&store, account, start + 5)
            .last_exhausted_window
            .is_none(),
        "the exhausted window is still the current one"
    );

    // After the reset a new window counts from zero; the spent one is kept.
    store.refresh_if_due(&policy, account, reset + 1, &|| known(4990, reset + 3600));
    watcher
        .admit(
            &policy,
            account,
            Delivery,
            RESOURCE_CORE,
            reset + 2,
            &unknown,
        )
        .unwrap();
    let status = core(&store, account, reset + 3);
    assert_eq!(
        status.consumers,
        ranked(&[("delivery api GET repos/{owner}/{repo}/pulls/{n}", 1)])
    );
    let spent = status.last_exhausted_window.expect("exhausted window kept");
    assert!(!spent.estimated);
    assert_eq!((spent.calls.delivery, spent.calls.agent), (3, 1));
    assert_eq!(
        spent.consumers,
        ranked(&[
            ("delivery api GET repos/{owner}/{repo}/pulls/{n}", 3),
            ("agent run view", 1),
        ])
    );
    // GitHub reported the bucket empty: every call it counted but these four
    // came from outside this host's guard.
    assert_eq!(spent.untracked_calls, Some(4996));

    // A later window that never runs out leaves the exhausted one in place.
    store.refresh_if_due(&policy, account, reset + 3601, &|| {
        known(4990, reset + 7200)
    });
    let later = core(&store, account, reset + 3602);
    assert_eq!(
        later
            .last_exhausted_window
            .map(|window| window.calls.delivery),
        Some(3)
    );
}

#[test]
fn locally_depleted_window_keeps_estimated_spend_on_both_rollover_paths() {
    let records = TempDir::new().unwrap();
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    let policy = GithubQuotaPolicy::default();
    let (account, start) = ("github.com-local-debit", now());
    let reset = start + 600;
    store.refresh_if_due(&policy, account, start, &|| known(1, reset));
    store
        .for_consumer("delivery final read")
        .admit(
            &policy,
            account,
            DeliveryMutation,
            RESOURCE_CORE,
            start + 1,
            &unknown,
        )
        .unwrap();

    let spent = core(&store, account, reset).last_exhausted_window.unwrap();
    assert!(spent.estimated);
    assert_eq!(spent.calls.delivery_mutation, 1);
    assert_eq!(spent.consumers, ranked(&[("delivery final read", 1)]));
    assert_eq!(spent.untracked_calls, None);

    store.refresh_if_due(&policy, account, reset + 1, &|| known(4999, reset + 3600));
    let persisted = core(&store, account, reset + 2)
        .last_exhausted_window
        .unwrap();
    assert_eq!(persisted, spent);
}

#[test]
fn positive_refresh_disproves_local_exhaustion_estimate() {
    let records = TempDir::new().unwrap();
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    let policy = GithubQuotaPolicy::default();
    let (account, start) = ("github.com-positive-refresh", now());
    let reset = start + 3600;
    store.refresh_if_due(&policy, account, start, &|| known(1, reset));
    store
        .for_consumer("delivery read")
        .admit(
            &policy,
            account,
            DeliveryMutation,
            RESOURCE_CORE,
            start + 1,
            &unknown,
        )
        .unwrap();
    store.refresh_if_due(&policy, account, start + 1800, &|| known(2, reset));
    assert!(core(&store, account, reset).last_exhausted_window.is_none());
}
