//! A `partial` criterion owed to post-handoff evidence does not refuse a
//! landing that checks that evidence itself: `workflow land` and the owner's
//! automatic landing merge the pull request after its required checks passed,
//! settle the task to done and record the criterion met with the evidence. A
//! partial with no evidence kind still refuses before anything merges, and an
//! external merge settles a partial owed to the merge but not one owed to
//! required checks it never observed. When the first read of a merge Orbit
//! made fails, a retry settles that same merge with the check evidence the
//! landing recorded, and never merges again.

use orbit_core::app::task::{
    MERGE_SETTLEMENT_REFUSED_EVENT, MergeSettlementRefusal, MergeSettlementRefusalCode,
};
use orbit_core::runtime::task_pr_forge::BaseCiRun;
use orbit_types::task::{RecordedFinalRecovery, TaskHistoryEntry};
use orbit_types::workflow::handoff::TaskHandoff;
use orbit_types::workflow::{
    FailureActivityCheckpoint, FailureHandoffDecision, RecoveryFault, UNMET_CRITERIA_HELD_EVENT,
    UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UnmetCriteriaReport,
};

use super::*;

const HIGHER_PR: u64 = LAND_PR + 1;

const OTHER_HEAD: &str = "1111111111111111111111111111111111111111";

const OTHER_MERGE_COMMIT: &str = "2222222222222222222222222222222222222222";

crate::scenario_table!(
    owed_evidence,
    land_requires_exact_head_coverage_for_each_bubblewrap_criterion,
    land_merges_a_task_whose_only_partial_is_owed_to_required_checks,
    land_still_refuses_a_partial_with_no_evidence_kind_before_merging,
    landing_refuses_an_open_pr_when_a_sibling_criterion_is_not_owed_to_the_landing,
    auto_landing_merges_and_settles_a_partial_owed_to_required_checks,
    an_external_merge_meets_a_partial_owed_to_the_merge_but_not_to_required_checks,
    a_verified_merge_records_its_criterion_beside_a_manual_one_once,
    already_recorded_pre_merge_and_merged_criteria_are_not_duplicated_or_reheld,
    actor_attributed_settlement_writes_met_by_pipeline_as_system_for_current_hold,
    an_unverified_merge_records_no_criterion_beside_a_manual_one,
    land_binds_settlement_and_check_evidence_to_the_merged_pr_head,
    land_holds_when_merged_pr_identity_disagrees_with_checked_head,
    a_retry_settles_a_native_merge_whose_first_settlement_read_failed,
    inconclusive_required_checks_do_not_prove_a_native_merge,
    an_older_report_owing_base_ci_answers_scope_missing_with_the_runs_found,
    a_preserved_backlog_task_keeps_scope_missing_after_the_sweep_records_its_hold,
    the_owner_refuses_a_claimed_handoff_whose_base_ci_proof_is_faulty
);

pub(super) fn base_ci_run(workflow: &str, run_id: u64, result: &str) -> BaseCiRun {
    BaseCiRun {
        workflow: workflow.into(),
        run_id,
        attempt: Some(1),
        event: "push".into(),
        result: result.into(),
    }
}

/// Green base CI settles neither an older report nor one that names its proof.
/// Only the older one lacks a scope to name, and only the operator's command
/// reads base CI.
fn an_older_report_owing_base_ci_answers_scope_missing_with_the_runs_found() {
    for (number, proof) in [(731, None), (732, Some(json!({"scope": "all"})))] {
        let older = proof.is_none();
        let fx = Fixture::new();
        let task = fx.add_task("Owed to base CI", TaskStatus::Review, &[number]);
        fx.merge(number, &task, BOT, &fx.base.clone());
        auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
        let mut entry = json!({"criterion": 3, "status": "partial", "reason": "the Linux suite",
                               "owed_to": "base_ci"});
        if let Some(proof) = proof {
            entry["base_ci"] = proof;
        }
        fx.report_unmet_criteria(
            &task,
            &json!({"run_id": "jrun-impl", "criteria": [entry]}).to_string(),
        );
        fx.forge.0.lock().unwrap().base_ci = vec![
            base_ci_run("CI", 41, "success"),
            base_ci_run("macOS", 42, "success"),
        ];

        assert!(fx.settle_all().is_empty(), "older={older}");
        assert!(fx.forge.0.lock().unwrap().base_ci_reads.is_empty());

        let error = fx.settle_err(&task, "green base CI settles nothing");
        assert!(error.contains("criterion 3 partial"), "{error}");
        let reads = fx.forge.0.lock().unwrap().base_ci_reads.clone();
        if older {
            let [(commit, branch)] = reads.as_slice() else {
                panic!("one base CI read: {reads:?}");
            };
            assert_eq!(branch, &fx.base);
            has_all(
                &error,
                &[
                    "scope_missing: the report owes criterion 3 to base_ci",
                    &format!("Base CI on {commit}: CI success (run 41 attempt 1, push)"),
                    "macOS success (run 42 attempt 1, push)",
                    &format!("`orbit task update {task} --approve`"),
                ],
                "older report",
            );
        } else {
            assert!(!error.contains("scope_missing"), "{error}");
            assert!(reads.is_empty(), "{reads:?}");
        }
        fx.assert_status(&task, TaskStatus::Review, "held");
        assert!(met_entries(&fx, &task).is_empty());

        task::approve_task(&fx.runtime, &task, None, None).expect("the named command accepts it");
        fx.assert_done(&task, "approved");
    }
}

