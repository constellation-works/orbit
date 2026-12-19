//! A `partial` criterion owed to post-handoff evidence through the public
//! `pr_complete` action: the PR's required checks passing on the merged head
//! meet a criterion owed to them; a partial with no evidence kind, or owed to
//! evidence completion does not observe, still holds the task in review.

use orbit_types::workflow::{
    ObservedEvidence, PostHandoffEvidence, UNMET_CRITERIA_HELD_EVENT,
    UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UNMET_CRITERIA_REPORTED_EVENT,
};

use super::*;

fn report(owed_to: &str) -> String {
    format!(
        concat!(
            r#"{{"run_id":"impl-run","criteria":[{{"criterion":3,"status":"partial","#,
            r#""reason":"the PR checks run after handoff"{}}}]}}"#,
        ),
        owed_to
    )
}

pub(super) fn notes(host: &DeliveryHost, event: &str) -> Vec<String> {
    host.history(TASK_ID)
        .into_iter()
        .filter(|entry| entry.event == event)
        .filter_map(|entry| entry.note)
        .collect()
}

#[test]
fn a_partial_owed_to_required_checks_completes_once_the_merged_head_passed_them() {
    isolated(
        "owed_evidence::a_partial_owed_to_required_checks_completes_once_the_merged_head_passed_them",
        |sandbox| {
            for (case, owed_to, released) in [
                ("required checks", r#","owed_to":"required_checks""#, true),
                ("no evidence kind", "", false),
                ("base CI, not observed", r#","owed_to":"base_ci""#, false),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    fx.script_checks(&["success"]);
                    open_for_completion(&fx, &host);
                    locked(&host.history)
                        .entry(TASK_ID.to_string())
                        .or_default()
                        .push(
                            TaskHistoryEntry::new(
                                Utc::now(),
                                "system",
                                UNMET_CRITERIA_REPORTED_EVENT,
                            )
                            .with_note(Some(report(owed_to))),
                        );

                    let completed = action_ok(&host, "pr_complete", &fx.complete_input());
                    assert_eq!(completed["merge"]["merged"], true, "{case}: {completed}");
                    let landed = fx.remote_tip(BASE);
                    assert_ne!(landed, fx.base_sha, "{case}: the PR merged");
                    let met = notes(&host, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT);
                    let held = notes(&host, UNMET_CRITERIA_HELD_EVENT);
                    if released {
                        assert_eq!(host.status(TASK_ID), TaskStatus::Done, "{case}");
                        assert_eq!(completed["completed_task_ids"], json!([TASK_ID]), "{case}");
                        assert_eq!(completed["unmet_criteria_task_ids"], json!([]), "{case}");
                        assert!(held.is_empty(), "{case}: no hold is recorded: {held:?}");
                        assert_eq!(met.len(), 1, "{case}: {met:?}");
                        let record: Value = serde_json::from_str(&met[0]).unwrap();
                        assert_eq!(record["run_id"], "impl-run", "{case}");
                        assert_eq!(record["criteria"][0]["criterion"], 3, "{case}");
                        assert_eq!(
                            record["criteria"][0]["owed_to"], "required_checks",
                            "{case}"
                        );
                        let evidence = record["criteria"][0]["evidence"].as_str().unwrap();
                        assert!(
                            evidence.contains(&format!("passed on head {}", fx.candidate))
                                && evidence.contains("test"),
                            "{case}: the evidence names the head and its checks: {evidence}"
                        );
                    } else {
                        assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{case}");
                        assert_eq!(completed["completed_task_ids"], json!([]), "{case}");
                        assert_eq!(
                            completed["unmet_criteria_task_ids"],
                            json!([TASK_ID]),
                            "{case}"
                        );
                        assert!(met.is_empty(), "{case}: nothing is met: {met:?}");
                        assert_eq!(held.len(), 1, "{case}: {held:?}");
                        assert!(held[0].contains("criterion 3 partial"), "{case}: {held:?}");
                    }
                });
            }
        },
    );
}

