//! Hermetic public-boundary settlement scenarios for verified pre-merge check
//! evidence recovery across authenticated PR-close skipped workflows.

use orbit_core::app::task;
use orbit_core::test_support::with_delivery_source_clock;
use orbit_types::task::{
    DECISION_REQUESTED_EVENT, DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest,
    TaskDecision, TaskHistoryEntry,
};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField,
    UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UNMET_CRITERIA_REPORTED_EVENT,
};
use std::cell::Cell;
use std::time::{Duration, Instant};

use super::close_skip_fixture::*;
use super::completion_wait::assert_settled_once;
use super::*;

pub(super) fn scribe_1337_settles_once_across_authenticated_close_only_skips() {
    let fx = InterruptedFixture::setup(SCRIBE_1337_PR, SCRIBE_1337_MERGE, SCRIBE_1337_MERGED_AT);
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &fx.f.task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_REPORTED_EVENT)
                        .with_note(Some(
                            json!({
                                "run_id": fx.f.source.run_id,
                                "criteria": [{
                                    "criterion": 1,
                                    "status": "partial",
                                    "reason": "hosted CI required",
                                    "owed_to": "required_checks",
                                }]
                            })
                            .to_string(),
                        )),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    fx.seed_1337_valid();

    let settled = fx.sweep().unwrap();
    assert_eq!(
        settled.len(),
        1,
        "settled={settled:?} refusals={:?}",
        fx.refusal_entries()
    );
    assert_eq!(settled[0].task_id, fx.f.task);
    assert_eq!(settled[0].pr_number, SCRIBE_1337_PR);
    assert_eq!(settled[0].merge_commit, SCRIBE_1337_MERGE);

    assert_settled_once(
        &fx.runtime,
        &fx.f,
        &fx.reservation,
        JobRunState::Interrupted,
    );
    assert!(fx.refusal_entries().is_empty());
    assert!(
        fx.query_refusal_attention()["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let history = task::get_task_history(fx.runtime.stored(), &fx.f.task).unwrap();
    assert!(
        history
            .iter()
            .any(|entry| entry.event == UNMET_CRITERIA_MET_BY_PIPELINE_EVENT
                && entry
                    .note
                    .as_deref()
                    .is_some_and(|note| note.contains("Ubuntu") && note.contains("macOS"))),
        "verified pre-merge checks should discharge required_checks partial: {history:?}"
    );
}

/// A review proof git did not finish reading is no verdict on the merged head:
/// nothing is recorded, and a later pass settles.
pub(super) fn an_unfinished_source_read_records_no_refusal_and_settles_later() {
    let fx = InterruptedFixture::setup(SCRIBE_1337_PR, SCRIBE_1337_MERGE, SCRIBE_1337_MERGED_AT);
    fx.seed_1337_valid();
    // Every clock reading is past the whole source budget after the last one,
    // so each source read is refused before it starts.
    let spent = || {
        let start = Instant::now();
        let readings = Cell::new(0);
        move || {
            readings.set(readings.get() + 1);
            start + Duration::from_secs(60) * readings.get()
        }
    };

    let direct = with_delivery_source_clock(spent(), || {
        task::settle_externally_merged_task(&fx.runtime, &fx.f.task)
    })
    .unwrap_err()
    .to_string();
    assert!(direct.contains("source_deadline"), "{direct}");

    let swept = with_delivery_source_clock(spent(), || {
        task::settle_externally_merged_tasks(&fx.runtime)
    })
    .unwrap();
    assert!(swept.is_empty(), "{swept:?}");
    assert!(
        fx.refusal_entries().is_empty(),
        "{:?}",
        fx.refusal_entries()
    );

    assert_eq!(fx.sweep().unwrap().len(), 1);
}

/// GitHub stamps skipped close-event jobs with completedAt before startedAt
/// (scribe #1359), including completion in the same second as the merge.
pub(super) fn scribe_1359_settles_across_close_skips_stamped_completed_before_started() {
    let fx = InterruptedFixture::setup(SCRIBE_1337_PR, SCRIBE_1337_MERGE, SCRIBE_1337_MERGED_AT);
    fx.seed_1337_valid();
    mutate_json(&fx.forge.graphql, |doc| {
        let commit = commit_mut(doc);
        for pointer in [
            "/checkSuites/nodes/1/checkRuns/nodes/1",
            "/statusCheckRollup/contexts/nodes/1",
        ] {
            let run = commit.pointer_mut(pointer).unwrap();
            run["startedAt"] = json!("2026-12-18T06:37:27Z");
            run["completedAt"] = json!(SCRIBE_1337_MERGED_AT);
        }
    });

    let settled = fx.sweep().unwrap();
    assert_eq!(
        settled.len(),
        1,
        "settled={settled:?} refusals={:?}",
        fx.refusal_entries()
    );
    assert_eq!(settled[0].merge_commit, SCRIBE_1337_MERGE);
    assert!(fx.refusal_entries().is_empty());
}

pub(super) fn scribe_1343_closes_with_a_follow_up_without_macos_proof() {
    for (conclusion, post_merge_failure) in
        [("SKIPPED", false), ("SKIPPED", true), ("SUCCESS", true)]
    {
        let fx =
            InterruptedFixture::setup(SCRIBE_1343_PR, SCRIBE_1343_MERGE, SCRIBE_1343_MERGED_AT);
        fx.seed_1343(conclusion, post_merge_failure);
        let report = json!({
            "run_id": fx.f.source.run_id,
            "criteria": [{"criterion": 1, "status": "partial", "reason": "hosted CI required",
                "owed_to": "required_checks"}]
        });
        append_history(
            &fx.f,
            UNMET_CRITERIA_REPORTED_EVENT,
            Some(report.to_string()),
        );
        assert_eq!(fx.sweep().unwrap().len(), 1);
        assert_follow_up(&fx.runtime, &fx.f.task);
        assert!(fx.refusal_entries().is_empty());
        assert!(fx.sweep().unwrap().is_empty());
    }
}

fn check_evidence(fx: &InterruptedFixture) -> Result<Option<PullRequestBlockers>, OrbitError> {
    let merge = fx
        .forge_impl
        .merged_pull_request(&fx.f.repo, fx.pr_number)?
        .unwrap();
    fx.forge_impl.merged_pull_request_checks(&fx.f.repo, &merge)
}

pub(super) fn close_skip_recovery_fails_closed_on_invalid_timelines_identities_and_reruns() {
    let fx = InterruptedFixture::setup(SCRIBE_1337_PR, SCRIBE_1337_MERGE, SCRIBE_1337_MERGED_AT);

    type NegativeCase = (
        &'static str,
        Box<dyn Fn(&InterruptedFixture)>,
        &'static [&'static str],
    );
    let cases: Vec<NegativeCase> = vec![
        (
            "stale head in graphql",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    doc["data"]["repository"]["pullRequest"]["headRefOid"] =
                        json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
                });
            }),
            &["did not match the final head", "gh pr view 1337 --json "],
        ),
        (
            "stale head in actions/runs",
            Box::new(|fx| {
                mutate_json(&fx.forge.actions_runs, |doc| {
                    doc["workflow_runs"][1]["head_sha"] =
                        json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
                });
            }),
            &["incomplete or ambiguous", "head"],
        ),
        (
            "truncated checkSuites",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    commit_mut(doc)["checkSuites"]["pageInfo"]["hasNextPage"] = json!(true);
                });
            }),
            &["incomplete or ambiguous", "truncated"],
        ),
        (
            "truncated checkRuns",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    let suite = &mut commit_mut(doc)["checkSuites"]["nodes"][0];
                    suite["checkRuns"]["pageInfo"]["hasNextPage"] = json!(true);
                });
            }),
            &["incomplete or ambiguous"],
        ),
        (
            "truncated actions/runs",
            Box::new(|fx| {
                mutate_json(&fx.forge.actions_runs, |doc| {
                    doc["total_count"] = json!(5);
                });
            }),
            &["incomplete or ambiguous", "truncated"],
        ),
        (
            "missing completedAt timestamp",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    let run =
                        &mut commit_mut(doc)["checkSuites"]["nodes"][0]["checkRuns"]["nodes"][1];
                    run["completedAt"] = Value::Null;
                });
            }),
            &["incomplete or ambiguous", "macOS"],
        ),
        (
            "pre-merge check run stamped completed before started",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    let run =
                        &mut commit_mut(doc)["checkSuites"]["nodes"][0]["checkRuns"]["nodes"][1];
                    run["startedAt"] = json!("2026-12-18T06:37:05Z");
                });
            }),
            &[
                "incomplete or ambiguous",
                "completedAt earlier than startedAt",
            ],
        ),
        (
            "straddling check run",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    let run =
                        &mut commit_mut(doc)["checkSuites"]["nodes"][0]["checkRuns"]["nodes"][1];
                    run["completedAt"] = json!("2026-12-18T06:37:16Z");
                });
            }),
            &["genuinely absent pre-merge proof", "macOS"],
        ),
        (
            "tied conflicting pre-merge conclusions",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    commit_mut(doc)["checkSuites"]["nodes"][0]["checkRuns"]["nodes"]
                        .as_array_mut()
                        .unwrap()
                        .push(suite_check_run(
                            6099,
                            "macOS",
                            "COMPLETED",
                            "SKIPPED",
                            "2026-12-18T06:30:05Z",
                            "2026-12-18T06:37:02Z",
                            true,
                        ));
                });
            }),
            &["incomplete or ambiguous", "conflicting"],
        ),
        (
            "pre-merge app mismatch",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    commit_mut(doc)["checkSuites"]["nodes"][0]["app"]["databaseId"] = json!(99999);
                });
            }),
            &["genuinely absent pre-merge proof", "app 15368"],
        ),
        (
            "legacy StatusContext for app-pinned gate",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    let rollup = commit_mut(doc)["statusCheckRollup"]["contexts"]["nodes"]
                        .as_array_mut()
                        .unwrap();
                    rollup[1] = json!({
                        "__typename": "StatusContext",
                        "context": "macOS",
                        "state": "SUCCESS",
                        "createdAt": "2026-12-18T06:36:00Z",
                        "isRequired": true,
                    });
                });
            }),
            &["genuinely absent pre-merge proof", "macOS", "app 15368"],
        ),
        (
            "post-merge close skip app mismatch",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    commit_mut(doc)["checkSuites"]["nodes"][1]["app"]["databaseId"] = json!(99999);
                });
            }),
            &["close-only bookkeeping", "app"],
        ),
        (
            "changed policy requirement after merge",
            Box::new(|fx| {
                let expanded = [
                    ("Ubuntu", Some(ACTIONS_APP_ID)),
                    ("macOS", Some(ACTIONS_APP_ID)),
                    ("Lint", Some(ACTIONS_APP_ID)),
                ];
                std::fs::write(&fx.forge.rules, fx.ruleset_json(&expanded).to_string()).unwrap();
            }),
            &["genuinely absent pre-merge proof", "Lint"],
        ),
        (
            "ruleset read failure",
            Box::new(|fx| {
                std::fs::write(&fx.forge.rules_fail, "fail").unwrap();
            }),
            &["required-check policy", "could not be verified"],
        ),
        (
            "base branch mismatch",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    doc["data"]["repository"]["pullRequest"]["baseRefName"] = json!("release");
                });
            }),
            &["did not match the final head, pull request, head branch, base branch"],
        ),
        (
            "pre-merge failure then close skip",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    let run =
                        &mut commit_mut(doc)["checkSuites"]["nodes"][0]["checkRuns"]["nodes"][1];
                    run["conclusion"] = json!("FAILURE");
                });
            }),
            &["genuinely absent pre-merge proof", "macOS", "FAILURE"],
        ),
        (
            "no older-green fallback after pre-merge skip",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    commit_mut(doc)["checkSuites"]["nodes"]
                        .as_array_mut()
                        .unwrap()
                        .insert(
                            1,
                            check_suite(
                                9098,
                                "2026-12-18T06:37:05Z",
                                "COMPLETED",
                                "SKIPPED",
                                ACTIONS_APP_ID,
                                Some((50241400002, CI_WORKFLOW_ID, "CI")),
                                vec![suite_check_run(
                                    6098,
                                    "macOS",
                                    "COMPLETED",
                                    "SKIPPED",
                                    "2026-12-18T06:37:06Z",
                                    "2026-12-18T06:37:08Z",
                                    true,
                                )],
                            ),
                        );
                });
            }),
            &["genuinely absent pre-merge proof", "macOS", "SKIPPED"],
        ),
        (
            "no older-green fallback after pre-merge failure",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    commit_mut(doc)["checkSuites"]["nodes"]
                        .as_array_mut()
                        .unwrap()
                        .insert(
                            1,
                            check_suite(
                                9097,
                                "2026-12-18T06:37:05Z",
                                "COMPLETED",
                                "FAILURE",
                                ACTIONS_APP_ID,
                                Some((50241400003, CI_WORKFLOW_ID, "CI")),
                                vec![suite_check_run(
                                    6097,
                                    "macOS",
                                    "COMPLETED",
                                    "FAILURE",
                                    "2026-12-18T06:37:06Z",
                                    "2026-12-18T06:37:08Z",
                                    true,
                                )],
                            ),
                        );
                });
            }),
            &["genuinely absent pre-merge proof", "macOS", "FAILURE"],
        ),
        (
            "pre-merge cancellation",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    let run =
                        &mut commit_mut(doc)["checkSuites"]["nodes"][0]["checkRuns"]["nodes"][1];
                    run["conclusion"] = json!("CANCELLED");
                });
            }),
            &["genuinely absent pre-merge proof", "macOS", "CANCELLED"],
        ),
        (
            "post-merge cancellation",
            Box::new(|fx| {
                mutate_json(&fx.forge.actions_runs, |doc| {
                    doc["workflow_runs"][1]["conclusion"] = json!("cancelled");
                });
            }),
            &["close-only bookkeeping", "cancelled"],
        ),
        (
            "unproven skip without workflowRun",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    commit_mut(doc)["checkSuites"]["nodes"][1]["workflowRun"] = Value::Null;
                });
            }),
            &["close-only bookkeeping", "no workflowRun identity"],
        ),
        (
            "unproven skip from workflow_dispatch event",
            Box::new(|fx| {
                mutate_json(&fx.forge.actions_runs, |doc| {
                    doc["workflow_runs"][1]["event"] = json!("workflow_dispatch");
                });
            }),
            &["close-only bookkeeping", "workflow_dispatch"],
        ),
        (
            "unproven skip from push event",
            Box::new(|fx| {
                mutate_json(&fx.forge.actions_runs, |doc| {
                    doc["workflow_runs"][1]["event"] = json!("push");
                });
            }),
            &["close-only bookkeeping", "push"],
        ),
        (
            "unproven skip created before merge",
            Box::new(|fx| {
                mutate_json(&fx.forge.actions_runs, |doc| {
                    doc["workflow_runs"][1]["created_at"] = json!("2026-12-18T06:37:10Z");
                });
            }),
            &["close-only bookkeeping", "outside the PR-close window"],
        ),
        (
            "unproven skip created far after merge",
            Box::new(|fx| {
                mutate_json(&fx.forge.actions_runs, |doc| {
                    doc["workflow_runs"][1]["created_at"] = json!("2026-12-18T07:00:00Z");
                });
            }),
            &["close-only bookkeeping", "outside the PR-close window"],
        ),
        (
            "post-merge suite with non-skipped sibling job",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    let suite = &mut commit_mut(doc)["checkSuites"]["nodes"][1];
                    suite["conclusion"] = json!("SUCCESS");
                    suite["checkRuns"]["nodes"]
                        .as_array_mut()
                        .unwrap()
                        .push(suite_check_run(
                            7099,
                            "Change scope",
                            "COMPLETED",
                            "SUCCESS",
                            "2026-12-18T06:37:17Z",
                            "2026-12-18T06:37:18Z",
                            false,
                        ));
                });
            }),
            &["close-only bookkeeping", "SKIPPED"],
        ),
        (
            "post-merge workflow_id mismatch",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    let wf =
                        &mut commit_mut(doc)["checkSuites"]["nodes"][1]["workflowRun"]["workflow"];
                    wf["databaseId"] = json!(999);
                });
                mutate_json(&fx.forge.actions_runs, |doc| {
                    doc["workflow_runs"][1]["workflow_id"] = json!(999);
                });
            }),
            &["close-only bookkeeping", "workflow"],
        ),
        (
            "post-merge pull_requests number mismatch",
            Box::new(|fx| {
                mutate_json(&fx.forge.actions_runs, |doc| {
                    doc["workflow_runs"][1]["pull_requests"][0]["number"] = json!(9999);
                });
            }),
            &["close-only bookkeeping", "pull request #1337"],
        ),
        (
            "post-merge neutral conclusion",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    commit_mut(doc)["statusCheckRollup"]["contexts"]["nodes"][1]["conclusion"] =
                        json!("NEUTRAL");
                });
            }),
            &["genuinely absent pre-merge proof", "macOS", "neutral"],
        ),
        (
            "pre-merge neutral conclusion",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    let run =
                        &mut commit_mut(doc)["checkSuites"]["nodes"][0]["checkRuns"]["nodes"][1];
                    run["conclusion"] = json!("NEUTRAL");
                });
            }),
            &["genuinely absent pre-merge proof", "macOS", "NEUTRAL"],
        ),
        (
            "actual rerun via run_attempt > 1",
            Box::new(|fx| {
                mutate_json(&fx.forge.actions_runs, |doc| {
                    doc["workflow_runs"][1]["run_attempt"] = json!(2);
                });
            }),
            &["close-only bookkeeping", "rerun", "attempt 2"],
        ),
        (
            "actual rerun reusing pre-merge workflow run ID",
            Box::new(|fx| {
                mutate_json(&fx.forge.graphql, |doc| {
                    commit_mut(doc)["checkSuites"]["nodes"][1]["workflowRun"]["databaseId"] =
                        json!(SCRIBE_1337_PRE_RUN);
                });
            }),
            &["close-only bookkeeping", "reused pre-merge workflow run"],
        ),
    ];

    for (label, mutate, _) in cases {
        fx.seed_1337_valid();
        mutate(&fx);
        let proof = check_evidence(&fx);
        assert!(
            !matches!(&proof, Ok(Some(checks)) if
            checks.requires_status_checks == Some(true)
                && !checks.passed_required_checks.is_empty()
                && checks.unreported_required_checks.is_empty()
                && checks.inconclusive_required_checks.is_empty()
                && checks.failed_required_checks.is_empty()
                && checks.pending_required_checks.is_empty()
                && checks.merged_proof_gap.is_none()),
            "{label}: {proof:?}"
        );
    }

    // Restoring valid #1337 evidence settles cleanly once on the next sweep.
    fx.seed_1337_valid();
    let settled = fx.sweep().unwrap();
    assert_eq!(settled.len(), 1);
    assert_settled_once(
        &fx.runtime,
        &fx.f,
        &fx.reservation,
        JobRunState::Interrupted,
    );
}