/// A preserved-delivery `backlog` task with an older `base_ci` report still
/// answers `scope_missing` with the merge commit's base CI runs after the
/// owner sweep has recorded its `unmet_criteria_held` refusal, while the sweep
/// still records that refusal once without reading base CI and skips redundant
/// forge reads on subsequent sweeps.
fn a_preserved_backlog_task_keeps_scope_missing_after_the_sweep_records_its_hold() {
    let fx = Fixture::new();
    let number = 733;
    let task = fx.add_task("Backlog owed to base CI", TaskStatus::Backlog, &[number]);
    let run_id = auto_landing::delivery_run(&fx, &task, "done", JobRunState::Failed, None);
    let stored = task::get_task(fx.runtime.stored(), &task).unwrap();
    let mut state = PipelineState::new(
        run_id.clone(),
        "task_pr_pipeline".into(),
        json!({"task_ids": [task], "completion": "done"}),
    );
    state.failure_activity_checkpoint = Some(FailureActivityCheckpoint {
        activity_name: "pr_failure_handoff".into(),
        failed_step_id: "review".into(),
        output: json!({
            "decision": FailureHandoffDecision::BlockedFailurePr.as_str(),
            "pr_number": number.to_string(),
            "branch": format!("orbit/{task}-47642870"),
            "head_sha": LAND_HEAD,
            "task_spec_digest": stored.spec_digest(),
        }),
    });
    orbit_core::app::run::write_run_state(fx.runtime.stored(), &run_id, &state).unwrap();
    EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                job_run_id: Some(run_id.clone()),
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", "final_recovery").with_decision(
                        Some(TaskDecision::FinalRecovery {
                            run_id: run_id.clone(),
                            decision: "requeue".into(),
                            outcome: RecordedFinalRecovery::Requeued,
                            fault: RecoveryFault::Unknown,
                            fault_evidence: String::new(),
                            fault_judged_by: None,
                        }),
                    ),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    fx.merge(number, &task, BOT, &fx.base.clone());
    {
        let mut state = fx.forge.0.lock().unwrap();
        let checks = FakeForge::blockers(state.recent[0].pull.clone(), false);
        state.merged_checks.insert(number, checks);
    }
    fx.report_unmet_criteria(
        &task,
        &json!({
            "run_id": "jrun-impl",
            "criteria": [{
                "criterion": 3,
                "status": "partial",
                "reason": "the Linux suite",
                "owed_to": "base_ci",
            }],
        })
        .to_string(),
    );
    fx.forge.0.lock().unwrap().base_ci = vec![
        base_ci_run("CI", 41, "success"),
        base_ci_run("macOS", 42, "success"),
    ];

    let refusals = || -> Vec<MergeSettlementRefusal> {
        task::get_task_history(fx.runtime.stored(), &task)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.event == MERGE_SETTLEMENT_REFUSED_EVENT)
            .map(|entry| {
                serde_json::from_str::<MergeSettlementRefusal>(entry.note.as_deref().unwrap())
                    .unwrap()
            })
            .collect()
    };
    let assert_scope_missing = |error: &str, case: &str| {
        has_all(
            error,
            &[
                "criterion 3 partial",
                "stays backlog",
                "scope_missing: the report owes criterion 3 to base_ci",
                &format!("Base CI on {MERGE_COMMIT}: CI success (run 41 attempt 1, push)"),
                "macOS success (run 42 attempt 1, push)",
                "follow the steps above; approval applies only to a review task",
            ],
            case,
        );
    };

    // Before any sweep: operator settlement answers scope_missing with base CI runs.
    let before = fx.settle_err(&task, "before sweep");
    assert_scope_missing(&before, "before sweep");
    assert_eq!(
        fx.forge.0.lock().unwrap().base_ci_reads,
        vec![(MERGE_COMMIT.to_string(), fx.base.clone())]
    );
    assert!(
        refusals().is_empty(),
        "operator route records no sweep refusal"
    );
    fx.assert_status(&task, TaskStatus::Backlog, "held before sweep");

    // First sweep: records one unmet_criteria_held refusal without reading base CI.
    assert!(fx.settle_all().is_empty());
    assert_eq!(fx.forge.merged_list_reads(), 1);
    assert_eq!(fx.forge.0.lock().unwrap().base_ci_reads.len(), 1);
    let recorded = refusals();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(
        recorded[0].code,
        MergeSettlementRefusalCode::UnmetCriteriaHeld
    );
    assert_eq!(recorded[0].pull_request, number);
    assert_eq!(recorded[0].head_sha, LAND_HEAD);
    assert_eq!(recorded[0].merge_commit.as_deref(), Some(MERGE_COMMIT));
    assert!(
        recorded[0].reason.contains("criterion 3 partial"),
        "{recorded:?}"
    );

    // Second sweep: skips redundant forge reads and adds no duplicate refusal.
    assert!(fx.settle_all().is_empty());
    assert_eq!(fx.forge.merged_list_reads(), 1);
    assert_eq!(fx.forge.0.lock().unwrap().base_ci_reads.len(), 1);
    assert_eq!(refusals().len(), 1);

    // After sweep: operator settlement still answers scope_missing with base CI runs.
    let after = fx.settle_err(&task, "after sweep");
    assert_scope_missing(&after, "after sweep");
    assert_eq!(
        fx.forge.0.lock().unwrap().base_ci_reads,
        vec![
            (MERGE_COMMIT.to_string(), fx.base.clone()),
            (MERGE_COMMIT.to_string(), fx.base.clone()),
        ]
    );
    fx.assert_status(&task, TaskStatus::Backlog, "held after sweep");
    assert!(met_entries(&fx, &task).is_empty());
}

