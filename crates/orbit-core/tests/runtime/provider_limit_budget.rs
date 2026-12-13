//! [ORB-14699] An operator-declared budget gates a provider that reports no
//! usage, from the spend this host's invocation ledger holds for it.
//!
//! Invocations are recorded the way a run's telemetry records them, then moved
//! to a known age. Gating is read from `orbit run readiness` and the shared
//! provider-limit view.

use chrono::{DateTime, Duration, Utc};
use orbit_core::app::run::ShipMode;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::OrbitRuntime;
use orbit_core::runtime::WorkspaceRuntimeBinding;
use orbit_store::contract::InvocationInsertParams;
use orbit_types::task::{TaskComplexity, TaskStatus};
use orbit_types::telemetry::{
    InvocationTrace, ProviderLimitObservation, ProviderLimitSource, TokenUsage,
};
use serde_json::Value;
use tempfile::TempDir;

/// A grok and an antigravity crew as the hard pool, with `workflow_extra`
/// under `[workflow]`.
fn config(workflow_extra: &str) -> String {
    format!(
        "[workflow]\ndefault_crew = \"sol\"\nhard_complexity_crews = [\"groky\"]\n\
         {workflow_extra}\n\n\
         [crews.groky]\nprovider = \"grok\"\nmodel = \"grok-4.7\"\n\n\
         [crews.gravity]\nprovider = \"antigravity\"\nmodel = \"gemini-3.8-flash-high\"\n\n\
         [crews.sol]\nprovider = \"codex\"\nmodel = \"sol-model\"\n\n\
         [review]\nbefore_pr = false\n"
    )
}

struct Fixture {
    _root: TempDir,
    runtime: OrbitRuntime,
}