#[test]
fn a_partial_owed_to_required_checks_holds_when_configured_check_is_absent_or_policy_unknown() {
    isolated(
        "owed_evidence::a_partial_owed_to_required_checks_holds_when_configured_check_is_absent_or_policy_unknown",
        |sandbox| {
            for (case, setup) in [
                (
                    "classic configured check absent from merged head rollup",
                    (|fx: &Fixture| {
                        fs::write(
                            fx.forge.join("required-classic-checks"),
                            r#"[{"context":"test","app":null},{"context":"lint","app":null}]"#,
                        )
                        .unwrap();
                    }) as fn(&Fixture),
                ),
                (
                    "ruleset configured check absent from merged head rollup",
                    (|fx: &Fixture| {
                        fs::write(
                            fx.forge.join("required-rules"),
                            r#"[{"type":"required_status_checks","parameters":{"required_status_checks":[{"context":"lint","integration_id":null}]}}]"#,
                        )
                        .unwrap();
                    }) as fn(&Fixture),
                ),
                (
                    "unknown branch policy (baseRef null)",
                    (|fx: &Fixture| {
                        fs::write(fx.forge.join("required-base-ref"), "null").unwrap();
                    }) as fn(&Fixture),
                ),
                (
                    "unreadable branch rules",
                    (|fx: &Fixture| {
                        fs::write(
                            fx.forge.join("required-rules-error"),
                            "HTTP 500: Internal Server Error\n",
                        )
                        .unwrap();
                    }) as fn(&Fixture),
                ),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    fx.script_checks(&["success"]);
                    open_for_completion(&fx, &host);
                    setup(&fx);
                    let merged_report = serde_json::to_string(&json!({
                        "run_id": "impl-run",
                        "criteria": [
                            {
                                "criterion": 1,
                                "status": "partial",
                                "reason": "merge",
                                "owed_to": "merged",
                            },
                            {
                                "criterion": 2,
                                "status": "partial",
                                "reason": "checks",
                                "owed_to": "required_checks",
                            },
                        ]
                    }))
                    .unwrap();
                    locked(&host.history)
                        .entry(TASK_ID.to_string())
                        .or_default()
                        .push(
                            TaskHistoryEntry::new(
                                Utc::now(),
                                "system",
                                UNMET_CRITERIA_REPORTED_EVENT,
                            )
                            .with_note(Some(merged_report)),
                        );

                    let outcome = action(&host, "pr_complete", &fx.complete_input());
                    // A ruleset context missing from the rollup is pending, and an
                    // unreadable rules read fails closed. Neither lands. Classic
                    // GraphQL-only configuration and an unknown baseRef stay on
                    // the previous path: REST sees no required checks, the head's
                    // required check passed, and the owed required-checks
                    // criterion still holds after the merge.
                    if matches!(
                        case,
                        "ruleset configured check absent from merged head rollup"
                            | "unreadable branch rules"
                    ) {
                        let error = outcome.expect_err(case).to_string();
                        if case.starts_with("ruleset") {
                            assert!(
                                error.contains("required checks still pending: lint"),
                                "{case}: {error}"
                            );
                        } else {
                            assert!(
                                error.contains("could not be read")
                                    && error.contains("refusing to land"),
                                "{case}: {error}"
                            );
                        }
                        assert!(fx.merge_requests().is_empty(), "{case}");
                        assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{case}");
                        assert!(
                            notes(&host, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT).is_empty(),
                            "{case}"
                        );
                    } else {
                        let completed = outcome.expect(case);
                        assert_eq!(completed["merge"]["merged"], true, "{case}: {completed}");
                        assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{case}");
                        assert_eq!(completed["completed_task_ids"], json!([]), "{case}");
                        assert_eq!(
                            completed["unmet_criteria_task_ids"],
                            json!([TASK_ID]),
                            "{case}"
                        );
                        let met = notes(&host, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT);
                        assert_eq!(met.len(), 1, "{case}: merged criterion still met: {met:?}");
                        let record: Value = serde_json::from_str(&met[0]).unwrap();
                        assert_eq!(record["criteria"].as_array().unwrap().len(), 1, "{case}");
                        assert_eq!(record["criteria"][0]["criterion"], 1, "{case}");
                        assert_eq!(record["criteria"][0]["owed_to"], "merged", "{case}");
                        let held = notes(&host, UNMET_CRITERIA_HELD_EVENT);
                        assert_eq!(held.len(), 1, "{case}: {held:?}");
                        assert!(held[0].contains("criterion 2 partial"), "{case}: {held:?}");
                    }
                });
            }
        },
    );
}