fn the_owner_refuses_a_claimed_handoff_whose_base_ci_proof_is_faulty() {
    let tests = |tests: Value| json!({"scope": "tests", "platform": "linux", "tests": tests});
    let faults = [
        ("base_ci", None, "without saying which proof"),
        ("merged", Some(json!({"scope": "all"})), "remove `base_ci`"),
        ("base_ci", Some(tests(json!([]))), "at least one exact"),
        (
            "base_ci",
            Some(tests(json!(["mod::test"]))),
            "at least one exact",
        ),
        (
            "base_ci",
            Some(tests(json!(["orbit-core::runtime mod::test"]))),
            "no acceptance criterion names",
        ),
        ("base_ci", Some(json!({"scope": "all"})), ""),
    ];
    let fx = Fixture::new();
    let (task, claim_id, worker) = fx.bound_claim(4990, LANDING, false);
    let handoff = fx.handoff_obj(
        &task,
        &claim_id,
        4990,
        (rev("a", "b"), rev("c", "d")),
        HandoffDelivery::PullRequest { number: 4990 },
        "Outcome: success",
    );
    let worker = worker.with_handoff_observation(obs(&handoff.candidate, vec![], None));
    let wire = |owed_to: &str, proof: Option<Value>| {
        let mut entry =
            json!({"criterion": 1, "status": "partial", "reason": "x", "owed_to": owed_to});
        if let Some(proof) = proof {
            entry["base_ci"] = proof;
        }
        let mut wire = serde_json::to_value(&handoff).unwrap();
        wire["unmet_criteria"] = json!([entry]);
        serde_json::from_value::<TaskHandoff>(wire)
    };

    // A platform without per-test results does not decode as a handoff.
    let macos = json!({"scope": "tests", "platform": "macos", "tests": ["a b"]});
    let error = wire("base_ci", Some(macos)).unwrap_err().to_string();
    assert!(error.contains("expected `linux`"), "{error}");

    for (index, (owed_to, proof, refusal)) in faults.into_iter().enumerate() {
        let accept = ClaimMutation::AcceptHandoff(wire(owed_to, proof).unwrap());
        let result = mutate(&fx, &worker, &format!("handoff-{index}"), accept);
        if refusal.is_empty() {
            result.expect("a stated proof is accepted");
            fx.assert_status(&task, TaskStatus::Review, "accepted");
        } else {
            let error = result.map(|_| ()).expect_err(refusal).to_string();
            assert!(error.contains(refusal), "{refusal}: {error}");
            fx.assert_status(&task, TaskStatus::InProgress, refusal);
        }
    }
    let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    let report = UnmetCriteriaReport::current(&history).unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(&report.criteria[0]).unwrap()["base_ci"],
        json!({"scope": "all"})
    );
}

fn land_requires_exact_head_coverage_for_each_bubblewrap_criterion() {
    let first = "orbit-core::runtime boundary::first";
    let second = "orbit-core::runtime boundary::second";
    for case in [
        "green",
        "auto",
        "missing coverage",
        "missing test",
        "stale head",
        "red",
        "missing check",
        "inconclusive check",
        "non-sandbox",
    ] {
        let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
        let state = if case == "auto" {
            JobRunState::Success
        } else {
            JobRunState::Held
        };
        auto_landing::delivery_run(&fx, &task, "done", state, None);
        let sibling = if case == "non-sandbox" {
            json!({"criterion": 2, "status": "partial", "reason": "manual QA remains"})
        } else {
            json!({"criterion": 2, "status": "partial", "reason": "namespace refused",
                   "owed_to": "bubblewrap_tests", "bubblewrap_tests": [second]})
        };
        fx.report_unmet_criteria(
            &task,
            &json!({
                "run_id": "jrun-impl",
                "criteria": [
                    {"criterion": 1, "status": "partial", "reason": "namespace refused",
                     "owed_to": "bubblewrap_tests", "bubblewrap_tests": [first]},
                    sibling
                ]
            })
            .to_string(),
        );
        {
            let mut state = forge.0.lock().unwrap();
            let head = if case == "stale head" {
                OTHER_HEAD
            } else {
                LAND_HEAD
            };
            let tests = if case == "missing test" {
                vec![first]
            } else {
                vec![first, second]
            };
            state.requires_status_checks = Some(true);
            if case != "missing coverage" {
                state.coverage =
                    Some((head.into(), tests.into_iter().map(str::to_owned).collect()));
            }
            if case == "red" {
                state.failed_checks.push("Check".into());
            }
            if case == "missing check" {
                state.missing_checks.push("Check".into());
            }
            if case == "inconclusive check" {
                state.inconclusive_checks.push("Test".into());
            }
        }
        if case == "auto" {
            auto_landing::observe_passed(&fx, &task);
            task::land_completion_authorized_tasks(&fx.runtime).unwrap();
        } else {
            let result = task::land_task_pull_request(&fx.runtime, &task, Some("operator"));
            assert_eq!(result.is_ok(), case == "green", "{case}: {result:?}");
        }
        if matches!(case, "green" | "auto") {
            assert_eq!(forge.merges(), vec![(LAND_PR, LAND_HEAD.into())], "{case}");
            fx.assert_done(&task, case);
            let entries = met_entries(&fx, &task);
            assert_eq!(entries.len(), 1, "{case}");
            let record: Value = serde_json::from_str(entries[0].note.as_deref().unwrap()).unwrap();
            assert_eq!(record["criteria"].as_array().unwrap().len(), 2, "{case}");
            assert_eq!(
                record["criteria"][0]["owed_to"], "bubblewrap_tests",
                "{case}"
            );
        } else {
            assert!(forge.merges().is_empty(), "{case}");
            assert!(met_entries(&fx, &task).is_empty(), "{case}");
            fx.assert_status(&task, TaskStatus::Review, case);
        }
    }
}

fn report_owed(fx: &Fixture, task: &str, owed_to: Option<&str>) {
    let mut criterion =
        json!({"criterion": 3, "status": "partial", "reason": "runs after handoff"});
    if let Some(owed_to) = owed_to {
        criterion["owed_to"] = json!(owed_to);
    }
    fx.report_unmet_criteria(
        task,
        &json!({"run_id": "jrun-impl", "criteria": [criterion]}).to_string(),
    );
}

fn met_entries(fx: &Fixture, task: &str) -> Vec<TaskHistoryEntry> {
    task::get_task_history(fx.runtime.stored(), task)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == UNMET_CRITERIA_MET_BY_PIPELINE_EVENT)
        .collect()
}

