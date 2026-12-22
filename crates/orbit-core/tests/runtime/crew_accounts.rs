//! [ORB-17288] A crew that sets `env` runs on its own provider account, so
//! its usage-limit holds, readings and budget are its own, and its
//! provider's default login's are not its.
//!
//! The crews are three Claude crews, one of which, `opus-credits`, sets
//! `env` in the global file. Failures are recorded the way a run's worker
//! records them, readings and spend the way a run's telemetry does, and
//! admission is read through `list_backlog_tasks`, the action every local
//! drain runs.

use chrono::{Duration, Utc};
use orbit_core::app::task;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::contract::InvocationInsertParams;
use orbit_types::task::TaskStatus;
use orbit_types::telemetry::{InvocationTrace, ProviderLimitObservation, ProviderLimitSource};
use orbit_types::workflow::{
    PROVIDER_FAILURE_HOLD_EVENT, PROVIDER_FAILURE_HOLD_MARKER, ProviderFailureClass,
    ProviderLimitFailure, provider_failure_text, with_failed_account,
};

use super::provider_failure_hold::{Fixture, fixture_with_global};

/// Two crews on the Claude subscription and one on its own API key.
const GLOBAL: &str = r#"[crews.opus]
provider = "claude"
model = "claude-opus-5-5"

[crews.sonnet]
provider = "claude"
model = "claude-sonnet-5-5"

[crews.opus-credits]
provider = "claude"
model = "claude-opus-5-5"
env = ["ANTHROPIC_API_KEY=CREW_ACCOUNT_FIXTURE_KEY"]
"#;

/// The fixture with `opus-credits`'s env source set, so admission treats it
/// as runnable rather than excluding it as `crew_env_unset` [ORB-20409].
fn fixture(config: &str) -> Fixture {
    // Each scenario row runs alone in an isolated child.
    unsafe {
        std::env::set_var("CREW_ACCOUNT_FIXTURE_KEY", "crew-account-fixture-value");
    }
    fixture_with_global(GLOBAL, config)
}

/// The task's pool holds a crew of each account; `pool` lets a limit hold
/// redraw a task whose crew is its own choice [ORB-14697].
fn workspace(extra: &str) -> String {
    format!(
        "[workflow]\ndefault_crew = \"opus\"\n\
         medium_complexity_crews = [\"opus\", \"opus-credits\"]\n\
         provider_limit_explicit_crews = \"pool\"\n{extra}\n"
    )
}

/// A Claude usage-limit step failure resetting in two hours, as the crew
/// `account` reports it when that is a crew account.
fn usage_limit(account: Option<&str>) -> String {
    let limit = ProviderLimitFailure {
        window: Some("five_hour".into()),
        resets_at: Some(Utc::now() + Duration::hours(2)),
        ..ProviderLimitFailure::default()
    };
    let text = limit.text("claude", "claude provider reported a usage limit");
    let text = match account {
        Some(account) => with_failed_account(&text, account),
        None => text,
    };
    format!("step `implement_one`: {text}")
}

/// A live exhausted Claude `five_hour` reading of `account`, recorded by a
/// run of `crew`.
fn exhausted(account: Option<&str>, crew: &str) -> ProviderLimitObservation {
    ProviderLimitObservation {
        provider: "claude".into(),
        account: account.map(ToOwned::to_owned),
        model: None,
        window: Some("five_hour".into()),
        exhausted: true,
        source: ProviderLimitSource::Event,
        resets_at: Some(Utc::now() + Duration::hours(2)),
        used_percent: Some(100.0),
        window_minutes: Some(300),
        gating: true,
        partial: false,
        observed_at: Utc::now(),
        run_id: None,
        crew: Some(crew.into()),
        detail: String::new(),
    }
}