pub(super) fn an_empty_policy_still_checks_every_reported_context() {
    for (replaced, conclusion) in [
        (true, "FAILURE"),
        (true, "SUCCESS"),
        (true, ""),
        (false, ""),
    ] {
        let fx = if replaced {
            InterruptedFixture::setup(SCRIBE_1337_PR, SCRIBE_1337_MERGE, SCRIBE_1337_MERGED_AT)
        } else {
            InterruptedFixture::setup_unreviewed(
                SCRIBE_1337_PR,
                SCRIBE_1337_MERGE,
                SCRIBE_1337_MERGED_AT,
            )
        };
        let mut ci = rollup_check_run(&RollupRunSpec {
            id: 7101,
            name: "ci",
            status: "COMPLETED",
            conclusion,
            started_at: "2026-12-18T06:30:00Z",
            completed_at: "2026-12-18T06:36:00Z",
            suite_id: 9101,
            app_id: ACTIONS_APP_ID,
            workflow_run_id: SCRIBE_1337_PRE_RUN,
            workflow_id: CI_WORKFLOW_ID,
        });
        ci["isRequired"] = json!(false);
        let rollup = if conclusion.is_empty() {
            Vec::new()
        } else {
            vec![ci]
        };
        let graphql = fx.graphql_doc(Value::Null, rollup, Vec::new());
        fx.forge.write_all(
            &fx.merged_pr_json(),
            &graphql,
            &json!([]),
            &json!({"total_count": 0, "workflow_runs": []}),
        );

        let proof = check_evidence(&fx).unwrap().unwrap();
        assert_eq!(
            proof.failed_required_checks.iter().any(|name| name == "ci"),
            conclusion == "FAILURE"
        );
        assert_eq!(
            proof.passed_required_checks.iter().any(|name| name == "ci"),
            conclusion == "SUCCESS"
        );
        assert_eq!(fx.sweep().unwrap().len(), 1);
    }
}