/// The one met-by-pipeline record names criterion 3, `owed_to` and evidence
/// containing every part of `evidence`.
fn assert_met(fx: &Fixture, task: &str, owed_to: &str, evidence: &[&str], case: &str) {
    let met = met_entries(fx, task);
    assert_eq!(met.len(), 1, "{case}: {met:?}");
    let record: Value = serde_json::from_str(met[0].note.as_deref().unwrap()).unwrap();
    assert_eq!(record["run_id"], "jrun-impl", "{case}");
    assert_eq!(record["criteria"][0]["criterion"], 3, "{case}");
    assert_eq!(record["criteria"][0]["owed_to"], owed_to, "{case}");
    let detail = record["criteria"][0]["evidence"].as_str().unwrap();
    for part in evidence {
        assert!(detail.contains(part), "{case}: missing {part}: {detail}");
    }
}

fn land_merges_a_task_whose_only_partial_is_owed_to_required_checks() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    // A run with completion authority: without one the operator's merge
    // decides and no report holds.
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Held, None);
    report_owed(&fx, &task, Some("required_checks"));
    let landed = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
        .expect("a partial owed to the required checks lands");
    assert_eq!(landed.status, TaskStatus::Done, "{landed:?}");
    assert!(landed.settlement_pending.is_none(), "{landed:?}");
    assert_eq!(forge.merges(), vec![(LAND_PR, LAND_HEAD.to_string())]);
    fx.assert_done(&task, "land settles the task");
    assert_met(
        &fx,
        &task,
        "required_checks",
        &[&format!("passed on head {LAND_HEAD}"), "Test"],
        "land",
    );
}

fn land_still_refuses_a_partial_with_no_evidence_kind_before_merging() {
    for owed_to in [None, Some("base_ci")] {
        let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
        auto_landing::delivery_run(&fx, &task, "done", JobRunState::Held, None);
        report_owed(&fx, &task, owed_to);
        let error = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
            .expect_err("an unobservable partial still refuses")
            .to_string();
        assert!(
            error.contains("task_landing_refused") && error.contains("criterion 3 partial"),
            "{owed_to:?}: {error}"
        );
        assert!(forge.merges().is_empty(), "{owed_to:?}: nothing merges");
        fx.assert_status(&task, TaskStatus::Review, "refused land stays in review");
        assert!(met_entries(&fx, &task).is_empty(), "{owed_to:?}");
    }
}

/// A sibling `partial` owed to the merge or the required checks must not
/// admit an open pull request while another criterion is unmet or owed to
/// nothing the landing observes: both landing routes refuse, merge nothing
/// and record nothing.
fn landing_refuses_an_open_pr_when_a_sibling_criterion_is_not_owed_to_the_landing() {
    let siblings = [
        (
            "manual partial",
            json!({"status": "partial", "reason": "manual QA"}),
        ),
        (
            "base_ci partial",
            json!({"status": "partial", "reason": "after CI", "owed_to": "base_ci"}),
        ),
        ("unmet", json!({"status": "unmet", "reason": "not done"})),
    ];
    for owed_to in ["merged", "required_checks"] {
        for (kind, sibling) in &siblings {
            for auto_land in [false, true] {
                let case = format!("{owed_to} + {kind}, auto={auto_land}");
                let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
                if auto_land {
                    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
                    auto_landing::observe_passed(&fx, &task);
                } else {
                    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Held, None);
                }
                let mut second = sibling.clone();
                second["criterion"] = json!(2);
                fx.report_unmet_criteria(
                    &task,
                    &json!({"run_id": "jrun-impl", "criteria": [
                        {"criterion": 1, "status": "partial", "reason": "owed", "owed_to": owed_to},
                        second,
                    ]})
                    .to_string(),
                );
                if auto_land {
                    let landed = task::land_completion_authorized_tasks(&fx.runtime).unwrap();
                    assert!(landed.is_empty(), "{case}: {landed:?}");
                } else {
                    let error = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
                        .expect_err("a sibling that nothing proves refuses")
                        .to_string();
                    assert!(
                        error.contains("task_landing_refused") && error.contains("criterion 2"),
                        "{case}: {error}"
                    );
                }
                assert!(forge.merges().is_empty(), "{case}: nothing merges");
                fx.assert_status(&task, TaskStatus::Review, &case);
                assert!(met_entries(&fx, &task).is_empty(), "{case}");
            }
        }
    }
}

fn auto_landing_merges_and_settles_a_partial_owed_to_required_checks() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    auto_landing::observe_passed(&fx, &task);
    report_owed(&fx, &task, Some("required_checks"));
    let landed = task::land_completion_authorized_tasks(&fx.runtime).unwrap();
    assert_eq!(landed.len(), 1, "{landed:?}");
    assert_eq!(forge.merges().len(), 1);
    fx.assert_done(&task, "the owner's landing settles the task");
    assert_met(
        &fx,
        &task,
        "required_checks",
        &[&format!("passed on head {LAND_HEAD}")],
        "auto landing",
    );
}

fn an_external_merge_meets_a_partial_owed_to_the_merge_but_not_to_required_checks() {
    // Required checks: an external merge observed none of them, so it holds.
    let fx = Fixture::new();
    let task = fx.add_task("Owed to checks", TaskStatus::Review, &[711]);
    fx.merge(711, &task, BOT, &fx.base.clone());
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    report_owed(&fx, &task, Some("required_checks"));
    let error = fx.settle_err(&task, "required checks were not observed");
    assert!(error.contains("criterion 3 partial"), "{error}");
    fx.assert_status(&task, TaskStatus::Review, "held");
    assert!(met_entries(&fx, &task).is_empty());

    // The merge: the settlement verified it, so the task settles.
    let fx = Fixture::new();
    let task = fx.add_task("Owed to the merge", TaskStatus::Review, &[712]);
    fx.merge(712, &task, BOT, &fx.base.clone());
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    report_owed(&fx, &task, Some("merged"));
    let settlement = fx.settle_one(&task);
    assert_eq!(settlement.pr_number, 712);
    fx.assert_done(&task, "a partial owed to the merge settles");
    assert_met(
        &fx,
        &task,
        "merged",
        &["pull request #712 merged", &settlement.merge_commit],
        "external merge",
    );
}