/// Record a Claude invocation costing `cost` dollars under `account`.
fn spend(fx: &Fixture, account: Option<&str>, cost: f64) {
    fx.runtime
        .stored()
        .insert_invocation_trace_record(&InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: "fixture-run".into(),
            account: account.map(ToOwned::to_owned),
            activity_id: "implement_one".into(),
            agent: "claude".into(),
            provider: Some("claude".into()),
            model: None,
            task_ids: Vec::new(),
            trace: InvocationTrace {
                provider_cost_usd: Some(cost),
                ..InvocationTrace::default()
            },
        })
        .unwrap();
}

/// A limit on the subscription holds only the crews without `env`, and the
/// credits crew takes the task in the same pass; a limit the credits crew
/// reports holds only it. An authentication failure of the credits crew
/// keeps this host off that crew alone.
fn a_usage_limit_holds_only_the_crews_of_the_failing_account() {
    let fx = fixture(&workspace(""));

    let subscription = fx.task("opus");
    let run = fx.admit(&subscription, "opus");
    fx.fail(&run, &usage_limit(None));
    let hold = fx.last_hold(&subscription);
    assert_eq!(hold.class, ProviderFailureClass::Limit);
    assert_eq!(hold.account, None);
    assert_eq!(
        hold.excluded_crews,
        ["opus", "sonnet"],
        "every crew on the subscription, not the credits crew"
    );

    let credits = fx.task("opus-credits");
    let run = fx.admit(&credits, "opus-credits");
    fx.fail(&run, &usage_limit(Some("opus-credits")));
    let hold = fx.last_hold(&credits);
    assert_eq!(hold.account.as_deref(), Some("opus-credits"));
    assert_eq!(
        hold.excluded_crews,
        ["opus-credits"],
        "the credits crew alone"
    );

    assert!(
        fx.admitted(&subscription, &["opus-credits"]) && !fx.admitted(&subscription, &["opus"]),
        "the subscription's limit leaves the credits crew dispatching; allowing the \
         subscription's crew does not allow the credits crew on the same model"
    );
    assert!(
        fx.admitted(&credits, &["opus"]) && !fx.admitted(&credits, &["opus-credits"]),
        "the credits crew's limit leaves the subscription dispatching"
    );

    // An expired key on the credits crew is that crew's outage on this host,
    // not the subscription's.
    let expired = fx.task("opus-credits");
    let run = fx.admit(&expired, "opus-credits");
    let unavailable = with_failed_account(
        &provider_failure_text(
            ProviderFailureClass::Unavailable,
            "claude",
            "claude provider authentication failure (HTTP 401)",
        ),
        "opus-credits",
    );
    fx.fail(&run, &format!("step `implement_one`: {unavailable}"));
    assert_eq!(fx.last_hold(&expired).excluded_crews, ["opus-credits"]);
    let other = fx.task("opus");
    assert!(
        fx.admitted(&other, &["opus"]),
        "the credits crew's outage leaves the subscription crews drawable"
    );
}

/// A reviewer on the credits account can fail without holding the run's
/// healthy subscription account.
fn a_subscription_run_holds_only_its_failing_credits_activity() {
    mixed_account_auth_failure("opus", Some("opus-credits"), &["opus-credits"]);
}

/// A failure without an account token belongs to the default login, even
/// when the run uses an env crew of the same provider.
fn a_credits_run_holds_only_its_failing_subscription_activity() {
    mixed_account_auth_failure("opus-credits", None, &["opus", "sonnet"]);
}

