//! [ORB-14695] A local run whose provider account hit a usage limit holds its
//! task in the backlog, away from every crew of that provider, until the
//! reset the provider reported, and records the limit in the host's store.
//!
//! The end-to-end fixture needs a Unix shell for its fake Antigravity CLI;
//! the hold tests fail a run with a recorded step failure and compile on
//! every platform.

use chrono::{DateTime, Duration, Utc};
use orbit_core::app::task;
use orbit_types::task::TaskStatus;
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};
use orbit_types::workflow::{ProviderFailureClass, ProviderLimitFailure, provider_failure_text};

use super::dispatch_admission::isolated;
use super::provider_failure_hold::{Fixture, fixture, fixture_with_global};

/// Two Antigravity crews in the task's complexity pool and a Claude default.
const ANTIGRAVITY_CREWS: &str = r#"[workflow]
default_crew = "opus"
medium_complexity_crews = ["gemini-flash", "gemini-pro"]

[crews.gemini-flash]
provider = "antigravity"
model = "gemini-3.8-flash-high"

[crews.gemini-pro]
provider = "antigravity"
model = "gemini-3.8-pro-high"

[crews.opus]
provider = "claude"
model = "opus-model"
"#;

/// Two Codex crews on different models and a Claude default. The fixture's
/// tasks name their crew, so the `pool` policy lets a limit hold redirect
/// them [ORB-14697].
const CODEX_MODELS: &str = r#"[workflow]
default_crew = "opus"
medium_complexity_crews = ["sol", "luna"]
provider_limit_explicit_crews = "pool"

[crews.sol]
provider = "codex"
model = "gpt-5.1-codex-max"

[crews.luna]
provider = "codex"
model = "gpt-5.4"

[crews.opus]
provider = "claude"
model = "opus-model"
"#;

/// What Antigravity wrote for crew `gemini-flash` (runs
/// jrun-20260920-0742-c19 and -c21).
const ANTIGRAVITY_QUOTA: &str = "Individual quota reached. Please upgrade your subscription to \
     increase your limits. Resets in 1h37m37s.";

/// What Antigravity writes when the quota its non-Gemini models share runs out.
const ANTIGRAVITY_THIRD_PARTY_QUOTA: &str = "Third-party quota reached. Please switch to Gemini \
     models or upgrade your subscription to increase your limits. Resets in 130h28m28s.";

/// Antigravity crews on a GPT and a Gemini model, none on a Claude model.
const ANTIGRAVITY_WITHOUT_CLAUDE: &str = r#"[workflow]
default_crew = "opus"
medium_complexity_crews = ["gpt-oss", "gemini-flash"]
provider_limit_explicit_crews = "pool"

[crews.gpt-oss]
provider = "antigravity"
model = "gpt-oss-120b-medium"

[crews.gemini-flash]
provider = "antigravity"
model = "gemini-3.8-flash-high"

[crews.opus]
provider = "claude"
model = "opus-model"
"#;

/// Antigravity crews on both of its quota pools, and a Claude default.
const ANTIGRAVITY_POOLS: &str = r#"[workflow]
default_crew = "opus"
medium_complexity_crews = ["opus-high", "gpt-oss", "gemini-flash"]
provider_limit_explicit_crews = "pool"

[crews.opus-high]
provider = "antigravity"
model = "claude-opus-5-5-high"

[crews.gpt-oss]
provider = "antigravity"
model = "gpt-oss-120b-medium"

[crews.gemini-flash]
provider = "antigravity"
model = "gemini-3.8-flash-high"

[crews.opus]
provider = "claude"
model = "opus-model"
"#;

/// A step failure carrying `limit` on `provider`.
fn limit_failure(provider: &str, limit: &ProviderLimitFailure) -> String {
    format!(
        "step `implement_one`: {}",
        limit.text(
            provider,
            &format!("{provider} provider reported a usage limit: {ANTIGRAVITY_QUOTA}")
        )
    )
}

