//! The default 2% delivery reserve is a Core-only threshold: ordinary delivery
//! reads on Core stop at it, and Core agent/background reads with nonzero own
//! reserves also observe it as a floor. GraphQL has no delivery reserve, so its
//! agent and background reads use their independent reserves. A reserve is a
//! caller threshold; a primary rate-limit exhaustion hold is separate and still
//! refuses every class, including delivery mutations.

use orbit_common::{PrivateVcsFailureClass, ProviderReadThrottle};
use orbit_exec::{EnvironmentMode, ExecRequest, StdinMode};
use orbit_tools::github_quota::GithubCaller::{Agent, Background, Delivery, DeliveryMutation};
use orbit_tools::github_quota::{
    self, FixtureGh, GithubCaller, GithubQuotaPolicy, GithubQuotaStore, ObservedQuota,
    QuotaRefusalReason, RESOURCE_CORE, RESOURCE_GRAPHQL, RateLimitAnswer,
};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

const ACCOUNT: &str = "github.com-delivery-reserve";

struct Fixture {
    _records: TempDir,
    store: GithubQuotaStore,
    policy: GithubQuotaPolicy,
}

impl Fixture {
    fn seeded(remaining: u64, reset: u64) -> Self {
        let records = TempDir::new().unwrap();
        let store = GithubQuotaStore::new(records.path().to_path_buf());
        let policy = GithubQuotaPolicy::default();
        store.refresh_if_due(&policy, ACCOUNT, now(), &|| known(remaining, reset));
        Self {
            _records: records,
            store,
            policy,
        }
    }

