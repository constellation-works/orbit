//! Orchestrator accounting isolates workspaces sharing the host invocation store.

use chrono::{Duration, Utc};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::Run;
use orbit_core::runtime::engine::OrchestratorMetricsBucketKind;
use orbit_store::contract::{InvocationInsertParams, InvocationQuery};
use orbit_types::telemetry::{InvocationTrace, TokenUsage};
use tempfile::TempDir;

use super::dispatch_admission::isolated;

fn record(runtime: &Run, task_ids: &[String], scale: u64) {
    runtime
        .stored()
        .insert_invocation_trace_record(&InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: "fixture-run".to_string(),
            account: None,
            activity_id: "fixture".to_string(),
            agent: "codex".to_string(),
            provider: None,
            model: Some("gpt-6.1-sol".to_string()),
            task_ids: task_ids.to_vec(),
            trace: InvocationTrace {
                usage: TokenUsage {
                    input: 100 * scale,
                    cache_read: 10 * scale,
                    cache_create: 20 * scale,
                    cache_create_1h: 5 * scale,
                    output: 40 * scale,
                },
                ..Default::default()
            },
        })
        .expect("record invocation under the runtime workspace");
}

#[test]
fn orchestrator_accounting_excludes_other_workspaces_and_keeps_local_missing_tasks() {
    if !isolated(
        "invocation_metrics::orchestrator_accounting_excludes_other_workspaces_and_keeps_local_missing_tasks",
    ) {
        return;
    }
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let open = |name: &str| {
        let workspace = root.path().join(name).join(".orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let git = crate::git_test_support::command()
            .args(["init", "--quiet"])
            .arg(workspace.parent().unwrap())
            .output()
            .expect("initialize disposable fixture checkout");
        assert!(git.status.success(), "fixture git init: {git:?}");
        orbit_core::composition::from_roots(&global, &workspace).expect("open workspace runtime")
    };
    let a = open("a");
    let b = open("b");
    assert_ne!(
        a.base().workspace_id().unwrap(),
        b.base().workspace_id().unwrap()
    );
    let task = |runtime: &Run| {
        task::add_task(
            runtime,
            TaskAddParams {
                title: "Accounting fixture".to_string(),
                ..Default::default()
            },
        )
        .expect("create task in fixture workspace")
        .id
    };
    let a_task = task(&a);
    let b_task = task(&b);
    let since = Utc::now() - Duration::hours(1);
    record(&a, std::slice::from_ref(&a_task), 1);
    // B's task exists on the host but is missing from A's task population.
    record(&a, std::slice::from_ref(&b_task), 2);
    let before = a
        .stored()
        .orchestrator_invocation_metrics(None, None)
        .expect("metrics before foreign invocations");
    assert_eq!(before.buckets.len(), 2);
    let missing = before
        .buckets
        .iter()
        .find(|bucket| bucket.kind == OrchestratorMetricsBucketKind::Missing)
        .expect("local invocation linked to a missing task remains visible");
    assert_eq!(missing.invocation_count, 1);
    assert_eq!(missing.normalized_tokens.normalized_token_total, 280);
    let tokens = &before.normalized_tokens;
    assert_eq!(tokens.invocation_count, 2);
    assert_eq!(tokens.covered_invocation_count, 2);
    assert_eq!(tokens.linked_task_count, 2);
    assert_eq!(tokens.uncached_input_tokens, 195);
    assert_eq!(tokens.cache_read_tokens, 30);
    assert_eq!(tokens.cache_create_tokens, 60);
    assert_eq!(tokens.cache_create_1h_tokens, 15);
    assert_eq!(tokens.output_tokens, 120);
    assert_eq!(tokens.normalized_token_total, 420);

    // Foreign rows would otherwise contaminate Missing and Unattributed,
    // even when they have no links or name a task that A can resolve.
    record(&b, std::slice::from_ref(&b_task), 10);
    record(&b, &[], 20);
    record(&b, std::slice::from_ref(&a_task), 30);
    assert_eq!(
        orbit_core::runtime::invocation_records(
            a.stored(),
            InvocationQuery {
                limit: 100,
                ..Default::default()
            }
        )
        .expect("shared host invocation listing")
        .len(),
        5,
        "both workspaces write into the same invocation store"
    );
    for lower in [None, Some(since)] {
        let after = a
            .stored()
            .orchestrator_invocation_metrics(lower, None)
            .expect("workspace accounting with and without a lower cutoff");
        assert_eq!(
            after.buckets, before.buckets,
            "foreign facts reach no bucket"
        );
        assert_eq!(
            after.normalized_tokens, before.normalized_tokens,
            "foreign facts contribute no normalized token totals"
        );
    }
    // One task has both covered and uncovered invocations; a second is
    // fully covered, and a third has only an uncovered invocation.
    a.stored()
        .insert_invocation_trace_record(&InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: "fixture-run".to_string(),
            account: None,
            activity_id: "fixture".to_string(),
            agent: "codex".to_string(),
            provider: None,
            model: Some("unrecognized-model".to_string()),
            task_ids: vec![a_task, "uncovered-only".to_string()],
            trace: InvocationTrace::default(),
        })
        .expect("record uncovered invocation");
    let mixed = a
        .stored()
        .orchestrator_invocation_metrics(None, None)
        .unwrap()
        .normalized_tokens;
    let json = serde_json::to_value(&mixed).unwrap();
    assert_eq!(mixed.invocation_count, 3);
    assert_eq!(mixed.covered_invocation_count, 2);
    assert_eq!(mixed.linked_task_count, 3);
    assert_eq!(json["covered_linked_task_count"], 1);
    assert_eq!(
        mixed.normalized_token_total / mixed.covered_invocation_count,
        210
    );
    assert_eq!(mixed.normalized_token_total / mixed.invocation_count, 140);
}