impl Fixture {
    fn new(config: &str) -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        std::fs::create_dir_all(root.path().join("global/resources/jobs")).unwrap();
        std::fs::create_dir_all(root.path().join("repo/.orbit")).unwrap();
        std::fs::write(root.path().join("repo/.orbit/config.toml"), config).unwrap();
        let repo = root.path().join("repo");
        let runtime = orbit_core::runtime::with_host_resource_probe(
            orbit_core::composition::from_roots_with_binding(
                &root.path().join("global"),
                &repo.join(".orbit"),
                WorkspaceRuntimeBinding {
                    logical_workspace_id: "ws_provider_budget".into(),
                    task_partition_id: "ws_provider_budget".into(),
                    owner_machine_id: None,
                    checkout_role: None,
                    repo_root: repo,
                    ship_mode: ShipMode::Local,
                    base_branch: Some("main".into()),
                },
            )
            .unwrap(),
            super::dispatch_admission::PressureProbe::calm(),
        );
        Self {
            _root: root,
            runtime,
        }
    }

    /// Record an invocation of `provider` and move it to `age` ago.
    fn spend(
        &self,
        provider: &str,
        agent: &str,
        tokens: (u64, u64),
        cost: Option<f64>,
        age: Duration,
    ) -> DateTime<Utc> {
        self.runtime
            .insert_invocation_trace_record(&InvocationInsertParams {
                agent_execution_id: None,
                job_run_id: "fixture-run".into(),
                account: None,
                activity_id: "implement_one".into(),
                agent: agent.into(),
                provider: Some(provider.into()),
                model: None,
                task_ids: Vec::new(),
                trace: InvocationTrace {
                    usage: TokenUsage {
                        input: tokens.0,
                        output: tokens.1,
                        ..TokenUsage::default()
                    },
                    provider_cost_usd: cost,
                    ..InvocationTrace::default()
                },
            })
            .unwrap();
        let at = Utc::now() - age;
        rusqlite::Connection::open(self.runtime.global_root().join("orbit.db"))
            .unwrap()
            .execute(
                "UPDATE invocations SET ts = ?1 WHERE id = (SELECT MAX(id) FROM invocations)",
                [at.to_rfc3339()],
            )
            .unwrap();
        at
    }

    fn grok(&self, cost: f64, age: Duration) -> DateTime<Utc> {
        self.spend("grok", "grok", (1_000, 100), Some(cost), age)
    }

    /// The live readings of `provider` in the shared view.
    fn readings(&self, provider: &str) -> Vec<orbit_core::app::task::ProviderLimitReading> {
        task::provider_limits_view(self.runtime.host(), Utc::now())
            .provider_readings(provider, None)
            .cloned()
            .collect()
    }

    fn task(&self) -> String {
        task::add_task(
            self.runtime.run(),
            TaskAddParams {
                title: "Provider budget fixture".into(),
                description: "A task whose crew's provider is near its budget.".into(),
                acceptance_criteria: vec!["Delivered.".into()],
                plan: "1. Deliver it.".into(),
                complexity: TaskComplexity::Hard,
                context_files: vec!["dir:.".into()],
                task_type: Some(orbit_types::task::TaskType::Chore),
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    /// `task`'s entry in `orbit run readiness --json`.
    fn readiness(&self, task: &str) -> Value {
        let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
            self.runtime.run(),
            &[],
            None,
            50,
            &[],
        )
        .unwrap();
        readiness["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["task_id"] == task)
            .cloned()
            .unwrap_or_else(|| panic!("{task} missing from readiness: {readiness}"))
    }

    fn stored_reading(
        &self,
        source: ProviderLimitSource,
        exhausted: bool,
        used_percent: Option<f64>,
        resets_at: DateTime<Utc>,
    ) {
        self.stored_reading_at(source, exhausted, used_percent, resets_at, Utc::now());
    }

    fn stored_reading_at(
        &self,
        source: ProviderLimitSource,
        exhausted: bool,
        used_percent: Option<f64>,
        resets_at: DateTime<Utc>,
        observed_at: DateTime<Utc>,
    ) {
        orbit_core::runtime::record_provider_limit(
            self.runtime.stored(),
            &ProviderLimitObservation {
                provider: "grok".into(),
                account: None,
                model: None,
                window: Some("session".into()),
                exhausted,
                source,
                resets_at: Some(resets_at),
                used_percent,
                window_minutes: None,
                gating: true,
                partial: false,
                observed_at,
                run_id: None,
                crew: None,
                detail: String::new(),
            },
        )
        .unwrap();
    }
}

fn spend_at_the_threshold_gates_until_the_oldest_spend_ages_out() {
    let fx = Fixture::new(&config("provider_limit_budgets = [\"grok:30usd/5h\"]"));
    let task = fx.task();
    // $27 of $30 in the trailing 5h is 90%; the $50 outside the window and the
    // other provider's spend count for nothing.
    let oldest = fx.grok(12.0, Duration::hours(4));
    fx.grok(15.0, Duration::hours(2));
    fx.grok(50.0, Duration::hours(6));
    fx.spend("codex", "codex", (1, 1), Some(80.0), Duration::hours(1));

    let [reading] = fx.readings("grok").try_into().unwrap();
    assert_eq!(reading.source, ProviderLimitSource::Ledger);
    assert_eq!(reading.used_percent, Some(90.0));
    assert!(
        reading.gated && reading.gating && !reading.partial,
        "{reading:?}"
    );
    assert_eq!(
        serde_json::to_value(reading.threshold).unwrap(),
        serde_json::json!(90)
    );
    assert_eq!(reading.crews, ["groky"]);
    assert_eq!(
        reading.resets_at,
        Some(oldest + Duration::hours(5)),
        "the reset is when the oldest qualifying spend leaves the window"
    );

    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "provider_limit", "{entry}");
    let detail = entry["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("grok 5h budget at 90% (limit 90%) until ")
            && detail.ends_with("crews groky skipped"),
        "{detail}"
    );
}

fn a_monthly_ledger_gate_uses_its_spend_expiry_across_snapshots() {
    let fx = Fixture::new(&config("provider_limit_budgets = [\"grok:30usd/30d\"]"));
    let task = fx.task();
    let oldest = fx.grok(27.0, Duration::days(1));
    let reset = oldest + Duration::days(30);
    let initial = Utc::now();
    let intermediate = initial + Duration::hours(7);
    assert!(
        reset > intermediate,
        "reset must be more than six hours away"
    );

    let [reading] = fx.readings("grok").try_into().unwrap();
    assert_eq!(reading.source, ProviderLimitSource::Ledger, "{reading:?}");
    assert!(reading.gated, "{reading:?}");
    assert_eq!(reading.resets_at, Some(reset));
    assert_eq!(reading.until, reset, "{reading:?}");

    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "provider_limit", "{entry}");
    assert!(
        entry["detail"]
            .as_str()
            .unwrap()
            .contains(&reset.to_rfc3339()),
        "readiness must expose the spend expiry {reset}: {entry}"
    );

    let view = task::provider_limits_view(fx.runtime.host(), intermediate);
    let [reading] = view
        .provider_readings("grok", None)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert!(
        reading.gated,
        "ledger spend remains at threshold: {reading:?}"
    );
    assert_eq!(reading.until, reset, "{reading:?}");
}

