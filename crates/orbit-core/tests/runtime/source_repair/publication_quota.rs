//! A pull request GitHub quota keeps unread holds publication until the reset.

use chrono::Utc;
use orbit_common::{Env, OrbitError, ProviderReadThrottle};
use orbit_core::app::task;
use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore};
use orbit_types::workflow::{ClaimFailureClass, DeliveryRefusal};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use super::publication::Publication;

/// GitHub's answer to an authenticated read once the quota is used up.
const THROTTLED: &str = "gh: API rate limit exceeded for user ID 42. (HTTP 403)\n";

fn now() -> u64 {
    u64::try_from(Utc::now().timestamp()).unwrap()
}

fn throttled_until(reset: u64) -> String {
    format!("{THROTTLED}X-RateLimit-Reset: {reset}\nX-RateLimit-Resource: core\n")
}

/// A pushed candidate whose provider answers the pull request's current state,
/// except that read `n` fails with the text of `refusal-<n>` when it exists.
fn pushed() -> Publication {
    let mut p = Publication::new();
    std::fs::write(&p.f.answer, p.current.to_string()).unwrap();
    p.input["run_id"] = json!(p.id);
    let root = p.f._root.path().to_path_buf();
    let gh = root.join("bin/gh");
    let script = std::fs::read_to_string(&gh).unwrap().replacen(
        "#!/bin/sh\n",
        &format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n\
             'api rate_limit') exit 1;;\n 'auth token') echo fixture-token; exit 0;;\nesac\n\
             echo read >> '{0}/quota-reads'\n\
             n=$(($(wc -l < '{0}/quota-reads')))\n\
             if [ -f \"{0}/refusal-$n\" ]; then cat \"{0}/refusal-$n\" >&2; exit 1; fi\n",
            root.display()
        ),
        1,
    );
    std::fs::write(gh, script).unwrap();
    p
}

fn refuse_read(p: &Publication, read: usize, text: &str) {
    std::fs::write(p.f._root.path().join(format!("refusal-{read}")), text).unwrap();
}

/// Open the pull request, recording each wait and running `on_wait` in it.
fn open(
    p: &Publication,
    on_wait: impl Fn() + 'static,
) -> (Result<Value, OrbitError>, Vec<Duration>) {
    let waits = Rc::new(RefCell::new(Vec::new()));
    let seen = waits.clone();
    let result = orbit_engine::test_support::with_vcs_retry_wait(
        move |delay| {
            seen.borrow_mut().push(delay);
            on_wait();
        },
        || p.open(),
    );
    let waits = waits.borrow().clone();
    (result, waits)
}

fn messages(p: &Publication) -> Vec<String> {
    task::get_task_comments(p.f.runtime.stored(), &p.f.task)
        .unwrap()
        .into_iter()
        .map(|comment| comment.message)
        .collect()
}

/// The hold was told once, with its cause and reset, and nothing failed.
#[track_caller]
fn assert_held_comment(p: &Publication, reset: Option<u64>) {
    let messages = messages(p);
    let held = messages
        .iter()
        .filter(|message| message.starts_with("Pull request #4818 could not be read"))
        .collect::<Vec<_>>();
    assert_eq!(held.len(), 1, "{messages:?}");
    if let Some(reset) = reset {
        let at = chrono::DateTime::from_timestamp(i64::try_from(reset).unwrap(), 0)
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        assert!(
            held[0].contains(&format!("reads resume at {at}")),
            "{}",
            held[0]
        );
    }
    assert!(
        !messages
            .iter()
            .any(|message| message.contains("identity changed")
                || message.contains("handoff failed")),
        "{messages:?}"
    );
}

#[track_caller]
fn assert_wait_near(wait: Duration, seconds: u64) {
    assert!(
        (seconds - 60..=seconds).contains(&wait.as_secs()),
        "waited {wait:?}, not until the reset {seconds} s away"
    );
}

fn local_guard_refusal_waits_for_the_reset_and_publishes() {
    let mut p = pushed();
    let env = Env::capture();
    let env = Env::from_vars(
        env.utf8_vars()
            .filter(|(name, _)| !matches!(*name, "GH_HOST" | "GH_TOKEN" | "GITHUB_TOKEN")),
    );
    p.f.runtime = orbit_core::test_support::with_runtime_env(p.f.runtime.clone(), env.clone());
    let records = p.f._root.path().join("quota-records");
    let store = GithubQuotaStore::new(records.clone());
    let policy = GithubQuotaPolicy::default();
    let account = github_quota::inherited_account_key(&env);
    let reset = now() + 1800;
    for resource in [github_quota::RESOURCE_CORE, github_quota::RESOURCE_GRAPHQL] {
        store.record_throttle(
            &policy,
            &account,
            resource,
            &ProviderReadThrottle {
                reset_epoch_seconds: Some(reset),
                ..Default::default()
            },
            now(),
        );
    }
    let reads = p.f._root.path().join("quota-reads");
    let on_wait = move || {
        assert!(!reads.exists(), "the guard refused before calling GitHub");
        std::fs::remove_dir_all(&records).unwrap();
    };
    let (opened, waits) = github_quota::with_scoped_guard(store, policy, || open(&p, on_wait));
    let opened = opened.unwrap();
    assert_eq!(opened["pr_reused"], true);
    assert_eq!(opened["pr_created"], false);
    assert_eq!(waits.len(), 1);
    assert_wait_near(waits[0], 1800);
    assert_held_comment(&p, Some(reset));
    p.unchanged(&p.state);
}

