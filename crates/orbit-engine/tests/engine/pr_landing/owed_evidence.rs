//! A `partial` criterion owed to post-handoff evidence through the public
//! `pr_complete` action: the PR's required checks passing on the merged head
//! meet a criterion owed to them; a partial with no evidence kind, or owed to
//! evidence completion does not observe, still holds the task in review.

use orbit_types::workflow::{
    UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UNMET_CRITERIA_REPORTED_EVENT,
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

fn notes(host: &DeliveryHost, event: &str) -> Vec<String> {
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

                    let completed = action_ok(&host, "pr_complete", &fx.complete_input());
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
                });
            }
        },
    );
}