fn stored_readings_keep_the_refresh_cap_and_exhausted_lifetime() {
    let observed_at = Utc::now() - Duration::hours(1);
    let reset = observed_at + Duration::days(1);
    let intermediate = observed_at + Duration::hours(7);

    let stored = Fixture::new(&config(""));
    stored.stored_reading_at(
        ProviderLimitSource::Event,
        false,
        Some(95.0),
        reset,
        observed_at,
    );
    let now = Utc::now();
    let view = task::provider_limits_view(stored.runtime.host(), now);
    let [reading] = view
        .provider_readings("grok", None)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert!(reading.gated, "{reading:?}");
    assert_eq!(reading.until, reading.observed_at + Duration::hours(6));

    let later = task::provider_limits_view(stored.runtime.host(), intermediate);
    let [reading] = later
        .provider_readings("grok", None)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert!(
        !reading.gated,
        "stored non-exhausted reading expired: {reading:?}"
    );

    let exhausted = Fixture::new(&config(""));
    let exhausted_observed_at = Utc::now() - Duration::hours(1);
    let exhausted_reset = exhausted_observed_at + Duration::days(1);
    exhausted.stored_reading_at(
        ProviderLimitSource::Event,
        true,
        None,
        exhausted_reset,
        exhausted_observed_at,
    );
    let later = task::provider_limits_view(
        exhausted.runtime.host(),
        exhausted_observed_at + Duration::hours(7),
    );
    let [reading] = later
        .provider_readings("grok", None)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert!(
        reading.gated,
        "exhausted readings keep their reset: {reading:?}"
    );
    assert_eq!(reading.until, reading.resets_at.unwrap(), "{reading:?}");
}

fn spend_below_the_threshold_gates_nothing() {
    let fx = Fixture::new(&config("provider_limit_budgets = [\"grok:30usd/5h\"]"));
    let task = fx.task();
    fx.grok(12.0, Duration::hours(4));
    fx.grok(8.0, Duration::hours(2));

    let [reading] = fx.readings("grok").try_into().unwrap();
    assert!(
        reading
            .used_percent
            .is_some_and(|used| (used - 66.666).abs() < 0.01),
        "{reading:?}"
    );
    assert!(!reading.gated && reading.resets_at.is_none(), "{reading:?}");
    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], true, "$20 of $30 is under 90%: {entry}");
}

fn an_empty_budget_window_reports_positive_zero() {
    let fx = Fixture::new(&config("provider_limit_budgets = [\"grok:30usd/5h\"]"));

    let [reading] = fx.readings("grok").try_into().unwrap();
    let used = reading.used_percent.unwrap();
    assert_eq!(
        used, 0.0,
        "an empty ledger window has no spend: {reading:?}"
    );
    assert!(
        used.is_sign_positive(),
        "zero spend must not be negative zero: {reading:?}"
    );
    let description = reading.describe(Utc::now());
    assert!(description.contains("0%"), "{description}");
    assert!(!description.contains("-0%"), "{description}");

    let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        fx.runtime.run(),
        &[],
        None,
        50,
        &[],
    )
    .unwrap();
    let json_reading = readiness["provider_limits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["provider"] == "grok")
        .unwrap();
    let json_used = json_reading["used_percent"].as_f64().unwrap();
    assert_eq!(json_used, 0.0, "{json_reading}");
    assert!(json_used.is_sign_positive(), "{json_reading}");
    assert_eq!(json_reading["used_percent"].to_string(), "0.0");
}

fn a_token_budget_counts_the_providers_tokens_and_resets_with_the_oldest() {
    let fx = Fixture::new(&config(
        "provider_limit_budgets = [\"antigravity:1000tokens/1d\"]",
    ));
    // Antigravity rows carry the model family as their agent and no cost.
    let oldest = fx.spend(
        "antigravity",
        "gemini",
        (200, 100),
        None,
        Duration::hours(20),
    );
    fx.spend(
        "antigravity",
        "gemini",
        (400, 200),
        None,
        Duration::hours(2),
    );
    fx.spend("gemini", "gemini", (5_000, 5_000), None, Duration::hours(1));

    let [reading] = fx.readings("antigravity").try_into().unwrap();
    assert_eq!(reading.used_percent, Some(90.0));
    assert!(reading.gated, "{reading:?}");
    assert!(
        !reading.partial,
        "a token budget needs no cost: {reading:?}"
    );
    assert_eq!(reading.crews, ["gravity"]);
    assert_eq!(
        reading.resets_at,
        Some(oldest + Duration::hours(24)),
        "the oldest 300 tokens age out first, leaving 60%"
    );
    assert!(fx.readings("gemini").is_empty());
}