pub(super) fn an_empty_policy_does_not_authenticate_unnamed_or_blank_checks() {
    let cases = [
        (
            "missing name",
            json!({
                "__typename": "StatusContext",
                "state": "FAILURE",
                "isRequired": false,
            }),
        ),
        (
            "blank name",
            json!({
                "__typename": "CheckRun",
                "databaseId": 7102,
                "name": "   ",
                "status": "COMPLETED",
                "conclusion": "FAILURE",
                "startedAt": "2026-12-18T06:30:00Z",
                "completedAt": "2026-12-18T06:36:00Z",
                "isRequired": false,
            }),
        ),
    ];

    for (label, failing_unnamed) in cases {
        let fx =
            InterruptedFixture::setup(SCRIBE_1337_PR, SCRIBE_1337_MERGE, SCRIBE_1337_MERGED_AT);
        let mut passing = rollup_check_run(&RollupRunSpec {
            id: 7101,
            name: "ci",
            status: "COMPLETED",
            conclusion: "SUCCESS",
            started_at: "2026-12-18T06:30:00Z",
            completed_at: "2026-12-18T06:36:00Z",
            suite_id: 9101,
            app_id: ACTIONS_APP_ID,
            workflow_run_id: SCRIBE_1337_PRE_RUN,
            workflow_id: CI_WORKFLOW_ID,
        });
        passing["isRequired"] = json!(false);
        let graphql = fx.graphql_doc(Value::Null, vec![passing, failing_unnamed], Vec::new());
        fx.forge.write_all(
            &fx.merged_pr_json(),
            &graphql,
            &json!([]),
            &json!({"total_count": 0, "workflow_runs": []}),
        );

        let proof = check_evidence(&fx);
        assert!(
            !matches!(&proof, Ok(Some(checks)) if checks.requires_status_checks.is_some()),
            "{label}: {proof:?}"
        );
        assert_eq!(fx.sweep().unwrap().len(), 1);
    }
}