fn mixed_account_auth_failure(run_crew: &str, account: Option<&str>, excluded: &[&str]) {
    let mut fx = fixture(&workspace(""));
    fx.runtime = orbit_core::runtime::with_automation_machine_identity(
        fx.runtime,
        Some("hm_this_host".into()),
    );
    let task = fx.task(run_crew);
    let run = fx.admit(&task, run_crew);
    let failure = provider_failure_text(
        ProviderFailureClass::Unavailable,
        "claude",
        "claude provider authentication failure (HTTP 401)",
    );
    let failure = account.map_or_else(
        || failure.clone(),
        |account| with_failed_account(&failure, account),
    );
    fx.fail(&run, &format!("step `review`: {failure}"));

    let hold = fx.last_hold(&task);
    assert_eq!(hold.class, ProviderFailureClass::Unavailable);
    assert_eq!(hold.provider.as_deref(), Some("claude"));
    assert_eq!(hold.account.as_deref(), account);
    assert_eq!(hold.machine.as_deref(), Some("hm_this_host"));
    assert_eq!(hold.excluded_crews, excluded);
    assert!(
        fx.admitted(&task, &[run_crew]),
        "the run's healthy account can take the held task"
    );

    let store = fx.runtime.stored().sqlite_store().unwrap();
    let outages = store
        .read()
        .unwrap()
        .provider_limit()
        .list_outages(Utc::now())
        .unwrap();
    let mut outage_crews = outages
        .iter()
        .map(|outage| outage.crew.as_str())
        .collect::<Vec<_>>();
    outage_crews.sort();
    assert_eq!(
        outage_crews, excluded,
        "only the failing account has host outages"
    );
    for outage in &outages {
        assert_eq!(outage.provider.as_deref(), Some("claude"));
        assert_eq!(outage.run_id, run);
        assert_eq!(
            outage.until.timestamp_micros(),
            hold.not_before.timestamp_micros()
        );
    }

    // Remove the task hold from admission: later tasks must still avoid
    // the failing account because its outage is stored on this host.
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
    for crew in ["opus", "sonnet", "opus-credits"] {
        let later = fx.task(crew);
        let admitted = fx.admitted(&later, &[crew]);
        assert_eq!(
            admitted,
            !excluded.contains(&crew),
            "later {crew} tasks avoid only the failing account: {:?}",
            (!admitted).then(|| fx.exclusion(&later, &[crew]))
        );
    }
}

