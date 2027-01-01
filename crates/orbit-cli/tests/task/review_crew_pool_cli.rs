//! `operation.review_crew` as a pool [ORB-15195]: each after-landing batch's
//! review task draws one crew, preferring one that did not implement the
//! landed work and skipping one whose provider is at its usage limit, and
//! `orbit config show` and `orbit doctor` show the pool.

use chrono::{Duration, Utc};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_types::task::TaskComplexity;
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};
use serde_json::Value;

use crate::auto_task_lifecycle_cli::git;
use crate::isolated_cli_fixture::Fixture;
use crate::review_after_landing_cli::{
    commit, doctor_row, enable_review_crew, in_isolated_child, land_tasks_and_evaluate,
    open_runtime, retarget, set_policy, toggle, trigger,
};

/// The two pool members, on different providers.
const POOL: &str = r#"["sol", "grok"]"#;

/// A single weighted member: a pool of one crew with a positive weight.
const WEIGHTED_SINGLETON: &str = r#"["sol:3"]"#;

/// A fresh workspace reviewing after landing through `pool`, with
/// `pre_landing` as its pre-landing reviewer pool when one is named and a
/// usage-limit reading on `limited_provider` when one is named; the review
/// task minted for a delivery `implementer` landed.
fn minted_review(
    pool: &str,
    pre_landing: Option<&str>,
    implementer: &str,
    limited_provider: Option<&str>,
) -> (Fixture, Value) {
    minted_review_with_bands(pool, None, pre_landing, implementer, limited_provider)
}

fn minted_review_with_bands(
    pool: &str,
    auto_effort_bands: Option<&str>,
    pre_landing: Option<&str>,
    implementer: &str,
    limited_provider: Option<&str>,
) -> (Fixture, Value) {
    let fixture = Fixture::new();
    enable_review_crew(&fixture);
    set_policy(&fixture, "crews.sol.enabled", "true");
    set_policy(&fixture, "crews.grok.enabled", "true");
    if let Some(bands) = auto_effort_bands {
        set_policy(&fixture, "workflow.auto_effort.bands", bands);
    }
    set_policy(&fixture, "workflow.purpose_crews.review", pool);
    if let Some(pre_landing) = pre_landing {
        set_policy(&fixture, "crews.haiku.enabled", "true");
        set_policy(
            &fixture,
            "workflow.purpose_crews.pre_landing_review",
            pre_landing,
        );
    }
    git(&fixture, &["checkout", "-b", "fixture-delivery"]);
    commit(&fixture, "baseline\n");
    retarget(&fixture, &trigger());
    toggle(&fixture, "on");

    let runtime = open_runtime(&fixture);
    if let Some(provider) = limited_provider {
        orbit_core::runtime::record_provider_limit(
            runtime.stored(),
            &ProviderLimitObservation {
                provider: provider.into(),
                account: None,
                model: None,
                window: None,
                exhausted: true,
                source: ProviderLimitSource::Error,
                resets_at: Some(Utc::now() + Duration::hours(4)),
                used_percent: None,
                window_minutes: None,
                gating: true,
                partial: false,
                observed_at: Utc::now(),
                run_id: None,
                crew: None,
                detail: "Usage limit reached.".into(),
            },
        )
        .unwrap();
    }
    let implemented = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Implemented work".into(),
            description: "The delivery a pooled reviewer reviews.".into(),
            acceptance_criteria: vec!["Delivered.".into()],
            plan: "1. Deliver it.".into(),
            context_files: vec!["file:fixture.txt".into()],
            complexity: TaskComplexity::Low,
            crew: Some(implementer.into()),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let review = land_tasks_and_evaluate(&fixture, &runtime, "landed\n", &[implemented])
        .expect("an enabled consumer mints a review task for the landed batch");
    let task = fixture.json(&["task", "show", &review, "--json"]);
    (fixture, task)
}