/// Checks that `apply_configured_gates` marks unreported reach the settlement
/// blockers instead of being overwritten by `check_policy_coverage`.
pub(super) fn unreported_checks_from_apply_configured_gates_are_not_overwritten() {
    let fx = InterruptedFixture::setup(SCRIBE_1337_PR, SCRIBE_1337_MERGE, SCRIBE_1337_MERGED_AT);
    let mut padded = rollup_check_run(&RollupRunSpec {
        id: 7101,
        name: " ci ",
        status: "COMPLETED",
        conclusion: "SUCCESS",
        started_at: "2026-12-18T06:30:00Z",
        completed_at: "2026-12-18T06:36:00Z",
        suite_id: 9101,
        app_id: ACTIONS_APP_ID,
        workflow_run_id: SCRIBE_1337_PRE_RUN,
        workflow_id: CI_WORKFLOW_ID,
    });
    padded["isRequired"] = json!(false);
    let graphql = fx.graphql_doc(Value::Null, vec![padded], Vec::new());
    fx.forge.write_all(
        &fx.merged_pr_json(),
        &graphql,
        &fx.ruleset_json(&[("ci", None)]),
        &json!({"total_count": 0, "workflow_runs": []}),
    );

    let proof = check_evidence(&fx).unwrap().unwrap();
    assert_eq!(proof.unreported_required_checks, ["ci"]);
    assert_eq!(fx.sweep().unwrap().len(), 1);
}