/// A hold stored before accounts were named carries no account and keeps
/// excluding exactly the crews it lists, the credits crew included.
fn a_hold_stored_before_accounts_were_named_applies_as_written() {
    let fx = fixture(&workspace(""));
    let task = fx.task("opus");
    let not_before = (Utc::now() + Duration::hours(2)).to_rfc3339();
    let legacy = format!(
        "{PROVIDER_FAILURE_HOLD_MARKER} {{\"class\":\"limit\",\"provider\":\"claude\",\
         \"excluded_crews\":[\"opus\",\"opus-credits\",\"sonnet\"],\
         \"not_before\":\"{not_before}\",\"run_id\":\"jrun-legacy\"}} legacy fixture hold"
    );
    for (status, event, note) in [
        (TaskStatus::InProgress, None, None),
        (
            TaskStatus::Backlog,
            Some(PROVIDER_FAILURE_HOLD_EVENT.to_string()),
            Some(legacy),
        ),
    ] {
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &task,
                TaskAutomationUpdate {
                    status: Some(status),
                    status_event: event,
                    status_note: note,
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let hold = fx.last_hold(&task);
    assert_eq!(hold.account, None);
    assert!(
        !fx.admitted(&task, &["opus-credits"]),
        "the stored hold still excludes every crew it names"
    );
    assert_eq!(
        fx.exclusion(&task, &[])["reason"],
        "provider_backoff",
        "every crew the task may run as is held"
    );
}

/// A reading of the subscription's window limits its crews and not the
/// credits crew, even when the credits crew's run recorded it before
/// accounts were named; a reading of the credits account limits it alone.
fn a_default_login_reading_does_not_limit_a_crew_account() {
    let fx = fixture(&workspace(""));
    let task = fx.tagged_task(&[], None).id;
    orbit_core::runtime::record_provider_limit(
        fx.runtime.stored(),
        &exhausted(None, "opus-credits"),
    )
    .unwrap();
    let view = task::provider_limits_view(fx.runtime.host(), Utc::now());
    for crew in ["opus", "sonnet"] {
        assert!(
            view.crew(crew).is_some_and(|limit| limit.gated),
            "{crew}: {view:?}"
        );
    }
    assert!(view.crew("opus-credits").is_none(), "{view:?}");
    assert_eq!(
        fx.exclusion(&task, &["sonnet"])["crew"],
        "opus-credits",
        "the pool draw skips the limited subscription crew"
    );

    orbit_core::runtime::record_provider_limit(
        fx.runtime.stored(),
        &exhausted(Some("opus-credits"), "opus-credits"),
    )
    .unwrap();
    let view = task::provider_limits_view(fx.runtime.host(), Utc::now());
    let credits = view
        .crew("opus-credits")
        .expect("the account's own reading");
    assert!(credits.gated);
    assert_eq!(credits.account.as_deref(), Some("opus-credits"));
    let status = view
        .providers
        .iter()
        .find(|status| status.account.as_deref() == Some("opus-credits"))
        .expect("the crew account has its own status");
    assert_eq!(
        (status.label(), status.crews.as_slice(), status.gated),
        (
            "claude/opus-credits".to_string(),
            ["opus-credits".to_string()].as_slice(),
            true
        )
    );
    assert_eq!(fx.exclusion(&task, &[])["reason"], "provider_limit");
}

/// A crew budget reads only that crew account's spend: the subscription's
/// spend leaves it at zero, its own gates it at the threshold, and it gates
/// nothing on the subscription.
fn a_crew_budget_gates_the_crew_from_its_own_ledger_spend() {
    let fx = fixture(&workspace(
        "provider_limit_budgets = [\"opus-credits:200usd/30d\"]",
    ));
    let task = fx.tagged_task(&[], None).id;
    spend(&fx, None, 5_000.0);
    let credits = |fx: &Fixture| {
        task::provider_limits_view(fx.runtime.host(), Utc::now())
            .crew("opus-credits")
            .cloned()
            .expect("the budget reads the crew account")
    };
    let limit = credits(&fx);
    assert_eq!(
        (limit.used_percent, limit.gated),
        (Some(0.0), false),
        "the subscription's spend is not the account's"
    );

    spend(&fx, Some("opus-credits"), 150.0);
    assert_eq!(credits(&fx).used_percent, Some(75.0));

    spend(&fx, Some("opus-credits"), 40.0);
    let limit = credits(&fx);
    assert!(limit.gated, "95% of the budget is at the 90% threshold");
    let view = task::provider_limits_view(fx.runtime.host(), Utc::now());
    assert!(
        view.crew("opus").is_none(),
        "the budget gates nothing on the subscription: {view:?}"
    );
    assert_eq!(
        fx.exclusion(&task, &["sonnet"])["crew"],
        "opus",
        "the pool draw skips the budgeted crew"
    );
}

/// Two model crews that set the same credential share the default-login
/// usage-bar row. A crew with a different credential stays its own account,
/// and a provider that still has a default-login crew marks nobody.
fn shared_credential_model_crews_merge_on_the_usage_bar() {
    // SAFETY: scenario_table! runs this row alone in its own `--exact` child (see
    // scenarios::run), so no other test thread reads these variables.
    unsafe {
        std::env::set_var("SHARED_CLAUDE_KEY", "shared-claude-fixture");
        std::env::set_var("CREDITS_CLAUDE_KEY", "credits-claude-fixture");
    }
    let fx = fixture_with_global(
        r#"[crews.fable]
provider = "claude"
model = "claude-fable"
env = ["ANTHROPIC_API_KEY=SHARED_CLAUDE_KEY"]

[crews.haiku]
provider = "claude"
model = "claude-haiku"
env = ["ANTHROPIC_API_KEY=SHARED_CLAUDE_KEY"]

[crews.opus-credits]
provider = "claude"
model = "claude-opus"
env = ["ANTHROPIC_API_KEY=CREDITS_CLAUDE_KEY"]
"#,
        "[workflow]\ndefault_crew = \"fable\"\n",
    );
    let now = Utc::now();
    orbit_core::runtime::record_provider_limit(
        fx.runtime.stored(),
        &ProviderLimitObservation {
            provider: "claude".into(),
            account: None,
            model: None,
            window: Some("seven_day".into()),
            exhausted: false,
            source: ProviderLimitSource::Event,
            resets_at: Some(now + Duration::days(7)),
            used_percent: Some(19.0),
            window_minutes: Some(10080),
            gating: true,
            partial: false,
            observed_at: now,
            run_id: None,
            crew: None,
            detail: String::new(),
        },
    )
    .unwrap();
    let view = task::provider_limits_view(fx.runtime.host(), Utc::now());
    let status = |account: Option<&str>| {
        view.providers
            .iter()
            .find(|status| status.provider == "claude" && status.account.as_deref() == account)
            .unwrap_or_else(|| panic!("missing claude account {account:?} in {view:?}"))
    };
    assert!(status(Some("fable")).shares_default_login);
    assert!(status(Some("haiku")).shares_default_login);
    assert!(!status(Some("opus-credits")).shares_default_login);
    assert!(
        view.providers.iter().all(|status| status.account.is_some()),
        "readiness and doctor keep one status per crew account: {view:?}"
    );
    assert_eq!(
        status(Some("fable")).usage.pressure,
        1.0,
        "a per-crew status does not take the default login's reading"
    );
    let bar = view
        .bar_pressures
        .iter()
        .find(|status| status.provider == "claude" && status.account.is_none())
        .expect("the bar has the shared login's pressure");
    assert!(!bar.shares_default_login);
    let window = bar
        .usage
        .pressure_window
        .as_ref()
        .expect("the bar pressure is the weekly reading");
    assert_eq!(
        (window.used_percent, window.window.as_deref()),
        (19.0, Some("seven_day"))
    );
    assert!(
        bar.usage.pressure < 1.0,
        "19% of the week used is below neutral: {}",
        bar.usage.pressure
    );

    let plain = fixture(&workspace(""));
    let plain_view = task::provider_limits_view(plain.runtime.host(), Utc::now());
    assert!(
        plain_view
            .providers
            .iter()
            .all(|status| !status.shares_default_login),
        "a default-login crew keeps env accounts unmarked: {plain_view:?}"
    );
    assert_eq!(plain_view.bar_pressures.len(), plain_view.providers.len());
}

/// Antigravity records every weekly window under a model scope and never
/// account-wide. Readiness and doctor keep all scoped windows, while the
/// dashboard bar excludes Antigravity Claude and GPT (`3p-*`) windows before
/// choosing weekly pressure [ORB-25981] [ORB-38462].
fn scoped_weekly_windows_set_the_provider_pressure() {
    let fx = fixture_with_global(
        "[crews.flash]\nprovider = \"antigravity\"\nmodel = \"gemini-3.8-flash-high\"\n\
         [crews.opus]\nprovider = \"claude\"\nmodel = \"opus\"\n",
        "[workflow]\ndefault_crew = \"flash\"\n",
    );
    let now = Utc::now();
    let weekly =
        |provider: &str, scope: Option<&str>, window: &str, used: f64| ProviderLimitObservation {
            provider: provider.into(),
            account: None,
            model: scope.map(ToOwned::to_owned),
            window: Some(window.into()),
            exhausted: false,
            source: ProviderLimitSource::Event,
            resets_at: Some(now + Duration::days(7)),
            used_percent: Some(used),
            window_minutes: Some(10080),
            gating: true,
            partial: false,
            observed_at: now,
            run_id: None,
            crew: None,
            detail: String::new(),
        };
    orbit_core::runtime::record_provider_limit(
        fx.runtime.stored(),
        &weekly("antigravity", Some("claude"), "3p-weekly", 100.0),
    )
    .unwrap();
    orbit_core::runtime::record_provider_limit(
        fx.runtime.stored(),
        &weekly("antigravity", Some("gpt"), "3p-weekly", 100.0),
    )
    .unwrap();
    orbit_core::runtime::record_provider_limit(
        fx.runtime.stored(),
        &weekly("claude", None, "seven_day", 20.0),
    )
    .unwrap();

    // With only hidden Antigravity windows, the bar reads neutral (no invented
    // weekly window) while readiness (`providers`) and standalone Claude stay intact.
    let hidden_only = task::provider_limits_view(fx.runtime.host(), Utc::now());
    let hidden_bar = hidden_only
        .bar_pressures
        .iter()
        .find(|status| status.provider == "antigravity" && status.account.is_none())
        .unwrap_or_else(|| panic!("missing antigravity bar row in {hidden_only:?}"));
    assert_eq!(hidden_bar.usage.pressure, 1.0);
    assert!(
        hidden_bar.usage.pressure_window.is_none(),
        "only hidden windows must not invent a bar weekly window: {hidden_bar:?}"
    );
    let hidden_provider = hidden_only
        .providers
        .iter()
        .find(|status| status.provider == "antigravity" && status.account.is_none())
        .unwrap();
    assert_eq!(
        hidden_provider
            .usage
            .pressure_window
            .as_ref()
            .and_then(|window| window.window.as_deref()),
        Some("3p-weekly"),
        "readiness keeps raw Antigravity pressure windows"
    );
    let claude_bar = hidden_only
        .bar_pressures
        .iter()
        .find(|status| status.provider == "claude" && status.account.is_none())
        .unwrap();
    assert_eq!(
        claude_bar
            .usage
            .pressure_window
            .as_ref()
            .and_then(|window| window.window.as_deref()),
        Some("seven_day")
    );

    // With Gemini weekly present alongside 100% 3p windows, the bar selects Gemini.
    orbit_core::runtime::record_provider_limit(
        fx.runtime.stored(),
        &weekly("antigravity", Some("gemini"), "gemini-weekly", 7.0),
    )
    .unwrap();
    let mixed = task::provider_limits_view(fx.runtime.host(), Utc::now());
    let mixed_bar = mixed
        .bar_pressures
        .iter()
        .find(|status| status.provider == "antigravity" && status.account.is_none())
        .unwrap_or_else(|| panic!("missing antigravity row in {mixed:?}"));
    let mixed_window = mixed_bar
        .usage
        .pressure_window
        .as_ref()
        .unwrap_or_else(|| panic!("no weekly pressure beside live readings: {mixed_bar:?}"));
    assert_eq!(
        (
            mixed_window.window.as_deref(),
            mixed_window.scope.as_deref(),
            mixed_window.used_percent
        ),
        (Some("gemini-weekly"), Some("gemini"), 7.0),
        "bar pressure uses Gemini weekly when 3p windows are hidden"
    );
    assert!(
        (mixed_bar.usage.pressure - 0.93).abs() < 0.001,
        "(1 - 0.07) over a full week left: {}",
        mixed_bar.usage.pressure
    );

    // Another non-hidden scoped Gemini window (argon) still participates in the minimum.
    orbit_core::runtime::record_provider_limit(
        fx.runtime.stored(),
        &weekly(
            "antigravity",
            Some("argon"),
            "gemini-argon-wtu-weekly",
            80.0,
        ),
    )
    .unwrap();
    let argon = task::provider_limits_view(fx.runtime.host(), Utc::now());
    let argon_bar = argon
        .bar_pressures
        .iter()
        .find(|status| status.provider == "antigravity" && status.account.is_none())
        .unwrap();
    let argon_window = argon_bar.usage.pressure_window.as_ref().unwrap();
    assert_eq!(
        (argon_window.window.as_deref(), argon_window.used_percent),
        (Some("gemini-argon-wtu-weekly"), 80.0),
        "the binding window is the most used non-hidden scoped weekly window"
    );
    assert!(
        (argon_bar.usage.pressure - 0.2).abs() < 0.001,
        "(1 - 0.80) over a full week left: {}",
        argon_bar.usage.pressure
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    crew_account_scenarios,
    a_subscription_run_holds_only_its_failing_credits_activity,
    a_credits_run_holds_only_its_failing_subscription_activity,
    a_usage_limit_holds_only_the_crews_of_the_failing_account,
    a_hold_stored_before_accounts_were_named_applies_as_written,
    a_default_login_reading_does_not_limit_a_crew_account,
    a_crew_budget_gates_the_crew_from_its_own_ledger_spend,
    shared_credential_model_crews_merge_on_the_usage_bar,
    scoped_weekly_windows_set_the_provider_pressure
);