#[test]
fn each_batch_is_reviewed_by_a_pool_crew_that_did_not_implement_it() {
    const TEST: &str =
        "review_crew_pool_cli::each_batch_is_reviewed_by_a_pool_crew_that_did_not_implement_it";
    if !in_isolated_child(TEST) {
        return;
    }

    for (implementer, reviewer) in [("sol", "grok"), ("grok", "sol")] {
        let (_, task) = minted_review(POOL, None, implementer, None);
        assert_eq!(
            task["crew"], reviewer,
            "work {implementer} implemented is reviewed by {reviewer}: {task}"
        );
        assert_eq!(
            task["crew_source"], "workflow.purpose_crews.review",
            "{task}"
        );
    }

    // The independent crew's provider is at its limit, so the pool falls
    // back to the other member rather than holding the review.
    let (fixture, task) = minted_review(POOL, None, "sol", Some("grok"));
    assert_eq!(task["crew"], "sol", "a limited crew is skipped: {task}");

    let config = fixture.json(&["config", "show", "--json"]);
    let health = &config["review"]["after_landing"]["health"];
    assert_eq!(
        health["crew_pool"],
        serde_json::json!(["grok", "sol"]),
        "{config}"
    );
    assert!(health["crew_error"].is_null(), "{config}");
    let before_pr = &config["review"]["before_pr"];
    assert_eq!(
        before_pr["crews"],
        serde_json::json!(["grok", "sol"]),
        "{config}"
    );
    assert!(before_pr["crew_selection"].is_string(), "{config}");
    assert_eq!(
        before_pr["crew_key"], "workflow.purpose_crews.review",
        "an unset pre-landing pool falls back to the review pool: {config}"
    );
    let (row, _) = doctor_row(&fixture);
    assert_eq!(row["status"], "ok", "{row}");
    let message = row["message"].as_str().unwrap();
    assert!(message.contains("grok") && message.contains("sol"), "{row}");
}

#[test]
fn a_single_weighted_pool_member_is_the_review_crew_by_name() {
    const TEST: &str =
        "review_crew_pool_cli::a_single_weighted_pool_member_is_the_review_crew_by_name";
    if !in_isolated_child(TEST) {
        return;
    }

    // The weight is pool bookkeeping, not part of the crew's name: the batch
    // is minted with crew `sol`, and it is not a crew named `sol:3`.
    let (fixture, task) = minted_review(WEIGHTED_SINGLETON, None, "sol", None);
    assert_eq!(
        task["crew"], "sol",
        "the weight is not the crew name: {task}"
    );
    assert_eq!(
        task["crew_source"], "workflow.purpose_crews.review",
        "{task}"
    );

    let config = fixture.json(&["config", "show", "--json"]);
    let health = &config["review"]["after_landing"]["health"];
    assert_eq!(health["crew"], "sol", "{config}");
    assert!(health["crew_error"].is_null(), "{config}");
    let (row, _) = doctor_row(&fixture);
    assert_eq!(row["status"], "ok", "{row}");
}

#[test]
fn a_single_auto_effort_pool_member_mints_and_reports_healthy() {
    const TEST: &str =
        "review_crew_pool_cli::a_single_auto_effort_pool_member_mints_and_reports_healthy";
    if !in_isolated_child(TEST) {
        return;
    }

    let (fixture, task) = minted_review_with_bands(
        r#"["sol@auto"]"#,
        Some(
            r#"{ sol = [{ effort = "low", complexity = ["low"] }, { effort = "high", complexity = ["hard"] }] }"#,
        ),
        None,
        "grok",
        None,
    );
    let crew = task["crew"].as_str().expect("resolved crew string");
    assert!(
        crew == "sol" || (crew.starts_with("sol@") && crew != "sol@auto"),
        "single-entry @auto pool must resolve concrete effort before mint: {task}"
    );
    assert_eq!(
        task["crew_source"], "workflow.purpose_crews.review",
        "{task}"
    );

    let config = fixture.json(&["config", "show", "--json"]);
    let health = &config["review"]["after_landing"]["health"];
    assert_eq!(health["crew"], "sol@auto", "{config}");
    assert!(health["crew_error"].is_null(), "{config}");
    let (row, _) = doctor_row(&fixture);
    assert_eq!(row["status"], "ok", "{row}");
}

#[test]
fn a_pre_landing_pool_leaves_after_landing_review_on_the_review_pool() {
    const TEST: &str =
        "review_crew_pool_cli::a_pre_landing_pool_leaves_after_landing_review_on_the_review_pool";
    if !in_isolated_child(TEST) {
        return;
    }

    let (fixture, task) = minted_review(POOL, Some("haiku"), "sol", None);
    assert_eq!(
        task["crew"], "grok",
        "after-landing review draws from workflow.purpose_crews.review: {task}"
    );
    assert_eq!(
        task["crew_source"], "workflow.purpose_crews.review",
        "{task}"
    );

    let config = fixture.json(&["config", "show", "--json"]);
    let review = &config["review"];
    assert_eq!(review["before_pr"]["crews"], serde_json::json!(["haiku"]));
    assert_eq!(
        review["before_pr"]["crew_key"], "workflow.purpose_crews.pre_landing_review",
        "{config}"
    );
    assert_eq!(review["before_pr"]["crew_source"], "global", "{config}");
    assert_eq!(
        review["after_landing"]["crews"],
        serde_json::json!(["grok", "sol"]),
        "{config}"
    );
    let line = review["before_landing"]["line"].as_str().unwrap();
    assert!(
        line.contains("crew `haiku` (workflow.purpose_crews.pre_landing_review, global)"),
        "the before-landing line names the effective pre-landing pool: {line}"
    );
}