pub(super) fn verified_delivery_respects_decisions_and_candidate_identity() {
    // A confirmed merge records the standing hold.
    {
        let fx =
            InterruptedFixture::setup(SCRIBE_1337_PR, SCRIBE_1337_MERGE, SCRIBE_1337_MERGED_AT);
        fx.seed_1337_valid();
        let hold = CompletionHold {
            rule: "release-freeze".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: fx.f.source.run_id.clone(),
        };
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &fx.f.task,
                TaskAutomationUpdate {
                    append_history: vec![
                        TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                            .with_decision(Some(TaskDecision::CompletionHeld(hold))),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
        fx.settle().unwrap();
        let history = task::get_task_history(fx.runtime.stored(), &fx.f.task).unwrap();
        assert!(history.iter().any(|entry| {
            entry.event == "merged_past_hold"
                && entry
                    .note
                    .as_deref()
                    .is_some_and(|note| note.contains("release-freeze"))
        }));
    }

    // 2. Open operator decision stays enforced.
    {
        let fx =
            InterruptedFixture::setup(SCRIBE_1337_PR, SCRIBE_1337_MERGE, SCRIBE_1337_MERGED_AT);
        fx.seed_1337_valid();
        let current = task::get_task(fx.runtime.stored(), &fx.f.task).unwrap();
        let decision = DecisionRequest::new(
            fx.f.task.clone(),
            DecisionGate::AgentRequest,
            vec![
                DecisionAnswer::plain("accept", "Accept", "Proceed"),
                DecisionAnswer::plain("hold", "Hold", "Keep held"),
            ],
            DecisionBinding::TaskRevision {
                revision: current.spec_digest(),
                status: TaskStatus::Review,
                candidate: None,
            },
            "system".to_string(),
            Utc::now(),
        );
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &fx.f.task,
                TaskAutomationUpdate {
                    append_history: vec![
                        TaskHistoryEntry::new(Utc::now(), "system", DECISION_REQUESTED_EVENT)
                            .with_note(Some(serde_json::to_string(&decision).unwrap())),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
        let err = fx.settle().unwrap_err().to_string();
        assert!(err.contains("operator decision is still open"), "{err}");
    }

    // 4. Candidate mismatch stays enforced (merged PR reports a different unverified head).
    {
        let fx =
            InterruptedFixture::setup(SCRIBE_1337_PR, SCRIBE_1337_MERGE, SCRIBE_1337_MERGED_AT);
        fx.seed_1337_valid();
        let bogus_head = "9999999999999999999999999999999999999999";
        mutate_json(&fx.forge.pr_view, |doc| {
            doc["headRefOid"] = json!(bogus_head);
        });
        mutate_json(&fx.forge.merged_prs, |doc| {
            doc[0]["headRefOid"] = json!(bogus_head);
        });
        let err = fx.settle().unwrap_err().to_string();
        assert!(
            err.contains("refreshed head could not be verified"),
            "{err}"
        );
    }
}

fn commit_mut(doc: &mut Value) -> &mut Value {
    &mut doc["data"]["repository"]["pullRequest"]["commits"]["nodes"][0]["commit"]
}