/// Criterion 1 is owed to the merge; criterion 2 awaits manual QA (no
/// evidence kind), so only a person releases the task.
fn report_merge_and_manual(fx: &Fixture, task: &str) {
    fx.report_unmet_criteria(
        task,
        &json!({"run_id": "jrun-impl", "criteria": [
            {"criterion": 1, "status": "partial", "reason": "after handoff", "owed_to": "merged"},
            {"criterion": 2, "status": "partial", "reason": "manual QA"},
        ]})
        .to_string(),
    );
}

fn assert_met_criterion_one(fx: &Fixture, task: &str, merge_commit: &str, case: &str) {
    let met = met_entries(fx, task);
    assert_eq!(met.len(), 1, "{case}: {met:?}");
    let record: Value = serde_json::from_str(met[0].note.as_deref().unwrap()).unwrap();
    let criteria = record["criteria"].as_array().unwrap();
    assert_eq!(criteria.len(), 1, "{case}: {record}");
    assert_eq!(criteria[0]["criterion"], 1, "{case}");
    assert_eq!(criteria[0]["owed_to"], "merged", "{case}");
    assert!(
        criteria[0]["evidence"]
            .as_str()
            .unwrap()
            .contains(merge_commit),
        "{case}: {record}"
    );
}

fn a_verified_merge_records_its_criterion_beside_a_manual_one_once() {
    // Operator route: the merged PR proves criterion 1; criterion 2 holds.
    let fx = Fixture::new();
    let task = fx.add_task("Merge and manual", TaskStatus::Review, &[721]);
    fx.merge(721, &task, BOT, &fx.base.clone());
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    report_merge_and_manual(&fx, &task);
    let error = fx.settle_err(&task, "the manual criterion holds the task");
    assert!(error.contains("criterion 2 partial"), "{error}");
    assert!(!error.contains("criterion 1 partial"), "{error}");
    assert_eq!(fx.forge.merged_single_reads(), 1);
    fx.assert_status(&task, TaskStatus::Review, "operator route holds");
    assert_met_criterion_one(&fx, &task, "pull request #721 merged", "operator");
    // Repeating the settlement skips candidate selection before calling the forge.
    let repeat_error = fx.settle_err(&task, "still held");
    assert!(
        repeat_error.contains("criterion 2 partial"),
        "{repeat_error}"
    );
    assert!(
        !repeat_error.contains("criterion 1 partial"),
        "{repeat_error}"
    );
    assert_eq!(
        fx.forge.merged_single_reads(),
        1,
        "repeat settle_externally_merged_task must not re-poll the forge"
    );
    assert_eq!(met_entries(&fx, &task).len(), 1);

    // Owner sweep route.
    let fx = Fixture::new();
    let task = fx.add_task("Merge and manual sweep", TaskStatus::Review, &[722]);
    fx.merge(722, &task, BOT, &fx.base.clone());
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    report_merge_and_manual(&fx, &task);
    assert!(fx.settle_all().is_empty());
    assert_eq!(fx.forge.merged_list_reads(), 1);
    fx.assert_status(&task, TaskStatus::Review, "sweep route holds");
    assert_met_criterion_one(&fx, &task, "pull request #722 merged", "sweep");
    assert!(fx.settle_all().is_empty());
    assert_eq!(
        fx.forge.merged_list_reads(),
        1,
        "repeat settle_externally_merged_tasks with no other candidate must not call merged_pull_requests"
    );
    assert_eq!(met_entries(&fx, &task).len(), 1, "a repeated sweep");
}

fn append_met_history(fx: &Fixture, task: &str, by: &str, criteria: Value) {
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), by, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT)
                        .with_note(Some(
                            json!({"run_id": "jrun-impl", "criteria": criteria}).to_string(),
                        )),
                ],
                ..TaskAutomationUpdate::default()
            },
        )
        .unwrap();
}

fn report_merged_checks_and_manual(fx: &Fixture, task: &str) {
    fx.report_unmet_criteria(
        task,
        &json!({
            "run_id": "jrun-impl",
            "criteria": [
                {
                    "criterion": 1,
                    "status": "partial",
                    "reason": "after handoff",
                    "owed_to": "merged"
                },
                {
                    "criterion": 2,
                    "status": "partial",
                    "reason": "CI required",
                    "owed_to": "required_checks"
                },
                {
                    "criterion": 3,
                    "status": "partial",
                    "reason": "manual QA"
                },
            ]
        })
        .to_string(),
    );
}