/// Either read before the first write may be refused. Both holds are followed
/// by a complete identity check.
fn throttled_answer_waits_and_rechecks_before_publishing() {
    for refused in [1, 2] {
        let p = pushed();
        let reset = now() + 1800;
        refuse_read(&p, refused, &throttled_until(reset));
        let (opened, waits) = open(&p, || {});
        assert_eq!(opened.unwrap()["pr_reused"], true, "read {refused}");
        assert_eq!(waits.len(), 1, "read {refused}");
        assert_wait_near(waits[0], 1800);
        assert_held_comment(&p, Some(reset));
        let records = p.evidence();
        assert_eq!(records.len(), 2, "read {refused}");
        assert_eq!(
            records[1]["settling"]["decision"], "settled",
            "read {refused}"
        );
        if refused == 1 {
            assert_eq!(records[0]["settling"]["decision"], "waiting");
            assert_eq!(records[0]["settling"]["reserved_delay_seconds"], 0);
            assert_eq!(records[0]["quota_hold"]["reset_epoch_seconds"], reset);
        }
        p.unchanged(&p.state);
    }
}

fn identity_changed_during_the_hold_is_refused() {
    for refused in [1, 2] {
        let p = pushed();
        refuse_read(&p, refused, &throttled_until(now() + 1800));
        let answer = p.f.answer.clone();
        let mut foreign = p.current.clone();
        foreign["headRefName"] = json!("other");
        let (result, waits) = open(&p, move || {
            std::fs::write(&answer, foreign.to_string()).unwrap();
        });
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("identity changed (headRefName)"),
            "read {refused}: {error}"
        );
        assert_eq!(waits.len(), 1);
        assert_eq!(p.last_evidence()["settling"]["decision"], "refused");
        p.unchanged(&p.state);
    }
}

/// A reset already past never lets a still-refused read repeat at once.
fn repeated_refusals_back_off() {
    let p = pushed();
    for read in 1..=3 {
        refuse_read(&p, read, &throttled_until(now() - 30));
    }
    let (opened, waits) = open(&p, || {});
    assert_eq!(opened.unwrap()["pr_reused"], true);
    assert_eq!(
        waits.iter().map(Duration::as_secs).collect::<Vec<_>>(),
        [1, 60, 120]
    );
    assert_held_comment(&p, None);
    p.unchanged(&p.state);
}

fn reset_past_the_bound_holds_the_run() {
    let p = pushed();
    refuse_read(&p, 1, &throttled_until(now() + 3 * 3600));
    let (result, waits) = open(&p, || {});
    let error = result.unwrap_err();
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                ..
            }
        ),
        "{error:?}"
    );
    let text = error.to_string();
    assert!(text.contains("#4818 could not be read"), "{text}");
    assert!(text.contains("reads resume at"), "{text}");
    assert!(!text.contains("identity changed"), "{text}");
    assert!(waits.is_empty());
    assert_eq!(
        ClaimFailureClass::of_step_failure(
            Some(DeliveryRefusal::ForgeObservationUnavailable.error_code()),
            Some(&text),
        ),
        Some(ClaimFailureClass::Transient),
        "a claimed run releases its task instead of blaming the candidate"
    );
    let messages = messages(&p);
    assert!(
        messages
            .iter()
            .any(|message| message.contains("held because the pull request could not be read")),
        "{messages:?}"
    );
    p.unchanged(&p.state);
}

fn unreadable_answer_without_a_rate_limit_does_not_wait() {
    let p = pushed();
    refuse_read(&p, 1, "gh: Not Found (HTTP 404)\n");
    let (result, waits) = open(&p, || {});
    let text = result.unwrap_err().to_string();
    assert!(text.contains("#4818 could not be read"), "{text}");
    assert!(text.contains("no rate limit"), "{text}");
    assert!(!text.contains("identity changed"), "{text}");
    assert!(waits.is_empty());
    let evidence = p.last_evidence();
    assert_eq!(
        evidence["settling"]["refusal_reason"],
        "pull_request_unreadable"
    );
    assert_eq!(evidence["quota_hold"], Value::Null);
    p.unchanged(&p.state);
}

crate::scenario_table!(
    publication_quota_scenarios,
    local_guard_refusal_waits_for_the_reset_and_publishes,
    throttled_answer_waits_and_rechecks_before_publishing,
    identity_changed_during_the_hold_is_refused,
    repeated_refusals_back_off,
    reset_past_the_bound_holds_the_run,
    unreadable_answer_without_a_rate_limit_does_not_wait,
);