pub(super) fn bubblewrap_coverage(head: &str, tests: &[&str]) -> ObservedEvidence {
    let mut coverage = ObservedEvidence::new(
        PostHandoffEvidence::BubblewrapTests,
        format!("hosted Linux CI passed on head {head}"),
    );
    coverage.bubblewrap_tests = tests.iter().map(|test| (*test).to_string()).collect();
    coverage
}

pub(super) fn seed_bubblewrap_report(host: &DeliveryHost, test: &str) {
    let report = json!({
        "run_id": "impl-run",
        "criteria": [{
            "criterion": 3,
            "status": "partial",
            "reason": "namespace refused",
            "owed_to": "bubblewrap_tests",
            "bubblewrap_tests": [test],
        }]
    });
    locked(&host.history)
        .entry(TASK_ID.to_string())
        .or_default()
        .push(
            TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_REPORTED_EVENT)
                .with_note(Some(report.to_string())),
        );
}

#[test]
fn a_partial_owed_to_bubblewrap_tests_completes_after_confirmed_merge_when_second_read_fails() {
    let test_id = "orbit-engine example::test";
    isolated(
        "owed_evidence::a_partial_owed_to_bubblewrap_tests_completes_after_confirmed_merge_when_second_read_fails",
        |sandbox| {
            for (case, merge_outcome, merged_after_polls) in [
                ("synchronous merge", None, None),
                ("in-progress merge", Some("in_progress"), Some("1")),
                (
                    "ambiguous merge reconciled",
                    Some("server_error+merged"),
                    None,
                ),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    fx.script_checks(&["success"]);
                    open_for_completion(&fx, &host);
                    seed_bubblewrap_report(&host, test_id);
                    if let Some(outcome) = merge_outcome {
                        fx.script_merges(&[outcome]);
                    }
                    if let Some(polls) = merged_after_polls {
                        fx.write_forge("merge-after-polls", polls);
                    }
                    host.script_bubblewrap(vec![
                        Ok(Some(bubblewrap_coverage(&fx.candidate, &[test_id]))),
                        Err(OrbitError::Execution(
                            "transient artifact read failure".into(),
                        )),
                    ]);

                    let mut input = fx.complete_input();
                    input["max_wait_seconds"] = json!(30);
                    let completed = complete_with_logical_clock(&host, &input)
                        .unwrap_or_else(|error| panic!("{case}: {error}"));
                    assert_eq!(completed["merge"]["merged"], true, "{case}: {completed}");
                    assert_eq!(host.status(TASK_ID), TaskStatus::Done, "{case}");
                    assert_eq!(completed["completed_task_ids"], json!([TASK_ID]), "{case}");
                    assert_eq!(completed["unmet_criteria_task_ids"], json!([]), "{case}");
                    assert!(
                        notes(&host, UNMET_CRITERIA_HELD_EVENT).is_empty(),
                        "{case}: no hold recorded"
                    );
                    let met = notes(&host, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT);
                    assert_eq!(met.len(), 1, "{case}: {met:?}");
                    let record: Value = serde_json::from_str(&met[0]).unwrap();
                    assert_eq!(record["criteria"][0]["criterion"], 3, "{case}");
                    assert_eq!(
                        record["criteria"][0]["owed_to"], "bubblewrap_tests",
                        "{case}"
                    );
                    let evidence = record["criteria"][0]["evidence"].as_str().unwrap();
                    assert!(evidence.contains(test_id), "{case}: {evidence}");
                    assert_eq!(
                        host.bubblewrap_calls(),
                        vec![(42, fx.candidate.clone(), true)],
                        "{case}: preflight verified exact head once"
                    );
                });
            }
        },
    );
}