fn already_recorded_pre_merge_and_merged_criteria_are_not_duplicated_or_reheld() {
    let met_merged = json!({
        "criterion": 1,
        "owed_to": "merged",
        "evidence": "pull request #751 merged head abc into main as def",
    });
    let met_checks = json!({
        "criterion": 2,
        "owed_to": "required_checks",
        "evidence": "required checks passed on head abc: Test",
    });

    for (case, prior_entries) in [
        ("combined met entry", vec![json!([met_checks, met_merged])]),
        (
            "separate met entries",
            vec![json!([met_checks]), json!([met_merged])],
        ),
    ] {
        let fx = Fixture::new();
        let task = fx.add_task(case, TaskStatus::Review, &[751]);
        fx.merge(751, &task, BOT, &fx.base.clone());
        auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
        report_merged_checks_and_manual(&fx, &task);
        for criteria in &prior_entries {
            append_met_history(&fx, &task, "system", criteria.clone());
        }

        assert!(
            fx.settle_all().is_empty(),
            "{case}: held by manual criterion"
        );
        // The first sweep reads the forge once to record the merged-PR refusal
        // without duplicating already-recorded met entries; a repeat sweep
        // makes no further forge read.
        assert_eq!(
            fx.forge.merged_list_reads(),
            1,
            "{case}: one forge sweep read to record refusal"
        );
        assert!(
            fx.settle_all().is_empty(),
            "{case}: repeat sweep still held"
        );
        assert_eq!(
            fx.forge.merged_list_reads(),
            1,
            "{case}: repeat sweep skips forge read once refusal is recorded"
        );
        assert_eq!(
            met_entries(&fx, &task).len(),
            prior_entries.len(),
            "{case}: no duplicate met entry from sweep"
        );

        let error = fx.settle_err(&task, case);
        assert!(error.contains("criterion 3 partial"), "{case}: {error}");
        assert!(
            !error.contains("criterion 1") && !error.contains("criterion 2"),
            "{case}: already-recorded criteria must be omitted from hold: {error}"
        );
        assert_eq!(fx.forge.merged_single_reads(), 0, "{case}: no forge read");
        assert_eq!(
            met_entries(&fx, &task).len(),
            prior_entries.len(),
            "{case}: no duplicate met entry from single settle"
        );
    }

    // Only `required_checks` was recorded earlier: `merged` is still selected and
    // recorded once, while `required_checks` is omitted from the hold refusal.
    let fx = Fixture::new();
    let task = fx.add_task("Checks recorded earlier", TaskStatus::Review, &[752]);
    fx.merge(752, &task, BOT, &fx.base.clone());
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    report_merged_checks_and_manual(&fx, &task);
    append_met_history(&fx, &task, "system", json!([met_checks]));

    assert!(fx.settle_all().is_empty(), "held by manual criterion");
    assert_eq!(fx.forge.merged_list_reads(), 1);
    let entries = met_entries(&fx, &task);
    assert_eq!(entries.len(), 2, "merged criterion recorded once");
    let newest: Value = serde_json::from_str(entries[1].note.as_deref().unwrap()).unwrap();
    assert_eq!(newest["criteria"].as_array().unwrap().len(), 1);
    assert_eq!(newest["criteria"][0]["criterion"], 1);
    assert_eq!(newest["criteria"][0]["owed_to"], "merged");

    // Repeat sweep makes no forge call and adds no duplicate row.
    assert!(fx.settle_all().is_empty());
    assert_eq!(fx.forge.merged_list_reads(), 1);
    assert_eq!(met_entries(&fx, &task).len(), 2);

    let error = fx.settle_err(&task, "held only by manual criterion");
    assert!(error.contains("criterion 3 partial"), "{error}");
    assert!(
        !error.contains("criterion 1") && !error.contains("criterion 2"),
        "already-recorded criteria omitted from hold: {error}"
    );
    assert_eq!(fx.forge.merged_single_reads(), 0);
    assert_eq!(met_entries(&fx, &task).len(), 2);
}

fn actor_attributed_settlement_writes_met_by_pipeline_as_system_for_current_hold() {
    // Held settlement via DashboardAction::SettleMerged (non-automation actor).
    let fx = Fixture::new();
    let task = fx.add_task("Dashboard settle while held", TaskStatus::Review, &[761]);
    fx.merge(761, &task, BOT, &fx.base.clone());
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    report_merge_and_manual(&fx, &task);
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_HELD_EVENT)
                        .with_note(Some("held for review".into())),
                ],
                ..TaskAutomationUpdate::default()
            },
        )
        .unwrap();

    let error = task::exec(
        &orbit_core::composition::core_for_session(
            fx.runtime.clone(),
            orbit_core::app::Session::new(true),
        ),
        task::Command::dashboard(task::DashboardWrite {
            verb: "settle_merged",
            target_id: Some(task.clone()),
            caller: None,
            role: Some("dashboard".into()),
            model: None,
            detail: json!({}),
            origin: orbit_core::app::DashboardOrigin::default(),
            action: task::DashboardAction::SettleMerged {
                id: task.clone(),
                actor: "dashboard",
            },
        }),
    )
    .map(|_| ())
    .expect_err("manual criterion still holds")
    .to_string();
    assert!(error.contains("criterion 2 partial"), "{error}");

    let met = met_entries(&fx, &task);
    assert_eq!(met.len(), 1, "{met:?}");
    assert_eq!(met[0].by, "system");

    let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    let hold = UnmetCriteriaReport::current_hold(&history)
        .expect("readable")
        .expect("still held");
    assert_eq!(hold.summary(), "criterion 2 partial");

    // A forged non-automation entry claiming criterion 2 is met must still be ignored.
    append_met_history(
        &fx,
        &task,
        "human:operator",
        json!([{"criterion": 2, "owed_to": "merged", "evidence": "forged"}]),
    );
    let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    let hold = UnmetCriteriaReport::current_hold(&history)
        .expect("readable")
        .expect("forged entry ignored");
    assert_eq!(hold.summary(), "criterion 2 partial");

    // Settled-to-done landings with non-automation actors (`operator` and `owner-landing`)
    // also write `unmet_criteria_met_by_pipeline` as `system` while keeping the transition actor.
    for (auto_land, expected_transition_actor) in [(false, "operator"), (true, "owner-landing")] {
        let (fx, _, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
        if auto_land {
            auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
            auto_landing::observe_passed(&fx, &task);
        } else {
            auto_landing::delivery_run(&fx, &task, "done", JobRunState::Held, None);
        }
        report_owed(&fx, &task, Some("required_checks"));
        if auto_land {
            let landed = task::land_completion_authorized_tasks(&fx.runtime).unwrap();
            assert_eq!(landed.len(), 1);
        } else {
            let landed = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
                .expect("lands and settles");
            assert_eq!(landed.status, TaskStatus::Done);
        }
        let met = met_entries(&fx, &task);
        assert_eq!(met.len(), 1);
        assert_eq!(met[0].by, "system");
        assert_eq!(fx.settled_entry(&task).by, expected_transition_actor);
    }
}