    fn admit(&self, caller: GithubCaller, resource: &str) -> bool {
        self.store
            .admit(&self.policy, ACCOUNT, caller, resource, now(), &not_due)
            .is_ok()
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn known(remaining: u64, reset: u64) -> RateLimitAnswer {
    let observed = [RESOURCE_CORE, RESOURCE_GRAPHQL].map(|resource| {
        (
            resource.to_string(),
            ObservedQuota {
                limit: 5000,
                remaining,
                reset_epoch_seconds: reset,
            },
        )
    });
    RateLimitAnswer::Known(BTreeMap::from(observed))
}

fn not_due() -> RateLimitAnswer {
    RateLimitAnswer::Unknown("not due".into())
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

#[test]
fn the_default_reserve_is_100_calls_of_a_5000_call_bucket() {
    let policy = GithubQuotaPolicy::default();
    let core = RESOURCE_CORE;
    assert_eq!(policy.reserve_calls(Delivery, core, 5000), 100);
    assert_eq!(policy.reserve_calls(DeliveryMutation, core, 5000), 0);
    // Scaled by the limit, and never below the class's own larger reserve.
    assert_eq!(policy.reserve_calls(Delivery, core, 15_000), 300);
    assert_eq!(policy.reserve_calls(Background, core, 5000), 500);
    assert_eq!(policy.reserve_calls(Agent, core, 5000), 1000);
    let off = GithubQuotaPolicy {
        delivery_reserve_percent: 0,
        ..policy
    };
    assert_eq!(off.reserve_calls(Delivery, core, 5000), 0);
    assert_eq!(off.reserve_calls(Agent, core, 5000), 1000);
}

/// The GraphQL bucket keeps its prior policy: delivery reads keep no reserve
/// and agent and background reads keep only their own, however large the
/// delivery reserve is.
#[test]
fn the_graphql_bucket_has_no_delivery_reserve() {
    let policy = GithubQuotaPolicy::default();
    let graphql = RESOURCE_GRAPHQL;
    assert_eq!(policy.reserve_calls(Delivery, graphql, 5000), 0);
    assert_eq!(policy.reserve_calls(DeliveryMutation, graphql, 5000), 0);
    assert_eq!(policy.reserve_calls(Background, graphql, 5000), 500);
    assert_eq!(policy.reserve_calls(Agent, graphql, 5000), 1000);
    let wide = GithubQuotaPolicy {
        delivery_reserve_percent: 50,
        ..policy
    };
    assert_eq!(wide.reserve_calls(Delivery, graphql, 5000), 0);
    assert_eq!(wide.reserve_calls(Agent, graphql, 5000), 1000);
}

/// At the core reserve boundary only the mutation class is admitted; one call
/// above it, polling is admitted again. The GraphQL bucket at the same balance
/// still admits delivery's reads, so completion's status read reaches dispatch.
#[test]
fn core_reads_stop_at_the_reserve_and_the_mutation_class_spends_it() {
    let reset = now() + 1800;
    let at_reserve = Fixture::seeded(100, reset);
    for caller in [Delivery, Background, Agent] {
        assert!(!at_reserve.admit(caller, RESOURCE_CORE), "{caller:?}");
    }
    assert!(at_reserve.admit(DeliveryMutation, RESOURCE_CORE));

    assert!(at_reserve.admit(Delivery, RESOURCE_GRAPHQL));
    assert!(at_reserve.admit(DeliveryMutation, RESOURCE_GRAPHQL));
    // Background and agent keep their own, larger GraphQL reserves.
    assert!(!at_reserve.admit(Background, RESOURCE_GRAPHQL));
    assert!(!at_reserve.admit(Agent, RESOURCE_GRAPHQL));

    let above = Fixture::seeded(101, reset);
    assert!(above.admit(Delivery, RESOURCE_CORE));
    assert!(above.admit(DeliveryMutation, RESOURCE_CORE));
}

/// The refusal is the existing typed one: it names the resource, the reset and
/// the reserve.
#[test]
fn a_delivery_read_at_the_reserve_is_refused_with_the_reset() {
    let reset = now() + 1800;
    let f = Fixture::seeded(100, reset);
    let refusal = f
        .store
        .admit(&f.policy, ACCOUNT, Delivery, RESOURCE_CORE, now(), &not_due)
        .expect_err("refused");
    assert_eq!(refusal.reason, QuotaRefusalReason::Reserve);
    assert_eq!(refusal.resume_epoch_seconds, reset);
    assert_eq!((refusal.reserve, refusal.remaining), (100, Some(100)));
}

/// An authenticated exhausted hold refuses the mutation class too.
#[test]
fn an_exhausted_hold_still_refuses_the_mutation_class() {
    let reset = now() + 1800;
    let f = Fixture::seeded(4000, reset);
    let throttle = ProviderReadThrottle {
        retry_after_seconds: None,
        reset_epoch_seconds: Some(reset),
        resource: Some(RESOURCE_CORE.to_string()),
        principal: None,
        request_id: None,
        local_core_hold: None,
        local_cooldown: false,
    };
    f.store
        .record_throttle(&f.policy, ACCOUNT, RESOURCE_CORE, &throttle, now());
    let refusal = f
        .store
        .admit(
            &f.policy,
            ACCOUNT,
            DeliveryMutation,
            RESOURCE_CORE,
            now(),
            &not_due,
        )
        .expect_err("held");
    assert_eq!(refusal.reason, QuotaRefusalReason::Exhausted);
    assert!(
        f.admit(DeliveryMutation, RESOURCE_GRAPHQL),
        "separate bucket"
    );

    let empty = Fixture::seeded(0, reset);
    assert!(!empty.admit(DeliveryMutation, RESOURCE_CORE));
}

/// End to end through `run_gh_request`: with the bucket at the reserve an
/// actions jobs listing is refused before `gh` runs and a merge PUT runs.
#[test]
fn a_jobs_listing_is_refused_and_a_merge_put_runs_at_the_reserve() {
    let (bin, records) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let gh = FixtureGh::create(bin.path(), false).unwrap();
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    let policy = GithubQuotaPolicy::default();
    let env = orbit_common::Env::capture();
    let jobs = request(&gh, &["api", "repos/{owner}/{repo}/actions/runs/9/jobs"]);
    let merge = request(
        &gh,
        &[
            "api",
            "repos/{owner}/{repo}/pulls/7/merge",
            "--method",
            "PUT",
        ],
    );
    let account = github_quota::request_account_key(&env, &jobs);
    store.refresh_if_due(&policy, &account, now(), &|| known(100, now() + 1800));

    github_quota::with_scoped_guard(store.clone(), policy, || {
        let refused = github_quota::run_gh_request(&env, Delivery, &jobs).expect_err("refused");
        assert!(refused.to_string().contains("refused locally"), "{refused}");
        let sent = github_quota::run_gh_request(&env, DeliveryMutation, &merge).unwrap();
        assert!(sent.success, "{}", sent.stderr);
    });
    assert_eq!(gh.calls().len(), 1, "{:?}", gh.calls());
    let core = store
        .status(&policy, &account, now())
        .resources
        .into_iter()
        .find(|resource| resource.resource == RESOURCE_CORE)
        .unwrap();
    assert_eq!(core.refused.delivery, 1);
    assert_eq!(core.calls.delivery_mutation, 1);
    assert!(core.delivery_reads_refused && !core.delivery_mutations_refused);
}

/// Exhausted delivery `graphql` refusals of `gh pr view` carry a typed
/// non-transient class and reset while keeping `local_core_hold` as `None`.
/// Reserve-only refusals and merge refusals keep their existing classes.
#[test]
fn delivery_pr_view_graphql_quota_classification() {
    let (bin, records) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let gh = FixtureGh::create(bin.path(), false).unwrap();
    let policy = GithubQuotaPolicy::default();
    let env = orbit_common::Env::capture();
    let pr_view = request(&gh, &["pr", "view", "42", "--json", "state"]);
    let pr_merge = request(&gh, &["pr", "merge", "42"]);
    let account = github_quota::request_account_key(&env, &pr_view);
    let current = now();
    let reset = current + 1800;

    // Exhausted delivery GraphQL refusal of `gh pr view`.
    let exhausted = GithubQuotaStore::new(records.path().join("exhausted"));
    exhausted.record_throttle(
        &policy,
        &account,
        RESOURCE_GRAPHQL,
        &ProviderReadThrottle {
            reset_epoch_seconds: Some(reset),
            ..Default::default()
        },
        current,
    );
    github_quota::with_scoped_guard(exhausted, policy, || {
        let error =
            github_quota::run_gh_request(&env, Delivery, &pr_view).expect_err("pr view refused");
        let failure = error
            .private_vcs_failure()
            .unwrap_or_else(|| panic!("expected PrivateVcs error, got {error:?}"));
        assert_eq!(
            failure.class,
            PrivateVcsFailureClass::LocalGraphqlPrViewQuotaRefused
        );
        assert!(!failure.class.is_transient());
        let throttle = failure
            .read_throttle
            .as_ref()
            .expect("refusal carries throttle");
        assert_eq!(throttle.retry_after_seconds, None);
        assert_eq!(throttle.reset_epoch_seconds, Some(reset));
        assert_eq!(throttle.resource.as_deref(), Some(RESOURCE_GRAPHQL));
        assert!(throttle.local_core_hold.is_none());

        let merge_err =
            github_quota::run_gh_request(&env, DeliveryMutation, &pr_merge).expect_err("refused");
        let merge_failure = merge_err
            .private_vcs_failure()
            .unwrap_or_else(|| panic!("expected PrivateVcs error, got {merge_err:?}"));
        assert_eq!(
            merge_failure.class,
            PrivateVcsFailureClass::LocalMergeQuotaRefused
        );
        assert!(
            merge_failure
                .read_throttle
                .as_ref()
                .expect("refusal carries throttle")
                .local_core_hold
                .is_none()
        );
    });
    assert!(
        gh.calls().iter().all(|call| call == "api rate_limit"),
        "{:?}",
        gh.calls()
    );

    // Reserve-only refusal keeps `PrivateVcsFailureClass::Other`.
    let reserve = GithubQuotaStore::new(records.path().join("reserve"));
    reserve.refresh_if_due(&policy, &account, current, &|| known(500, reset));
    github_quota::with_scoped_guard(reserve, policy, || {
        let error =
            github_quota::run_gh_request(&env, Background, &pr_view).expect_err("reserve refused");
        let failure = error
            .private_vcs_failure()
            .unwrap_or_else(|| panic!("expected PrivateVcs error, got {error:?}"));
        assert_eq!(failure.class, PrivateVcsFailureClass::Other);
        assert!(
            failure
                .read_throttle
                .as_ref()
                .expect("refusal carries throttle")
                .local_core_hold
                .is_none()
        );
    });
    assert!(
        gh.calls().iter().all(|call| call == "api rate_limit"),
        "{:?}",
        gh.calls()
    );
}

/// An exhausted Core hold refuses every `gh api` call, and the refusal names
/// what the command line asked for: a plain read carries the hold that lets
/// completion recover, a merge carries its own class and the hold, and any
/// other mutation carries neither. Each flag spelling `gh` accepts reads alike.
#[test]
fn core_refusals_classify_reads_and_merges_in_every_flag_spelling() {
    const MERGE: &str = "repos/{owner}/{repo}/pulls/42/merge";
    const JOBS: &str = "repos/{owner}/{repo}/actions/runs/123/jobs";
    let (bin, records) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let gh = FixtureGh::create(bin.path(), false).unwrap();
    let policy = GithubQuotaPolicy::default();
    let env = orbit_common::Env::capture();
    let account = github_quota::request_account_key(&env, &request(&gh, &["api"]));
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    store.record_throttle(
        &policy,
        &account,
        RESOURCE_CORE,
        &ProviderReadThrottle {
            reset_epoch_seconds: Some(now() + 1800),
            ..Default::default()
        },
        now(),
    );

    let other = PrivateVcsFailureClass::Other;
    let merge = PrivateVcsFailureClass::LocalMergeQuotaRefused;
    let cases: &[(&[&str], _, bool)] = &[
        (&["api", JOBS], other, true),
        (
            &["api", "--method", "GET", JOBS, "-F", "per_page=100"],
            other,
            true,
        ),
        (&["api", "--method=GET", JOBS], other, true),
        (&["api", "-XGET", JOBS], other, true),
        (&["api", JOBS, "--jq", ".jobs", "--paginate"], other, true),
        (
            &["api", "-H", "Accept: a", "--cache", "60s", JOBS],
            other,
            true,
        ),
        // A flag's value is never the endpoint.
        (&["api", JOBS, "--jq", "graphql"], other, true),
        (&["api", "-q", "rate_limit", JOBS], other, true),
        (
            &["api", MERGE, "--method", "PUT", "-f", "sha=a"],
            merge,
            true,
        ),
        (&["api", "-X", "PUT", MERGE], merge, true),
        (
            &["api", "--silent", MERGE, "-f", "sha=a", "--method=PUT"],
            merge,
            true,
        ),
        (&["api", MERGE], other, true),
        // Any field or body posts unless a method is given; the last one wins.
        (&["api", JOBS, "-f", "a=b"], other, false),
        (&["api", JOBS, "-fa=b"], other, false),
        (&["api", JOBS, "--input=body.json"], other, false),
        (&["api", JOBS, "-iXPOST"], other, false),
        (
            &["api", "--method", "GET", "--method", "DELETE", JOBS],
            other,
            false,
        ),
    ];
    github_quota::with_scoped_guard(store, policy, || {
        for (args, class, holds) in cases {
            let error = github_quota::run_gh_request(&env, Delivery, &request(&gh, args))
                .expect_err("a held call is refused");
            let failure = error
                .private_vcs_failure()
                .unwrap_or_else(|| panic!("{args:?}: expected PrivateVcs, got {error:?}"));
            assert_eq!(failure.class, *class, "{args:?}");
            let throttle = failure.read_throttle.as_ref().expect("throttle");
            assert_eq!(
                throttle.resource.as_deref(),
                Some(RESOURCE_CORE),
                "{args:?}"
            );
            assert_eq!(throttle.local_core_hold.is_some(), *holds, "{args:?}");
        }
    });
    assert!(
        gh.calls().iter().all(|call| call == "api rate_limit"),
        "{:?}",
        gh.calls()
    );
}