#[test]
fn pr_complete_recovery_after_uncertain_merge_uses_preflight_only_for_verified_head() {
    let test_id = "orbit-engine example::test";
    isolated(
        "owed_evidence::pr_complete_recovery_after_uncertain_merge_uses_preflight_only_for_verified_head",
        |sandbox| {
            // Matching verified head: Attempt 1 merges on the remote but fails
            // reconciliation, leaving the persisted preflight on mutation history.
            // Attempt 2 recovers with the second hosted read failing, settling once.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = fx_host(row);
                fx.script_checks(&["success"]);
                open_for_completion(&fx, &host);
                seed_bubblewrap_report(&host, test_id);
                fx.script_merges(&["server_error+merged"]);
                fx.write_forge("reconcile-status", "{}");
                fx.write_forge("reconcile-error", "HTTP 502: Bad Gateway\n");
                host.script_bubblewrap(vec![
                    Ok(Some(bubblewrap_coverage(&fx.candidate, &[test_id]))),
                    Err(OrbitError::Execution(
                        "transient artifact read failure".into(),
                    )),
                ]);

                let first_err = action(&host, "pr_complete", &fx.complete_input())
                    .expect_err("first attempt fails uncertainly after merge");
                assert!(
                    first_err
                        .to_string()
                        .contains("reconciliation was inconclusive"),
                    "{first_err}"
                );
                assert_eq!(host.status(TASK_ID), TaskStatus::Review);
                assert!(notes(&host, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT).is_empty());

                fs::remove_file(fx.forge.join("reconcile-status")).unwrap();
                fs::remove_file(fx.forge.join("reconcile-error")).unwrap();

                let recovered = action_ok(&host, "pr_complete", &fx.complete_input());
                assert_eq!(recovered["merge"]["merged"], true, "{recovered}");
                assert_eq!(host.status(TASK_ID), TaskStatus::Done);
                let met = notes(&host, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT);
                assert_eq!(met.len(), 1, "criterion met recorded once: {met:?}");
                assert!(notes(&host, UNMET_CRITERIA_HELD_EVENT).is_empty());
                assert_eq!(
                    host.bubblewrap_calls(),
                    vec![(42, fx.candidate.clone(), true)],
                    "recovery reuses preflight for the matching verified head"
                );
            });

            // Head mismatch: persisted preflight from an earlier head must not
            // settle a merge that landed a different head.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = fx_host(row);
                fx.script_checks(&["success"]);
                open_for_completion(&fx, &host);
                seed_bubblewrap_report(&host, test_id);

                let old_head = fx.candidate.clone();
                let mut input = fx.republished_completion_input(&host);
                let new_head = input["published_head_sha"].as_str().unwrap().to_string();
                assert_ne!(old_head, new_head);

                // Record mutation provenance carrying preflight coverage for `old_head`
                // while the remote PR merged `new_head`.
                locked(&host.history)
                    .entry(TASK_ID.to_string())
                    .or_default()
                    .push(
                        TaskHistoryEntry::new(
                            Utc::now(),
                            "system",
                            orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT,
                        )
                        .with_note(Some(
                            json!({
                                "run_id": RUN_ID,
                                "attempt_id": "prior-attempt",
                                "operation": "merge",
                                "pr_number": PR_NUMBER,
                                "head_sha": old_head,
                                "post_handoff_evidence": [
                                    bubblewrap_coverage(&old_head, &[test_id]),
                                ],
                            })
                            .to_string(),
                        )),
                    );
                let landed = fx.git(&["rev-parse", "HEAD"]);
                fx.write_forge("merged", &landed);
                fx.write_forge("merged-head", &new_head);
                host.script_bubblewrap(vec![Err(OrbitError::Execution(
                    "transient artifact read failure".into(),
                ))]);

                input["max_wait_seconds"] = json!(0);
                let completed = action_ok(&host, "pr_complete", &input);
                assert_eq!(completed["merge"]["merged"], true, "{completed}");
                assert_eq!(host.status(TASK_ID), TaskStatus::Review);
                assert_eq!(completed["completed_task_ids"], json!([]));
                assert_eq!(completed["unmet_criteria_task_ids"], json!([TASK_ID]));
                assert!(
                    notes(&host, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT).is_empty(),
                    "old-head preflight must not satisfy a different merged head"
                );
                assert_eq!(notes(&host, UNMET_CRITERIA_HELD_EVENT).len(), 1);
                assert_eq!(
                    host.bubblewrap_calls(),
                    vec![(42, new_head, false)],
                    "head mismatch falls back to fresh lookup for the merged head"
                );
            });
        },
    );
}