fn an_unverified_merge_records_no_criterion_beside_a_manual_one() {
    // Never merged.
    let fx = Fixture::new();
    let task = fx.add_task("Unmerged", TaskStatus::Review, &[731]);
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    report_merge_and_manual(&fx, &task);
    fx.settle_err(&task, "nothing merged");
    assert!(fx.settle_all().is_empty());
    assert!(met_entries(&fx, &task).is_empty(), "unmerged");

    // Merged, but by an author that never delivered this task.
    let fx = Fixture::new();
    let task = fx.add_task("Unrelated", TaskStatus::Review, &[732]);
    fx.merge(732, &task, "someone-else", &fx.base.clone());
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    report_merge_and_manual(&fx, &task);
    fx.settle_err(&task, "unverified author");
    assert!(fx.settle_all().is_empty());
    assert!(met_entries(&fx, &task).is_empty(), "unverified");
}

/// A task with two qualifying recorded delivery PRs on different heads:
/// `LAND_PR` is still open at `LAND_HEAD` with green required checks, while
/// `HIGHER_PR` is already merged at `OTHER_HEAD` / `OTHER_MERGE_COMMIT` with
/// unobserved checks.
fn two_pr_fixture() -> (Fixture, FakeForge, String) {
    let fx = Fixture::new();
    let task = fx.add_task(
        "Two recorded delivery PRs",
        TaskStatus::Review,
        &[LAND_PR, HIGHER_PR],
    );
    let base = fx.base.clone();
    fx.forge
        .script_land(&task, &base, &[], MergeabilityAnswer::Mergeable);
    let mut higher = FakeForge::merged(
        HIGHER_PR,
        format!("orbit/{task}-99999999"),
        format!("Delivers {task}.\n\nOrbit run jrun-2"),
        BOT,
        &base,
    );
    higher.head_sha = OTHER_HEAD.into();
    higher.merge_commit = OTHER_MERGE_COMMIT.into();
    fx.forge.0.lock().unwrap().recent.push(higher);
    let forge = fx.forge.clone();
    (fx, forge, task)
}

fn land_binds_settlement_and_check_evidence_to_the_merged_pr_head() {
    for auto_land in [false, true] {
        let case = if auto_land {
            "auto landing"
        } else {
            "workflow land"
        };
        let (fx, forge, task) = two_pr_fixture();
        if auto_land {
            auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
            auto_landing::observe_passed(&fx, &task);
        } else {
            auto_landing::delivery_run(&fx, &task, "done", JobRunState::Held, None);
        }
        fx.report_unmet_criteria(
            &task,
            &json!({"run_id": "jrun-impl", "criteria": [
                {
                    "criterion": 1,
                    "status": "partial",
                    "reason": "after merge",
                    "owed_to": "merged",
                },
                {
                    "criterion": 3,
                    "status": "partial",
                    "reason": "CI required",
                    "owed_to": "required_checks",
                },
            ]})
            .to_string(),
        );

        if auto_land {
            let landed = task::land_completion_authorized_tasks(&fx.runtime).unwrap();
            assert_eq!(landed.len(), 1, "{case}: {landed:?}");
            assert_eq!(landed[0].pull_request, LAND_PR, "{case}");
            assert_eq!(landed[0].merge_commit, MERGE_COMMIT, "{case}");
        } else {
            let landed = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
                .expect("workflow land settles the PR it merged");
            assert_eq!(landed.status, TaskStatus::Done, "{case}: {landed:?}");
            assert!(landed.settlement_pending.is_none(), "{case}: {landed:?}");
            assert_eq!(landed.pull_request, LAND_PR, "{case}");
            assert_eq!(landed.merge_commit, MERGE_COMMIT, "{case}");
        }

        assert_eq!(
            forge.merges(),
            vec![(LAND_PR, LAND_HEAD.to_string())],
            "{case}: only the open PR merges"
        );
        fx.assert_done(&task, case);

        let entry = fx.settled_entry(&task);
        assert_eq!(
            entry.decision,
            Some(TaskDecision::ExternalMergeSettled(
                ExternalMergeSettlementEvidence {
                    pr_number: LAND_PR,
                    base_branch: fx.base.clone(),
                    merge_commit: MERGE_COMMIT.into(),
                }
            )),
            "{case}: settlement decision names the merged PR and commit"
        );
        let note = entry.note.unwrap_or_default();
        assert!(
            note.contains(&format!("#{LAND_PR}"))
                && note.contains(MERGE_COMMIT)
                && !note.contains(&format!("#{HIGHER_PR}"))
                && !note.contains(OTHER_MERGE_COMMIT),
            "{case}: settlement note disagrees with merged PR: {note}"
        );

        let met = met_entries(&fx, &task);
        assert_eq!(met.len(), 1, "{case}: {met:?}");
        let record: Value = serde_json::from_str(met[0].note.as_deref().unwrap()).unwrap();
        let criteria = record["criteria"].as_array().unwrap();
        assert_eq!(criteria.len(), 2, "{case}: {record}");

        let merged_detail = criteria[0]["evidence"].as_str().unwrap();
        assert_eq!(criteria[0]["owed_to"], "merged", "{case}");
        assert!(
            merged_detail.contains(&format!("#{LAND_PR}"))
                && merged_detail.contains(LAND_HEAD)
                && merged_detail.contains(MERGE_COMMIT)
                && !merged_detail.contains(&format!("#{HIGHER_PR}"))
                && !merged_detail.contains(OTHER_HEAD)
                && !merged_detail.contains(OTHER_MERGE_COMMIT),
            "{case}: merged evidence disagrees: {merged_detail}"
        );

        let checks_detail = criteria[1]["evidence"].as_str().unwrap();
        assert_eq!(criteria[1]["owed_to"], "required_checks", "{case}");
        assert!(
            checks_detail.contains(&format!("#{LAND_PR}"))
                && checks_detail.contains(LAND_HEAD)
                && checks_detail.contains("Test")
                && !checks_detail.contains(&format!("#{HIGHER_PR}"))
                && !checks_detail.contains(OTHER_HEAD),
            "{case}: check evidence disagrees: {checks_detail}"
        );
    }
}