/// A fully covered workspace that mixes linked and taskless work keeps the
/// taskless tokens in the total but out of the per-linked-task numerator.
#[test]
fn linked_token_total_excludes_taskless_invocations() {
    if !isolated("invocation_metrics::linked_token_total_excludes_taskless_invocations") {
        return;
    }
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("a").join(".orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let git = crate::git_test_support::command()
        .args(["init", "--quiet"])
        .arg(workspace.parent().unwrap())
        .output()
        .expect("initialize disposable fixture checkout");
    assert!(git.status.success(), "fixture git init: {git:?}");
    let runtime =
        orbit_core::composition::from_roots(&global, &workspace).expect("open workspace runtime");
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Accounting fixture".to_string(),
            ..Default::default()
        },
    )
    .expect("create task in fixture workspace")
    .id;
    record(&runtime, std::slice::from_ref(&task), 1);
    record(&runtime, &[], 9);
    let tokens = runtime
        .stored()
        .orchestrator_invocation_metrics(None, None)
        .unwrap()
        .normalized_tokens;
    assert_eq!(tokens.invocation_count, 2);
    assert_eq!(tokens.covered_invocation_count, 2);
    assert_eq!(tokens.covered_linked_task_count, 1);
    assert_eq!(tokens.normalized_token_total, 1400);
    assert_eq!(tokens.linked_normalized_token_total, 140);
    assert_eq!(
        tokens.normalized_token_total / tokens.covered_invocation_count,
        700,
        "per covered invocation still spans all managed work"
    );
    let json = serde_json::to_value(&tokens).unwrap();
    assert_eq!(json["linked_normalized_token_total"], 140);
}