fn fail_with_limit(fx: &Fixture, task: &str, crew: &str, limit: &ProviderLimitFailure) {
    let run = fx.admit(task, crew);
    fx.fail(&run, &limit_failure(crew_provider(crew), limit));
}

fn crew_provider(crew: &str) -> &'static str {
    match crew {
        "sol" | "luna" => "codex",
        "opus" => "claude",
        _ => "antigravity",
    }
}

fn resetting_at(resets_at: DateTime<Utc>) -> ProviderLimitFailure {
    ProviderLimitFailure {
        resets_at: Some(resets_at),
        ..ProviderLimitFailure::default()
    }
}

/// The incident end to end: a fake Antigravity prints its quota error, the
/// engine types it and skips both recoveries, and Core holds the task until
/// the reported reset with every Antigravity crew excluded. The host's store
/// holds the limit. The task names its crew, so under the default `wait`
/// policy it waits out the hold rather than move to the Claude crew
/// [ORB-14697].
#[cfg(unix)]
#[test]
fn an_antigravity_quota_holds_every_antigravity_crew_until_the_reported_reset() {
    use orbit_engine::{V2AuditWriter, execute_job_with_resume};
    use orbit_types::telemetry::ProviderLimitSource;
    use orbit_types::workflow::activity_job::Provider;
    use orbit_types::workflow::is_provider_limit;
    use serde_json::json;

    use super::provider_failure_hold::{FakeCodex, Pipeline, implementation_job};

    if !isolated(
        "provider_limit_hold::an_antigravity_quota_holds_every_antigravity_crew_until_the_reported_reset",
    ) {
        return;
    }
    let fx = fixture(ANTIGRAVITY_CREWS);
    let task = fx.task("gemini-flash");
    let run = fx.admit(&task, "gemini-flash");
    let stdout = format!(
        r#"{{"status":"ERROR","response":"","error":{}}}"#,
        serde_json::to_string(ANTIGRAVITY_QUOTA).unwrap()
    );
    let agy = FakeCodex::named(&fx.repo, "agy", &stdout);
    let host = Pipeline::new(&fx, agy.path.clone());
    let audit = V2AuditWriter::with_disk_sinks(
        &fx.repo.join("audit"),
        orbit_store::Store::open_in_memory().unwrap(),
        "ws_fixture",
        &run,
        "fixture",
        Some(&fx.repo),
    )
    .unwrap();
    let before = Utc::now();
    let outcome = execute_job_with_resume(
        &implementation_job(Provider::Antigravity),
        json!({ "prompt": "implement", "task_ids": [task] }),
        &run,
        audit,
        &host,
        None,
    );
    let after = Utc::now();
    let message = match &outcome {
        Ok(outcome) => {
            assert!(!outcome.success, "{outcome:?}");
            outcome.message.clone().unwrap_or_default()
        }
        Err(error) => error.to_string(),
    };
    assert!(is_provider_limit(None, Some(&message)), "{message}");
    let actions = host.actions.lock().unwrap().clone();
    assert!(
        !actions.iter().any(|action| action == "step_fix"),
        "step recovery is skipped: {actions:?}"
    );
    assert!(
        !actions.iter().any(|action| action == "decide"),
        "final recovery is skipped: {actions:?}"
    );
    assert_eq!(*host.final_recovery_admissions.lock().unwrap(), 0);
    fx.fail(&run, &message);

    let reset = Duration::hours(1) + Duration::minutes(37) + Duration::seconds(37);
    let resets_at = ProviderLimitFailure::from_text(&message)
        .and_then(|limit| limit.resets_at)
        .expect("the failure carries the reported reset");
    assert!(
        resets_at >= before + reset - Duration::seconds(1) && resets_at <= after + reset,
        "{resets_at}"
    );

    assert_eq!(fx.status(&task), TaskStatus::Backlog);
    let hold = fx.last_hold(&task);
    assert_eq!(hold.class, ProviderFailureClass::Limit);
    assert_eq!(hold.provider.as_deref(), Some("antigravity"));
    assert_eq!(
        hold.excluded_crews,
        ["gemini-flash", "gemini-pro"],
        "every Antigravity crew"
    );
    assert_eq!(hold.not_before, resets_at, "held until the reported reset");
    assert_eq!(hold.run_id, run);

    let limits = fx.runtime.stored().provider_limits().unwrap();
    let [observation] = limits.as_slice() else {
        panic!("one observation for the provider: {limits:?}");
    };
    assert_eq!(observation.provider, "antigravity");
    assert!(observation.exhausted);
    assert_eq!(observation.source, ProviderLimitSource::Error);
    assert_eq!(observation.resets_at, Some(resets_at));
    assert_eq!(observation.run_id.as_deref(), Some(run.as_str()));

    assert!(!fx.admitted(&task, &[]), "the explicit crew waits");
    let deferred = fx.exclusion(&task, &[]);
    assert_eq!(deferred["reason"], "provider_backoff", "{deferred}");
    assert!(
        deferred["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains(&resets_at.to_rfc3339())),
        "the deferral names the reset: {deferred}"
    );
}

/// A limit that reported no reset backs off from 30 minutes, doubling with
/// each limit hold on that provider, up to 6 hours.
fn a_limit_without_a_reported_reset_backs_off_from_thirty_minutes_to_six_hours() {
    let fx = fixture(ANTIGRAVITY_CREWS);
    let task = fx.task("gemini-flash");
    for minutes in [30, 60, 120, 240, 360, 360] {
        let before = Utc::now();
        fail_with_limit(&fx, &task, "gemini-flash", &ProviderLimitFailure::default());
        let after = Utc::now();
        let hold = fx.last_hold(&task);
        assert_eq!(hold.class, ProviderFailureClass::Limit);
        assert_eq!(hold.excluded_crews, ["gemini-flash", "gemini-pro"]);
        let backoff = Duration::minutes(minutes);
        assert!(
            hold.not_before >= before + backoff && hold.not_before <= after + backoff,
            "a {minutes}-minute backoff: {hold:?}"
        );
    }
}

/// A reported reset is clamped to between 5 minutes and 7 days from the
/// failure.
fn a_reported_reset_is_clamped_to_five_minutes_through_seven_days() {
    for (reported, bound) in [
        (Duration::minutes(-10), Duration::minutes(5)),
        (Duration::days(30), Duration::days(7)),
        (Duration::hours(3), Duration::hours(3)),
    ] {
        let fx = fixture(ANTIGRAVITY_CREWS);
        let task = fx.task("gemini-flash");
        let before = Utc::now();
        fail_with_limit(&fx, &task, "gemini-flash", &resetting_at(before + reported));
        let after = Utc::now();
        let hold = fx.last_hold(&task);
        // The failure text carries whole seconds.
        assert!(
            hold.not_before >= before + bound - Duration::seconds(1)
                && hold.not_before <= after + bound,
            "reported {reported}, held {bound}: {hold:?}"
        );
    }
}

/// A limit that names a model excludes only the crews on that model; one
/// naming a model no crew runs excludes every crew of the provider.
fn a_model_scoped_limit_excludes_only_the_crews_on_that_model() {
    for (model, excluded, drawn) in [
        ("gpt-5.1-codex-max", vec!["sol"], "luna"),
        ("gpt-9", vec!["luna", "sol"], "opus"),
    ] {
        let fx = fixture(CODEX_MODELS);
        let task = fx.task("sol");
        let limit = ProviderLimitFailure {
            model: Some(model.to_string()),
            ..resetting_at(Utc::now() + Duration::hours(2))
        };
        fail_with_limit(&fx, &task, "sol", &limit);
        let hold = fx.last_hold(&task);
        assert_eq!(hold.excluded_crews, excluded, "{model}: {hold:?}");
        assert_eq!(fx.exclusion(&task, &["sol"])["crew"], drawn, "{model}");
    }
}

/// [ORB-16371] Turning the pre-dispatch gate off does not suppress the hold
/// a usage-limit failure records. That hold is the signal paid credits ran out.
fn an_off_override_still_records_a_usage_limit_hold() {
    let config = CODEX_MODELS.replacen(
        "[workflow]\n",
        "[workflow]\nprovider_limit_overrides = [\"codex:off\"]\n",
        1,
    );
    let fx = fixture(&config);
    let task = fx.task("sol");
    let reported = Utc::now() + Duration::hours(2);
    fail_with_limit(&fx, &task, "sol", &resetting_at(reported));
    let hold = fx.last_hold(&task);
    assert_eq!(hold.class, ProviderFailureClass::Limit);
    assert_eq!(hold.provider.as_deref(), Some("codex"));
    assert_eq!(hold.excluded_crews, ["luna", "sol"]);
    assert_eq!(fx.status(&task), TaskStatus::Backlog);
}

/// Purpose pool of a Claude crew and a Codex crew. The complexity pool and
/// the default are a third provider, so a fallback there is visible.
const PURPOSE_HOLD: &str = r#"[workflow]
default_crew = "flash"
medium_complexity_crews = ["flash"]

[workflow.purpose_crews]
baseline_red_repair = ["opus:1", "sol:3"]

[crews.opus]
provider = "claude"
model = "opus-model"

[crews.sol]
provider = "codex"
model = "sol-model"

[crews.flash]
provider = "antigravity"
model = "flash-model"
"#;

/// A quota hold on the crew a purpose pool assigned leaves the task on the
/// other purpose member. The complexity pool is not that member. Once every
/// purpose member and that fallback are held, the task waits with
/// `provider_backoff`.
fn a_quota_hold_on_a_purpose_assignment_draws_another_purpose_member() {
    let fx = fixture(PURPOSE_HOLD);
    let created = fx.tagged_task(&["baseline-red-repair"], None);
    assert_eq!(
        created
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("purpose:baseline_red_repair"),
        "{created:?}"
    );
    let selected = created
        .crew
        .clone()
        .expect("the purpose pool assigned a crew");
    let other = match selected.as_str() {
        "opus" => "sol",
        "sol" => "opus",
        crew => panic!("the purpose pool assigned {crew}"),
    };
    let task = created.id;
    fail_with_limit(
        &fx,
        &task,
        &selected,
        &resetting_at(Utc::now() + Duration::hours(2)),
    );

    assert!(
        fx.admitted(&task, &[]),
        "the other purpose member is not held"
    );
    assert!(fx.admitted(&task, &[other]), "{other}");
    assert!(
        !fx.admitted(&task, &["flash"]),
        "the complexity pool does not take a purpose task that still has a member"
    );
    let excluded = fx.exclusion(&task, &["flash"]);
    assert_eq!(excluded["reason"], "crew_not_allowed", "{excluded}");
    assert_eq!(excluded["crew"], other, "{excluded}");

    fail_with_limit(
        &fx,
        &task,
        other,
        &resetting_at(Utc::now() + Duration::hours(2)),
    );
    assert!(
        fx.admitted(&task, &["flash"]),
        "with both purpose members held, the complexity pool is the fallback"
    );
    assert_eq!(fx.exclusion(&task, &[other])["crew"], "flash");

    fail_with_limit(
        &fx,
        &task,
        "flash",
        &resetting_at(Utc::now() + Duration::hours(2)),
    );
    assert!(!fx.admitted(&task, &[]));
    let deferred = fx.exclusion(&task, &[]);
    assert_eq!(deferred["reason"], "provider_backoff", "{deferred}");
}

/// Criterion 3: after a limit failure stores an `error` row, a newer reading
/// of the same account below 100% covering the limited model removes that row
/// and lifts gating under a percent threshold. A reading at 100%, of another
/// account, not covering the limited model, or older than the failure leaves
/// the row.
fn a_newer_reading_below_full_clears_matching_error_rows_and_lifts_gating() {
    let global = r#"[crews.flash-alt]
provider = "antigravity"
model = "gemini-3.8-flash-high"
env = ["ANTIGRAVITY_ALT_KEY"]
"#;
    let config = r#"[workflow]
default_crew = "opus"
medium_complexity_crews = ["gemini-flash", "argon"]
provider_limit_overrides = ["antigravity:90"]

[crews.gemini-flash]
provider = "antigravity"
model = "gemini-3.8-flash-high"

[crews.argon]
provider = "antigravity"
model = "gemini-4-argon-high"

[crews.opus]
provider = "claude"
model = "opus-model"
"#;
    let fx = fixture_with_global(global, config);
    let t0 = Utc::now();
    let t1 = t0 + Duration::minutes(1);
    let t2 = t0 + Duration::minutes(2);
    let t3 = t0 + Duration::minutes(3);
    let reset = t0 + Duration::days(3);

    let error_row = |model: Option<&str>, observed_at: DateTime<Utc>| ProviderLimitObservation {
        provider: "antigravity".into(),
        account: None,
        model: model.map(str::to_string),
        window: None,
        exhausted: true,
        source: ProviderLimitSource::Error,
        resets_at: Some(reset),
        observed_at,
        run_id: Some("run-limit".into()),
        crew: Some("gemini-flash".into()),
        detail: "Individual quota reached.".into(),
        used_percent: None,
        window_minutes: None,
        gating: true,
        partial: false,
    };
    let event_row = |account: Option<&str>,
                     model: Option<&str>,
                     window: &str,
                     used_percent: f64,
                     observed_at: DateTime<Utc>| ProviderLimitObservation {
        provider: "antigravity".into(),
        account: account.map(str::to_string),
        model: model.map(str::to_string),
        window: Some(window.into()),
        exhausted: used_percent >= 100.0,
        source: ProviderLimitSource::Event,
        resets_at: Some(reset),
        observed_at,
        run_id: None,
        crew: None,
        detail: "Antigravity CLI /usage".into(),
        used_percent: Some(used_percent),
        window_minutes: Some(10080),
        gating: true,
        partial: false,
    };
    let has_error = |model: Option<&str>| {
        fx.runtime
            .stored()
            .provider_limits()
            .unwrap()
            .iter()
            .any(|obs| {
                obs.provider == "antigravity"
                    && obs.account.is_none()
                    && obs.source == ProviderLimitSource::Error
                    && obs.model.as_deref() == model
            })
    };
    let crew_gated = |crew: &str, now: DateTime<Utc>| {
        task::provider_limits_view(fx.runtime.host(), now)
            .crew(crew)
            .is_some_and(|limit| limit.gated)
    };

    // Part A: account-wide `error` row (the Antigravity incident shape).
    orbit_core::runtime::record_provider_limit(fx.runtime.stored(), &error_row(None, t1)).unwrap();
    assert!(has_error(None));
    assert!(crew_gated("gemini-flash", t1));
    assert!(crew_gated("argon", t1));

    // A reading older than the failure leaves the error row.
    fx.runtime
        .stored()
        .record_provider_usage_reading(&[event_row(None, Some("gemini"), "gemini-weekly", 1.0, t0)])
        .unwrap();
    assert!(has_error(None), "older reading must leave error row");
    assert!(crew_gated("gemini-flash", t1));

    // A reading at 100% leaves the error row.
    fx.runtime
        .stored()
        .record_provider_usage_reading(&[event_row(
            None,
            Some("gemini"),
            "gemini-weekly",
            100.0,
            t2,
        )])
        .unwrap();
    assert!(has_error(None), "100% reading must leave error row");
    assert!(crew_gated("gemini-flash", t2));

    // A reading of another account leaves the default login's error row.
    fx.runtime
        .stored()
        .record_provider_usage_reading(&[event_row(
            Some("flash-alt"),
            Some("gemini"),
            "gemini-weekly",
            1.0,
            t3,
        )])
        .unwrap();
    assert!(
        has_error(None),
        "another account's reading must leave default login's error row"
    );
    assert!(crew_gated("gemini-flash", t3));

    // A newer reading of the same account below 100% removes the error row and lifts gating.
    fx.runtime
        .stored()
        .record_provider_usage_reading(&[event_row(
            None,
            Some("gemini"),
            "gemini-weekly",
            1.21,
            t3,
        )])
        .unwrap();
    assert!(!has_error(None), "newer <100% reading removes error row");
    assert!(!crew_gated("gemini-flash", t3));
    assert!(!crew_gated("argon", t3));

    // Part B: model-scoped `error` row is left by a non-covering reading and
    // removed once a newer below-100% reading covers that model.
    let t4 = t0 + Duration::minutes(4);
    let t5 = t0 + Duration::minutes(5);
    let t6 = t0 + Duration::minutes(6);
    orbit_core::runtime::record_provider_limit(fx.runtime.stored(), &error_row(Some("argon"), t4))
        .unwrap();
    assert!(has_error(Some("argon")));
    assert!(crew_gated("argon", t4));

    // Non-covering model reading (`flash`) leaves the `argon` error row.
    fx.runtime
        .stored()
        .record_provider_usage_reading(&[event_row(None, Some("flash"), "gemini-5h", 5.0, t5)])
        .unwrap();
    assert!(
        has_error(Some("argon")),
        "reading not covering argon must leave argon error row"
    );
    assert!(crew_gated("argon", t5));

    // Covering reading (`argon`) below 100% removes the `argon` error row and lifts gating.
    fx.runtime
        .stored()
        .record_provider_usage_reading(&[event_row(
            None,
            Some("argon"),
            "gemini-argon-wtu-weekly",
            5.0,
            t6,
        )])
        .unwrap();
    assert!(
        !has_error(Some("argon")),
        "covering <100% reading removes argon error row"
    );
    assert!(!crew_gated("argon", t6));
}

/// Criterion 4: a task held for a usage limit draws its excluded crews again
/// once a newer covering reading below 100% is stored on the host, without any
/// status change. Capacity, unavailable (login) and refusal holds are
/// unaffected.
fn a_newer_reading_below_full_releases_usage_limit_holds_without_touching_other_holds() {
    let config = ANTIGRAVITY_CREWS.replacen(
        "[workflow]\n",
        "[workflow]\nprovider_limit_overrides = [\"antigravity:off\"]\n",
        1,
    );
    let fx = fixture(&config);
    let limit_task = fx.task("gemini-flash");
    let reset = Utc::now() + Duration::days(3);
    fail_with_limit(&fx, &limit_task, "gemini-flash", &resetting_at(reset));

    let history_len_before = task::get_task_history(fx.runtime.stored(), &limit_task)
        .unwrap()
        .len();
    assert_eq!(fx.status(&limit_task), TaskStatus::Backlog);
    assert!(
        !fx.admitted(&limit_task, &["gemini-flash"]),
        "usage-limit hold excludes gemini-flash before a fresh reading"
    );
    assert_eq!(
        fx.exclusion(&limit_task, &["gemini-flash"])["reason"],
        "provider_backoff"
    );

    let now = Utc::now();
    let reading = |account: Option<&str>,
                   model: Option<&str>,
                   used_percent: f64,
                   observed_at: DateTime<Utc>| ProviderLimitObservation {
        provider: "antigravity".into(),
        account: account.map(str::to_string),
        model: model.map(str::to_string),
        window: Some("gemini-weekly".into()),
        exhausted: used_percent >= 100.0,
        source: ProviderLimitSource::Event,
        resets_at: Some(reset),
        observed_at,
        run_id: None,
        crew: None,
        detail: "Antigravity CLI /usage".into(),
        used_percent: Some(used_percent),
        window_minutes: Some(10080),
        gating: true,
        partial: false,
    };

    // Older, 100%, other-account, or non-covering readings do not release the hold.
    fx.runtime
        .stored()
        .record_provider_usage_reading(&[reading(
            None,
            Some("gemini"),
            1.0,
            now - Duration::minutes(5),
        )])
        .unwrap();
    assert!(!fx.admitted(&limit_task, &["gemini-flash"]));

    fx.runtime
        .stored()
        .record_provider_usage_reading(&[reading(
            None,
            Some("gemini"),
            100.0,
            now + Duration::seconds(1),
        )])
        .unwrap();
    assert!(!fx.admitted(&limit_task, &["gemini-flash"]));

    fx.runtime
        .stored()
        .record_provider_usage_reading(&[reading(
            Some("other-account"),
            Some("gemini"),
            1.0,
            now + Duration::seconds(2),
        )])
        .unwrap();
    assert!(!fx.admitted(&limit_task, &["gemini-flash"]));

    fx.runtime
        .stored()
        .record_provider_usage_reading(&[reading(
            None,
            Some("pro"),
            1.0,
            now + Duration::seconds(3),
        )])
        .unwrap();
    assert!(
        !fx.admitted(&limit_task, &["gemini-flash"]),
        "a reading covering only pro leaves gemini-flash excluded"
    );

    // A newer covering reading below 100% releases the hold without changing task status.
    fx.runtime
        .stored()
        .record_provider_usage_reading(&[reading(
            None,
            Some("gemini"),
            1.21,
            now + Duration::seconds(4),
        )])
        .unwrap();
    assert!(
        fx.admitted(&limit_task, &["gemini-flash"]),
        "newer <100% covering reading lets the held task draw gemini-flash again"
    );
    assert_eq!(fx.status(&limit_task), TaskStatus::Backlog);
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &limit_task)
            .unwrap()
            .len(),
        history_len_before,
        "releasing the hold writes no status change"
    );

    // Capacity, unavailable (login) and refusal holds are unaffected by a newer <100% reading.
    for (index, class) in [
        ProviderFailureClass::Capacity,
        ProviderFailureClass::Unavailable,
        ProviderFailureClass::Refusal,
    ]
    .into_iter()
    .enumerate()
    {
        let other_fx = fixture(&config);
        let task_id = other_fx.task("gemini-flash");
        let run = other_fx.admit(&task_id, "gemini-flash");
        let failure = format!(
            "step `implement_one`: {}",
            provider_failure_text(class, "antigravity", "provider failure")
        );
        other_fx.fail(&run, &failure);
        assert!(
            !other_fx.admitted(&task_id, &["gemini-flash"]),
            "{class:?} hold excludes gemini-flash"
        );
        other_fx
            .runtime
            .stored()
            .record_provider_usage_reading(&[reading(
                None,
                Some("gemini"),
                1.0,
                Utc::now() + Duration::seconds(10 + index as i64),
            )])
            .unwrap();
        assert!(
            !other_fx.admitted(&task_id, &["gemini-flash"]),
            "{class:?} hold must remain unaffected by a usage reading"
        );
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_limit_without_a_reported_reset_backs_off_from_thirty_minutes_to_six_hours_scenarios,
    a_limit_without_a_reported_reset_backs_off_from_thirty_minutes_to_six_hours,
    a_reported_reset_is_clamped_to_five_minutes_through_seven_days,
    a_model_scoped_limit_excludes_only_the_crews_on_that_model,
    an_off_override_still_records_a_usage_limit_hold,
    a_quota_hold_on_a_purpose_assignment_draws_another_purpose_member,
    a_newer_reading_below_full_clears_matching_error_rows_and_lifts_gating,
    a_newer_reading_below_full_releases_usage_limit_holds_without_touching_other_holds
);