fn a_dollar_budget_marks_the_reading_partial_when_invocations_lack_a_cost() {
    let fx = Fixture::new(&config("provider_limit_budgets = [\"grok:30usd/5h\"]"));
    fx.grok(27.0, Duration::hours(1));
    let [reading] = fx.readings("grok").try_into().unwrap();
    assert!(!reading.partial, "{reading:?}");

    fx.spend("grok", "grok", (900_000, 1), None, Duration::hours(2));
    let [reading] = fx.readings("grok").try_into().unwrap();
    assert_eq!(
        reading.used_percent,
        Some(90.0),
        "uncosted spend counts for nothing"
    );
    assert!(reading.partial, "{reading:?}");
    let line = reading.describe(Utc::now());
    assert!(
        line.contains("partial: some invocations report no cost"),
        "{line}"
    );
}

fn a_reported_reading_or_limit_failure_takes_precedence_over_the_ledger() {
    let fx = Fixture::new(&config("provider_limit_budgets = [\"grok:30usd/5h\"]"));
    let task = fx.task();
    fx.grok(29.0, Duration::hours(1));
    assert_eq!(fx.readings("grok")[0].source, ProviderLimitSource::Ledger);

    // The provider's own low reading stands in for the ledger's 97%.
    fx.stored_reading(
        ProviderLimitSource::Event,
        false,
        Some(10.0),
        Utc::now() + Duration::hours(2),
    );
    let [reading] = fx.readings("grok").try_into().unwrap();
    assert_eq!(reading.source, ProviderLimitSource::Event, "{reading:?}");
    assert!(!reading.gated, "{reading:?}");
    assert_eq!(fx.readiness(&task)["eligible"], true);

    // A limit failure gates by its own reset, not the ledger's.
    let reset = Utc::now() + Duration::minutes(45);
    fx.stored_reading(ProviderLimitSource::Error, true, None, reset);
    let [reading] = fx.readings("grok").try_into().unwrap();
    assert_eq!(reading.source, ProviderLimitSource::Error, "{reading:?}");
    assert!(reading.gated, "{reading:?}");
    assert_eq!(fx.readiness(&task)["reason"], "provider_limit");

    // Once the failure's reading lapses the ledger speaks again.
    fx.stored_reading(
        ProviderLimitSource::Error,
        true,
        None,
        Utc::now() - Duration::seconds(1),
    );
    let [reading] = fx.readings("grok").try_into().unwrap();
    assert_eq!(reading.source, ProviderLimitSource::Ledger, "{reading:?}");
    assert!(reading.gated, "{reading:?}");
}

/// [ORB-16371] `off` does not retune a budget reading. Spend at the default
/// 90% still produces the same used percent and reset, and the reading does
/// not limit the crew.
fn an_off_override_shows_the_budget_reading_without_gating_it() {
    let fx = Fixture::new(&config(
        "provider_limit_budgets = [\"grok:30usd/5h\"]\n\
         provider_limit_overrides = [\"grok:off\"]",
    ));
    let task = fx.task();
    let oldest = fx.grok(12.0, Duration::hours(4));
    fx.grok(15.0, Duration::hours(2));

    let [reading] = fx.readings("grok").try_into().unwrap();
    assert_eq!(reading.source, ProviderLimitSource::Ledger);
    assert_eq!(reading.used_percent, Some(90.0));
    assert!(!reading.gated, "{reading:?}");
    assert_eq!(
        serde_json::to_value(reading.threshold).unwrap(),
        serde_json::json!("off")
    );
    assert_eq!(
        reading.resets_at,
        Some(oldest + Duration::hours(5)),
        "the reset still follows the default percent"
    );
    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], true, "{entry}");
    assert_ne!(entry["reason"], "provider_limit", "{entry}");
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    spend_at_the_threshold_gates_until_the_oldest_spend_ages_out_scenarios,
    spend_at_the_threshold_gates_until_the_oldest_spend_ages_out,
    a_monthly_ledger_gate_uses_its_spend_expiry_across_snapshots,
    stored_readings_keep_the_refresh_cap_and_exhausted_lifetime,
    spend_below_the_threshold_gates_nothing,
    an_off_override_shows_the_budget_reading_without_gating_it,
    an_empty_budget_window_reports_positive_zero,
    a_token_budget_counts_the_providers_tokens_and_resets_with_the_oldest,
    a_dollar_budget_marks_the_reading_partial_when_invocations_lack_a_cost,
    a_reported_reading_or_limit_failure_takes_precedence_over_the_ledger
);