fn land_holds_when_merged_pr_identity_disagrees_with_checked_head() {
    for mismatch in ["head", "merge_commit"] {
        let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
        auto_landing::delivery_run(&fx, &task, "done", JobRunState::Held, None);
        report_owed(&fx, &task, Some("required_checks"));
        let mut altered = FakeForge::merged(
            LAND_PR,
            format!("orbit/{task}-47642870"),
            format!("Delivers {task}.\n\nOrbit run jrun-1"),
            BOT,
            &fx.base.clone(),
        );
        if mismatch == "head" {
            altered.head_sha = OTHER_HEAD.into();
        } else {
            altered.merge_commit = OTHER_MERGE_COMMIT.into();
        }
        fx.forge.0.lock().unwrap().older.insert(LAND_PR, altered);

        let landed = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
            .expect("the forge merge itself succeeded");
        assert_eq!(landed.status, TaskStatus::Review, "{mismatch}: {landed:?}");
        assert!(
            landed.settlement_pending.is_some(),
            "{mismatch}: settlement holds when merged identity disagrees"
        );
        assert_eq!(forge.merges(), vec![(LAND_PR, LAND_HEAD.to_string())]);
        fx.assert_status(&task, TaskStatus::Review, mismatch);
        fx.assert_no_settled(&task, mismatch);
        assert!(
            met_entries(&fx, &task).is_empty(),
            "{mismatch}: check evidence from another {mismatch} must not discharge the criterion"
        );
        // A retry reads the same disagreeing merge: the recorded evidence
        // binds to the merge Orbit made, so it still holds.
        let error = fx.settle_err(&task, "the recorded evidence names another merge");
        assert!(error.contains("criterion 3 partial"), "{mismatch}: {error}");
        fx.assert_status(&task, TaskStatus::Review, mismatch);
        assert!(met_entries(&fx, &task).is_empty(), "{mismatch}: retry");
        assert_eq!(forge.merges().len(), 1, "{mismatch}: no second merge");
    }
}

fn a_retry_settles_a_native_merge_whose_first_settlement_read_failed() {
    for (auto_land, sweep_retry) in [(false, false), (false, true), (true, true)] {
        let case = format!("auto landing {auto_land}, sweep retry {sweep_retry}");
        let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
        if auto_land {
            auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
            auto_landing::observe_passed(&fx, &task);
        } else {
            auto_landing::delivery_run(&fx, &task, "done", JobRunState::Held, None);
        }
        report_owed(&fx, &task, Some("required_checks"));
        // The forge merges, then its first read of the merged pull request fails.
        forge.fail_merged_reads(1);
        if auto_land {
            let landed = task::land_completion_authorized_tasks(&fx.runtime).unwrap();
            assert_eq!(landed.len(), 1, "{case}: {landed:?}");
        } else {
            let landed = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
                .expect("the forge merge itself succeeded");
            assert_eq!(landed.status, TaskStatus::Review, "{case}: {landed:?}");
            assert!(landed.settlement_pending.is_some(), "{case}: {landed:?}");
        }
        assert_eq!(
            forge.merges(),
            vec![(LAND_PR, LAND_HEAD.to_string())],
            "{case}"
        );
        fx.assert_status(&task, TaskStatus::Review, &case);
        assert!(met_entries(&fx, &task).is_empty(), "{case}");

        // The forge recovered: the retry reads the same merge and settles it
        // with the required checks the landing observed on its head.
        if sweep_retry {
            let settled = fx.settle_all();
            assert_eq!(settled.len(), 1, "{case}: {settled:?}");
            assert_eq!(settled[0].merge_commit, MERGE_COMMIT, "{case}");
        } else {
            let landed = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
                .expect("the retry settles the merge");
            assert_eq!(landed.status, TaskStatus::Done, "{case}: {landed:?}");
            assert_eq!(landed.merge_commit, MERGE_COMMIT, "{case}");
        }
        fx.assert_done(&task, &case);
        assert_met(
            &fx,
            &task,
            "required_checks",
            &[
                &format!("#{LAND_PR}"),
                &format!("passed on head {LAND_HEAD}"),
                "Test",
            ],
            &case,
        );
        // Further retries neither merge again nor record the evidence twice.
        assert!(fx.settle_all().is_empty(), "{case}");
        land_err(&fx, &task, &case);
        assert_eq!(forge.merges().len(), 1, "{case}: one merge");
        assert_eq!(met_entries(&fx, &task).len(), 1, "{case}: recorded once");
    }
}

fn inconclusive_required_checks_do_not_prove_a_native_merge() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Held, None);
    fx.report_unmet_criteria(
        &task,
        &json!({"run_id": "jrun-impl", "criteria": [
            {"criterion": 1, "status": "partial", "reason": "owed", "owed_to": "merged"},
            {"criterion": 2, "status": "partial", "reason": "owed",
             "owed_to": "required_checks"},
        ]})
        .to_string(),
    );
    // [ORB-39484] A skipped or neutral required check is inconclusive, so
    // native landing refuses before merging rather than merging without proof.
    forge
        .0
        .lock()
        .unwrap()
        .inconclusive_checks
        .push("Test".into());
    let error = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
        .expect_err("inconclusive required checks must refuse native landing")
        .to_string();
    assert!(error.contains("task_landing_refused"), "{error}");
    assert!(error.contains("inconclusive"), "{error}");
    assert!(met_entries(&fx, &task).is_empty());
    fx.assert_status(&task, TaskStatus::Review, "checks remain inconclusive");
    assert!(forge.merges().is_empty(), "no merge was sent");
}