/// Antigravity's Claude and GPT models share one quota, so a third-party limit
/// naming either family holds the task from the crews of both and leaves the
/// same account's Gemini crew to take it.
#[test]
fn an_antigravity_third_party_limit_leaves_its_gemini_crew_eligible() {
    if !isolated(
        "provider_limit_hold::an_antigravity_third_party_limit_leaves_its_gemini_crew_eligible",
    ) {
        return;
    }
    for family in ["claude", "gpt"] {
        let fx = fixture(ANTIGRAVITY_POOLS);
        let task = fx.task("opus-high");
        let limit = ProviderLimitFailure {
            model: Some(family.to_string()),
            ..resetting_at(Utc::now() + Duration::hours(130))
        };
        let run = fx.admit(&task, "opus-high");
        fx.fail(&run, &limit_failure("antigravity", &limit));

        assert_eq!(
            fx.last_hold(&task).excluded_crews,
            ["gpt-oss", "opus-high"],
            "{family}"
        );
        assert!(fx.admitted(&task, &[]), "a Gemini crew takes the task");
    }
}

/// From the provider to the retry: a run that passed no model is named
/// `claude`, and on an account with no crew on a Claude model the hold still
/// leaves the Gemini crew.
#[cfg(unix)]
#[test]
fn a_model_less_third_party_quota_without_a_claude_crew_leaves_gemini_eligible() {
    if !isolated(
        "provider_limit_hold::a_model_less_third_party_quota_without_a_claude_crew_leaves_gemini_eligible",
    ) {
        return;
    }
    let fx = fixture(ANTIGRAVITY_WITHOUT_CLAUDE);
    let task = fx.task("gpt-oss");
    let run = fx.admit(&task, "gpt-oss");
    let message = fail_antigravity_step(&fx, &task, &run, ANTIGRAVITY_THIRD_PARTY_QUOTA);
    let limit = ProviderLimitFailure::from_text(&message).expect("a typed limit");
    assert_eq!(limit.model.as_deref(), Some("claude"), "{message}");

    assert_eq!(fx.status(&task), TaskStatus::Backlog);
    assert_eq!(fx.last_hold(&task).excluded_crews, ["gpt-oss"]);
    assert!(fx.admitted(&task, &[]), "a Gemini crew takes the task");
    assert_eq!(fx.exclusion(&task, &["gpt-oss"])["crew"], "gemini-flash");
}