/// A priced model that reported no tokens at all is unmeasured, not a verified
/// `0`-token, `$0.00` sample: every accounting view counts it as uncovered.
#[test]
fn all_zero_token_invocation_is_unmeasured_not_free() {
    if !isolated("invocation_metrics::all_zero_token_invocation_is_unmeasured_not_free") {
        return;
    }
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("a").join(".orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let git = crate::git_test_support::command()
        .args(["init", "--quiet"])
        .arg(workspace.parent().unwrap())
        .output()
        .expect("initialize disposable fixture checkout");
    assert!(git.status.success(), "fixture git init: {git:?}");
    let runtime =
        orbit_core::composition::from_roots(&global, &workspace).expect("open workspace runtime");
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Accounting fixture".to_string(),
            ..Default::default()
        },
    )
    .expect("create task in fixture workspace")
    .id;
    let tasks = std::slice::from_ref(&task);
    record(&runtime, tasks, 1);
    // Same priced model as `record`, but no usage reported.
    record(&runtime, tasks, 0);

    let tokens = runtime
        .stored()
        .orchestrator_invocation_metrics(None, None)
        .unwrap()
        .normalized_tokens;
    assert_eq!(tokens.invocation_count, 2);
    assert_eq!(tokens.covered_invocation_count, 1);
    assert_eq!(tokens.unknown_input_basis_or_model_count, 1);
    assert_eq!(tokens.covered_linked_task_count, 0);
    assert_eq!(tokens.normalized_token_total, 140);

    let totals = runtime.stored().task_token_totals(None).unwrap();
    let all = &totals[&task].all;
    assert_eq!(all.invocation_count, 2);
    assert_eq!(all.uncovered_invocation_count, 1);
    assert_eq!(all.normalized_token_total, 140);

    let spend = runtime.stored().invocation_spend(None).unwrap();
    assert_eq!(spend.len(), 2);
    let measured = spend
        .iter()
        .filter(|s| s.normalized_tokens == Some(140))
        .count();
    assert_eq!(measured, 1);
    let unmeasured = spend
        .iter()
        .find(|s| s.normalized_tokens.is_none())
        .expect("the all-zero invocation has no normalized total");
    assert_eq!(unmeasured.derived_cost_usd, None);
    assert!(
        spend
            .iter()
            .any(|s| s.normalized_tokens == Some(140) && s.derived_cost_usd.is_some()),
        "a positive-token invocation keeps its derived cost"
    );

    let records = orbit_core::runtime::invocation_records(
        runtime.stored(),
        InvocationQuery {
            limit: 100,
            ..Default::default()
        },
    )
    .unwrap();
    let zero = records
        .iter()
        .find(|r| r.input_tokens == 0 && r.output_tokens == 0)
        .expect("all-zero record hydrates");
    assert_eq!(zero.derived_cost_usd, None);
}

#[test]
fn antigravity_usage_reaches_cost_task_and_forecast_inputs_with_price() {
    if !isolated(
        "invocation_metrics::antigravity_usage_reaches_cost_task_and_forecast_inputs_with_price",
    ) {
        return;
    }
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("a").join(".orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let git = crate::git_test_support::command()
        .args(["init", "--quiet"])
        .arg(workspace.parent().unwrap())
        .output()
        .unwrap();
    assert!(git.status.success());
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Antigravity accounting".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    runtime
        .stored()
        .insert_invocation_trace_record(&InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: "fixture-run".into(),
            account: None,
            activity_id: "agent_implement".into(),
            agent: "antigravity".into(),
            provider: Some("antigravity".into()),
            model: Some("gemini-4-neon-high".into()),
            task_ids: vec![task.clone()],
            trace: InvocationTrace {
                usage: TokenUsage {
                    input: 10,
                    cache_read: 100,
                    output: 5,
                    ..Default::default()
                },
                ..Default::default()
            },
        })
        .unwrap();
    let metrics = runtime
        .stored()
        .orchestrator_invocation_metrics(None, None)
        .unwrap();
    assert_eq!(metrics.normalized_tokens.covered_invocation_count, 1);
    assert_eq!(
        metrics.normalized_tokens.unknown_input_basis_or_model_count,
        0
    );
    assert_eq!(metrics.normalized_tokens.normalized_token_total, 115);
    let bucket = &metrics.buckets[0];
    assert_eq!(bucket.models[0].model, "gemini-4-neon-high");
    assert_eq!(bucket.unpriced_derived_count, 0);
    let totals = runtime.stored().task_token_totals(None).unwrap();
    assert_eq!(totals[&task].all.normalized_token_total, 115);
    assert_eq!(totals[&task].all.uncovered_invocation_count, 0);
    let spend = runtime.stored().invocation_spend(None).unwrap();
    assert_eq!(spend[0].normalized_tokens, Some(115));
    assert!((spend[0].derived_cost_usd.unwrap() - 0.000120).abs() < 1e-12);
}