/// Run the implementation step against a fake Antigravity that reports `quota`
/// and passes no model, fail the run with the step's message and return it.
#[cfg(unix)]
fn fail_antigravity_step(fx: &Fixture, task: &str, run: &str, quota: &str) -> String {
    use orbit_engine::{V2AuditWriter, execute_job_with_resume};
    use orbit_types::workflow::activity_job::Provider;
    use serde_json::json;

    use super::provider_failure_hold::{FakeCodex, Pipeline, implementation_job};

    let stdout = format!(
        r#"{{"status":"ERROR","response":"","error":{}}}"#,
        serde_json::to_string(quota).unwrap()
    );
    let agy = FakeCodex::named(&fx.repo, "agy", &stdout);
    let host = Pipeline::new(fx, agy.path.clone());
    let audit = V2AuditWriter::with_disk_sinks(
        &fx.repo.join("audit"),
        orbit_store::Store::open_in_memory().unwrap(),
        "ws_fixture",
        run,
        "fixture",
        Some(&fx.repo),
    )
    .unwrap();
    let outcome = execute_job_with_resume(
        &implementation_job(Provider::Antigravity),
        json!({ "prompt": "implement", "task_ids": [task] }),
        run,
        audit,
        &host,
        None,
    );
    let message = match &outcome {
        Ok(outcome) => {
            assert!(!outcome.success, "{outcome:?}");
            outcome.message.clone().unwrap_or_default()
        }
        Err(error) => error.to_string(),
    };
    fx.fail(run, &message);
    message
}
