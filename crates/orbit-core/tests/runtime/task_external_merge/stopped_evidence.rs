//! Exact-head settlement of handoffs whose owner landing stopped.

use orbit_core::app::review::{ExpectedCandidate, revoke_handoff_as_operator};
use orbit_core::runtime::task_pr_forge::{MergedPullRequest, PullRequestBlockers};
use orbit_types::task::{
    DECISION_REQUESTED_EVENT, DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest,
    TaskEventRowV2,
};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField, ObservedEvidence,
    PostHandoffEvidence, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UNMET_CRITERIA_REPORTED_EVENT,
};
use std::io::Write;

use super::close_refusal::{LANDS_ON_BASE, merge_outside_at, owed_measurement};
use super::*;

const GUARDED: &str = "[[completion.hold]]\nname = \"guarded\"\npaths = [\"delivery.txt\"]\n";

const TEST: &str = "orbit-core::runtime boundary::first";

crate::scenario_table!(
    stopped_evidence,
    a_security_held_follower_settles_by_tick_and_fences_late_results,
    an_active_landing_resolves_only_the_accepted_merge,
    each_owed_kind_settles_a_stopped_handoff_once_observed,
    a_stopped_handoff_follows_up_on_missing_check_evidence,
    a_stopped_handoff_without_a_shortfall_reads_no_checks,
    a_verified_handoff_records_a_completion_hold_when_it_closes,
    a_merge_with_an_unreadable_diff_still_records_the_hold,
    a_retried_settlement_reuses_its_existing_follow_up,
    an_open_decision_keeps_a_handoff_that_owes_nothing,
    revoked_authority_cannot_submit_evidence_through_the_store,
    a_verified_merge_closes_under_the_claims_own_review_contract
);

crate::scenario_table!(
    stopped_approval,
    an_approved_stopped_handoff_settles_with_its_shortfall,
    an_unreadable_report_gets_a_follow_up_after_a_verified_merge,
    a_fence_still_holds_an_approved_shortfall,
    a_verified_merge_settles_even_after_approval_is_withdrawn,
    a_merge_is_retried_after_concurrent_withdrawal,
    a_report_that_changes_before_the_write_is_weighed_in_it
);

fn owing(kind: &str) -> Value {
    let mut entry = json!({"criterion": 1, "status": "partial", "reason": "runs after handoff",
        "owed_to": kind});
    if kind == "bubblewrap_tests" {
        entry["bubblewrap_tests"] = json!([TEST]);
    }
    entry
}

/// A stopped handoff reporting `criteria`, whose pull request then merged
/// outside Orbit with green checks and `TEST` covered on its head.
fn merged(authority: Authority, config: &str, criteria: Value) -> (Fixture, Handoff) {
    merged_at(authority, config, criteria, false)
}

fn merged_at(
    authority: Authority,
    config: &str,
    criteria: Value,
    extra_commit: bool,
) -> (Fixture, Handoff) {
    let fx = Fixture::with_config(&format!("{LANDS_ON_BASE}{config}"));
    *fx.handoff_unmet_criteria.borrow_mut() = Some(serde_json::from_value(criteria).unwrap());
    let handoff = fx.handed_off(LAND_PR, authority);
    merge_outside_at(&fx, &handoff, authority, LAND_PR, extra_commit);
    let merge = fx.forge.0.lock().unwrap().recent[0].clone();
    fx.forge.0.lock().unwrap().coverage = Some((merge.head_sha, vec![TEST.into()]));
    checks(&fx, |_| {});
    (fx, handoff)
}

/// Answer the merged head's required checks as green, then `change`d.
fn checks(fx: &Fixture, change: impl FnOnce(&mut PullRequestBlockers)) {
    let mut state = fx.forge.0.lock().unwrap();
    let merge = state.recent[0].clone();
    let mut answer = FakeForge::blockers(merge.pull, false);
    answer.head_sha = merge.head_sha;
    if let Some(base) = &mut answer.merge_base {
        base.base_branch = merge.base_branch;
    }
    change(&mut answer);
    state.merged_checks.insert(LAND_PR, answer);
}

fn check_reads(fx: &Fixture) -> u32 {
    fx.forge.0.lock().unwrap().merged_check_reads
}

fn met(fx: &Fixture, task: &str) -> Vec<Value> {
    task::get_task_history(fx.runtime.stored(), task)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == UNMET_CRITERIA_MET_BY_PIPELINE_EVENT)
        .map(|entry| serde_json::from_str(entry.note.as_deref().unwrap()).unwrap())
        .collect()
}

fn assert_landed(fx: &Fixture, handoff: &Handoff, case: &str) {
    fx.assert_done(&handoff.task, case);
    fx.assert_phase(&handoff.claim_id, Landed, case);
}

/// Neither the sweep nor the operator settles it; the operator's refusal says
/// why, and nothing is recorded met.
fn assert_held(fx: &Fixture, handoff: &Handoff, why: &[&str], case: &str) {
    assert!(fx.settle_all().is_empty(), "{case}: sweep");
    has_all(&fx.settle_err(&handoff.task, case), why, case);
    review_handed_off(fx, handoff, case);
    assert!(met(fx, &handoff.task).is_empty(), "{case}: met");
}

pub(super) fn events_log(root: &std::path::Path, task: &str) -> std::path::PathBuf {
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let log = dir.join("events.jsonl");
        if dir.ends_with(task) && log.is_file() {
            return log;
        }
        dirs.extend(
            std::fs::read_dir(dir)
                .unwrap()
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir()),
        );
    }
    panic!("no event log for {task}");
}

/// Append `entry` to the task's event log. A handed-off claim refuses an
/// unscoped task write, so this stands in for another writer.
fn append_raw(log: &std::path::Path, entry: TaskHistoryEntry) {
    let row = TaskEventRowV2 {
        actor: None,
        schema_version: 1,
        event_id: format!("fixture-{}", entry.at.timestamp_nanos_opt().unwrap()),
        at: entry.at,
        by: entry.by,
        event_type: entry.event,
        note: entry.note,
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: entry.decision,
        surface: None,
        caller: None,
    };
    let mut file = std::fs::OpenOptions::new().append(true).open(log).unwrap();
    writeln!(file, "{}", serde_json::to_string(&row).unwrap()).unwrap();
}

pub(super) fn append_event(fx: &Fixture, task: &str, entry: TaskHistoryEntry) {
    append_raw(&events_log(fx._root.path(), task), entry);
}

fn settle_through_store(
    fx: &Fixture,
    handoff: &Handoff,
    key: &str,
    observed: Vec<ObservedEvidence>,
) -> Result<ClaimMutationResult, OrbitError> {
    let accepted = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id).unwrap();
    let merge = fx.forge.0.lock().unwrap().recent[0].clone();
    let operator = ClaimInvocation::trusted_operator(
        handoff.task.clone(),
        handoff.claim_id.clone(),
        "operator".into(),
    )
    .with_handoff_observation(obs(
        &accepted.handoff.candidate,
        vec![],
        Some(COMPLETION_POLICY),
    ));
    mutate(
        fx,
        &operator,
        key,
        ClaimMutation::SettleExternalMerge {
            handoff_id: handoff.handoff_id.clone(),
            pull_request: LAND_PR,
            base_branch: LANDING.into(),
            merge_commit: merge.merge_commit,
            note: "settled by hand".into(),
            verified_candidate_head: Some(merge.head_sha),
            observed,
        },
    )
}

fn a_security_held_follower_settles_by_tick_and_fences_late_results() {
    use orbit_store::contract::{ClaimEvidence, ClaimRun};

    let config = format!(
        "{LANDS_ON_BASE}[[completion.hold]]\nname = \"security-tag\"\ntags = [\"security-review\"]\n"
    );
    let fx = Fixture::with_config(&config);
    *fx.tags_before_claim.borrow_mut() = vec!["security-review".into()];
    *fx.handoff_unmet_criteria.borrow_mut() = Some(
        serde_json::from_value(
            json!([{"criterion": 1, "status": "unmet", "reason": "follow-up needed"}]),
        )
        .unwrap(),
    );
    let handoff = fx.handed_off(LAND_PR, Authority::Stopped);
    merge_outside_at(&fx, &handoff, Authority::Stopped, LAND_PR, false);
    let report = tick(&fx, false, false);
    assert_eq!(report.external_merge_settlements.len(), 1);
    assert_landed(
        &fx,
        &handoff,
        "the stopped security handoff closes from the tick",
    );

    let history = || task::get_task_history(fx.runtime.stored(), &handoff.task).unwrap();
    let first = history();
    let holds: Vec<Value> = first
        .iter()
        .filter(|entry| entry.event == "merged_past_hold")
        .map(|entry| serde_json::from_str(entry.note.as_deref().unwrap()).unwrap())
        .collect();
    let merge = &fx.forge.0.lock().unwrap().recent[0].clone();
    assert_eq!(holds.len(), 1);
    assert_eq!(holds[0]["pull_request"], LAND_PR);
    assert_eq!(holds[0]["head"], merge.head_sha);
    assert_eq!(holds[0]["merge_commit"], merge.merge_commit);
    assert!(holds[0]["hold"].as_str().unwrap().contains("security-tag"));
    let follow_up = first
        .iter()
        .find(|entry| entry.event == "merged_delivery_follow_up")
        .unwrap();
    let follow_up =
        task::get_task(fx.runtime.stored(), follow_up.note.as_deref().unwrap()).unwrap();
    assert_eq!(follow_up.acceptance_criteria.len(), 1);
    assert!(
        tick(&fx, false, false)
            .external_merge_settlements
            .is_empty()
    );
    assert_eq!(history(), first);

    let worker = ClaimInvocation::trusted_worker(
        handoff.task.clone(),
        handoff.claim_id.clone(),
        "hm_follower".into(),
        Some(ClaimRun {
            machine_id: "hm_follower".into(),
            run_id: format!("leaf-{LAND_PR}"),
        }),
    );
    assert!(
        mutate(
            &fx,
            &worker,
            "late-result",
            ClaimMutation::Fail(ClaimEvidence::default())
        )
        .is_err()
    );
    assert_landed(&fx, &handoff, "a late result cannot undo the close");
}

fn an_active_landing_resolves_only_the_accepted_merge() {
    use orbit_engine::{HandoffLandingStep, HandoffLandingUpdate, ReviewGate};

    let fx = Fixture::with_config(LANDS_ON_BASE);
    let handoff = fx.handed_off(LAND_PR, Authority::Dispatched);
    let accepted = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id).unwrap();
    let candidate = accepted.handoff.candidate;
    let host = EngineHost::new(&fx.runtime);
    let intent_id = "owner-merge".to_string();
    let record = |step, observed, evidence: Value| {
        host.record_handoff_landing(&HandoffLandingUpdate {
            handoff_id: handoff.handoff_id.clone(),
            step,
            observed,
            evidence: evidence.to_string(),
        })
    };
    record(
        HandoffLandingStep::PublishIntent {
            intent_id: intent_id.clone(),
        },
        Some(candidate.clone()),
        json!({"pull_request": LAND_PR}),
    )
    .unwrap();
    record_hold(&fx, &handoff);
    merge_outside_at(&fx, &handoff, Authority::Dispatched, LAND_PR, false);
    let exact = fx.forge.0.lock().unwrap().recent[0].clone();

    let resolve = |merge: &MergedPullRequest| {
        record(
            HandoffLandingStep::ResolveIntent {
                intent_id: intent_id.clone(),
                merged: true,
            },
            None,
            json!({"delivery": {"head_sha": merge.head_sha, "merge_commit": merge.merge_commit}}),
        )
    };
    fx.forge.0.lock().unwrap().recent[0].head_sha = candidate.base.commit.clone();
    let different = fx.forge.0.lock().unwrap().recent[0].clone();
    assert!(resolve(&different).is_err());
    let claims = task::inspect_task_execution_claims(fx.runtime.stored(), &handoff.task).unwrap();
    assert!(claims[0].unresolved_merge_intent.is_some());
    review_handed_off(
        &fx,
        &handoff,
        "the intent and claim survive a different merge",
    );

    let mut wrong_repository = exact.clone();
    wrong_repository.url = format!("https://github.com/other/repo/pull/{LAND_PR}");
    fx.forge.0.lock().unwrap().recent[0] = wrong_repository.clone();
    assert!(resolve(&wrong_repository).is_err());
    let claims = task::inspect_task_execution_claims(fx.runtime.stored(), &handoff.task).unwrap();
    assert!(claims[0].unresolved_merge_intent.is_some());

    fx.forge.0.lock().unwrap().recent[0] = exact.clone();
    resolve(&exact).unwrap();
    let operator = ClaimInvocation::trusted_operator(
        handoff.task.clone(),
        handoff.claim_id.clone(),
        "operator".into(),
    )
    .with_handoff_observation(obs(&candidate, vec![], Some(COMPLETION_POLICY)))
    .with_verified_merge_close(orbit_store::contract::VerifiedMergeClose {
        evidence: orbit_types::workflow::handoff::ExternalMergeSettlementEvidence {
            pr_number: LAND_PR,
            base_branch: LANDING.into(),
            merge_commit: "unverified".into(),
        },
        history: Vec::new(),
    });
    let error = mutate(
        &fx,
        &operator,
        "incomplete-merge-proof",
        ClaimMutation::CompleteLanding {
            handoff_id: handoff.handoff_id.clone(),
            evidence: "reported completion".into(),
        },
    )
    .unwrap_err();
    assert!(error.to_string().contains("verified merge"), "{error}");
    review_handed_off(
        &fx,
        &handoff,
        "invalid merge evidence leaves the claim open",
    );
    record(
        HandoffLandingStep::Complete,
        Some(candidate),
        json!({"delivery": {"head_sha": exact.head_sha, "merge_commit": exact.merge_commit}}),
    )
    .unwrap();
    assert_landed(&fx, &handoff, "active owner completion");
    let history = task::get_task_history(fx.runtime.stored(), &handoff.task).unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|entry| entry.event == "merged_past_hold")
            .count(),
        1
    );
}

fn each_owed_kind_settles_a_stopped_handoff_once_observed() {
    for (kind, reads) in [
        ("merged", 0),
        ("required_checks", 1),
        ("bubblewrap_tests", 1),
    ] {
        for sweep in [false, true] {
            let case = format!("{kind}, sweep {sweep}");
            let (fx, handoff) = merged(Authority::Stopped, "", json!([owing(kind)]));
            if sweep {
                assert_eq!(fx.settle_all().len(), 1, "{case}");
            } else {
                fx.settle_one(&handoff.task);
            }
            assert_landed(&fx, &handoff, &case);
            assert_eq!(check_reads(&fx), reads, "{case}: check reads");
            let met = met(&fx, &handoff.task);
            assert_eq!(met.len(), 1, "{case}: {met:?}");
            assert_eq!(met[0]["criteria"][0]["owed_to"], kind, "{case}");
        }
    }
}

fn a_stopped_handoff_follows_up_on_missing_check_evidence() {
    type Change = fn(&mut PullRequestBlockers);
    let cases: [(&str, Change, &str); 4] = [
        (
            "missing",
            |checks| checks.unreported_required_checks = vec!["Lint".into()],
            "missing: [Lint]",
        ),
        (
            "skipped",
            |checks| checks.inconclusive_required_checks = vec!["Lint".into()],
            "inconclusive: [Lint]",
        ),
        (
            "failed",
            |checks| checks.failed_required_checks = vec!["Lint".into()],
            "failed: [Lint]",
        ),
        (
            "none reported",
            |checks| {
                checks.requires_status_checks = Some(false);
                checks.passed_required_checks.clear();
            },
            "no passing required check",
        ),
    ];
    for (case, change, _) in cases {
        let (fx, handoff) = merged(Authority::Stopped, "", json!([owing("required_checks")]));
        checks(&fx, change);
        fx.settle_one(&handoff.task);
        assert_landed(&fx, &handoff, case);
        assert!(met(&fx, &handoff.task).is_empty(), "{case}");
        assert_follow_up(&fx, &handoff);
    }

    let (fx, handoff) = merged(Authority::Stopped, "", json!([owing("bubblewrap_tests")]));
    fx.forge.0.lock().unwrap().coverage = None;
    fx.settle_one(&handoff.task);
    assert_landed(&fx, &handoff, "uncovered test");
    assert_follow_up(&fx, &handoff);

    let mut second = owing("merged");
    second["criterion"] = json!(2);
    second.as_object_mut().unwrap().remove("owed_to");
    let (fx, handoff) = merged(
        Authority::Stopped,
        "",
        json!([owing("required_checks"), second]),
    );
    fx.settle_one(&handoff.task);
    assert_landed(&fx, &handoff, "manual sibling criterion");
    assert_eq!(check_reads(&fx), 1);
    assert_eq!(met(&fx, &handoff.task).len(), 1);
    assert_follow_up(&fx, &handoff);
}

fn assert_follow_up(fx: &Fixture, handoff: &Handoff) {
    let history = task::get_task_history(fx.runtime.stored(), &handoff.task).unwrap();
    let followups: Vec<_> = history
        .iter()
        .filter(|entry| entry.event == "merged_delivery_follow_up")
        .collect();
    assert_eq!(followups.len(), 1, "{history:?}");
    assert!(task::get_task(fx.runtime.stored(), followups[0].note.as_deref().unwrap()).is_ok());
}

fn a_stopped_handoff_without_a_shortfall_reads_no_checks() {
    let rule = "[[completion.hold]]\npaths = [\"delivery.txt\"]\n";
    let (fx, handoff) = merged(Authority::Stopped, rule, json!([]));
    checks(&fx, |checks| {
        checks.failed_required_checks = vec!["Lint".into()];
    });
    fx.settle_one(&handoff.task);
    assert_landed(&fx, &handoff, "no shortfall");
    assert_eq!(check_reads(&fx), 0);
    assert!(met(&fx, &handoff.task).is_empty());
}

/// Record on `handoff`'s task the hold the owner's landing records.
fn record_hold(fx: &Fixture, handoff: &Handoff) {
    let hold = CompletionHold {
        rule: "release-freeze".into(),
        field: CompletionHoldField::Paths,
        pattern: "delivery.txt".into(),
        matched: "delivery.txt".into(),
        matched_task_id: None,
        run_id: "jrun-held".into(),
    };
    append_event(
        fx,
        &handoff.task,
        TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
            .with_decision(Some(TaskDecision::CompletionHeld(hold))),
    );
}

fn a_verified_handoff_records_a_completion_hold_when_it_closes() {
    for authority in [Authority::Stopped, Authority::Revoked] {
        for (config, rule) in [("", "release-freeze"), (GUARDED, "guarded")] {
            let (fx, handoff) = merged(authority, config, json!([]));
            if config.is_empty() {
                record_hold(&fx, &handoff);
            }
            assert_eq!(fx.settle_all().len(), 1);
            fx.assert_done(&handoff.task, rule);
            let history = task::get_task_history(fx.runtime.stored(), &handoff.task).unwrap();
            assert!(
                history.iter().any(|entry| entry.event == "merged_past_hold"
                    && entry
                        .note
                        .as_deref()
                        .is_some_and(|note| note.contains(rule))),
                "{history:?}"
            );
        }
    }
}

fn a_merge_with_an_unreadable_diff_still_records_the_hold() {
    const RULE: &str =
        "[[completion.hold]]\nname = \"security-tag\"\ntags = [\"security-review\"]\n";
    for tagged in [false, true] {
        let extra_rule = if tagged { RULE } else { "" };
        let fx = Fixture::with_config(&format!("{LANDS_ON_BASE}{GUARDED}{extra_rule}"));
        *fx.tags_before_claim.borrow_mut() = vec!["security-review".into()];
        let handoff = fx.handed_off(LAND_PR, Authority::Stopped);
        merge_outside_at(&fx, &handoff, Authority::Stopped, LAND_PR, false);
        let head = fx.forge.0.lock().unwrap().recent[0].head_sha.clone();
        update_ref(
            &fx._root.path().join("remote.git"),
            &format!("refs/heads/{LANDING}"),
            &head,
        );
        fx.forge.0.lock().unwrap().recent[0].merge_commit = head;
        fx.settle_one(&handoff.task);
        let history = task::get_task_history(fx.runtime.stored(), &handoff.task).unwrap();
        let notes: Vec<_> = history
            .iter()
            .filter(|entry| entry.event == "merged_past_hold")
            .collect();
        assert_eq!(notes.len(), 1);
        let hold: Value = serde_json::from_str(notes[0].note.as_deref().unwrap()).unwrap();
        let hold = hold["hold"].as_str().unwrap();
        let expected = if tagged { "security-tag" } else { "unreadable" };
        assert!(hold.contains(expected), "{hold}");
    }
}

fn a_retried_settlement_reuses_its_existing_follow_up() {
    let (fx, handoff) = merged(Authority::Stopped, "", json!([owing("required_checks")]));
    let merge = fx.forge.0.lock().unwrap().recent[0].clone();
    let key = format!("merge-close:{}:{}", handoff.task, merge.merge_commit);
    let (existing, _) = task::add_task_with_options(
        &fx.runtime,
        task::TaskAddParams {
            title: "A follow-up filed before checks turned green".into(),
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
        task::TaskAddOptions {
            action_key: Some(&key),
            ..Default::default()
        },
    )
    .unwrap();
    fx.settle_one(&handoff.task);
    assert_landed(&fx, &handoff, "retry reused the existing follow-up");
    let notes = task::get_task_history(fx.runtime.stored(), &handoff.task).unwrap();
    let linked: Vec<_> = notes
        .iter()
        .filter(|entry| entry.event == "merged_delivery_follow_up")
        .collect();
    assert_eq!(linked.len(), 1);
    assert_eq!(linked[0].note.as_deref(), Some(existing.id.as_str()));
    assert_eq!(existing.status, TaskStatus::Proposed);
}

fn an_open_decision_keeps_a_handoff_that_owes_nothing() {
    for authority in [
        Authority::Stopped,
        Authority::ApprovedStopped,
        Authority::Revoked,
    ] {
        let case = format!("{authority:?}");
        let (fx, handoff) = merged(authority, "", json!([]));
        ask_decision(&fx, &handoff);
        let why = ["an operator decision is still open"];
        assert_held(&fx, &handoff, &why, &case);
    }
}

/// Leave an operator decision open on `handoff`'s task.
fn ask_decision(fx: &Fixture, handoff: &Handoff) {
    let bound = task::get_task(fx.runtime.stored(), &handoff.task).unwrap();
    let request = DecisionRequest::new(
        handoff.task.clone(),
        DecisionGate::AgentRequest,
        vec![
            DecisionAnswer::plain("accept", "Accept", "Proceed"),
            DecisionAnswer::plain("hold", "Hold", "Keep held"),
        ],
        DecisionBinding::for_task(&bound, None),
        "agent_request".into(),
        Utc::now(),
    );
    append_event(
        fx,
        &handoff.task,
        TaskHistoryEntry::new(Utc::now(), "system", DECISION_REQUESTED_EVENT)
            .with_note(Some(serde_json::to_string(&request).unwrap())),
    );
}

fn revoked_authority_cannot_submit_evidence_through_the_store() {
    let (fx, handoff) = merged(Authority::Revoked, "", json!([]));
    let evidence = vec![ObservedEvidence::new(PostHandoffEvidence::Merged, "merged")];
    let error = settle_through_store(&fx, &handoff, "observed", evidence)
        .expect_err("revoked authority takes no evidence")
        .to_string();
    assert!(
        error.contains("observes no post-handoff evidence"),
        "{error}"
    );
    review_handed_off(&fx, &handoff, "refused list");
    settle_through_store(&fx, &handoff, "empty", vec![]).expect("an empty list settles");
    fx.assert_phase(&handoff.claim_id, PhaseRevoked, "empty list");
}

/// The follower's run is unknown here, so only the claim's captured contract
/// says that a review was required.
fn a_verified_merge_closes_under_the_claims_own_review_contract() {
    for authority in [Authority::Stopped, Authority::ApprovedStopped] {
        let case = format!("{authority:?}");
        let (fx, handoff) = merged(authority, "", json!([owing("required_checks")]));
        let changed = rusqlite::Connection::open(fx.runtime.base().global_root().join("orbit.db"))
            .unwrap()
            .execute(
                r#"UPDATE task_coordination_rows
                   SET payload_json = replace(payload_json, '"before_pr":false',
                       '"before_pr":false,"before_landing":true,"review":{"contract_version":1,
                         "budget":{"minutes":60},"required_validation_commands":[]}')
                   WHERE payload_json LIKE '%"before_pr":false%'"#,
                [],
            )
            .unwrap();
        assert!(changed > 0, "{case}: the claim's contract is stored");
        fx.settle_one(&handoff.task);
        assert_landed(&fx, &handoff, &case);
    }
}

fn an_approved_stopped_handoff_settles_with_its_shortfall() {
    let unmet = json!([{"criterion": 1, "status": "unmet", "reason": "not delivered"}]);
    let (fx, handoff) = merged(Authority::ApprovedStopped, "", unmet);
    record_hold(&fx, &handoff);
    fx.settle_one(&handoff.task);
    assert_landed(&fx, &handoff, "approved shortfall");
    let history = task::get_task_history(fx.runtime.stored(), &handoff.task).unwrap();
    assert!(
        history
            .iter()
            .all(|entry| entry.event != "merged_past_hold")
    );
    assert_eq!(check_reads(&fx), 0, "the approval needs no evidence");
    assert!(
        met(&fx, &handoff.task).is_empty(),
        "an accepted shortfall is not recorded met"
    );
}

fn an_unreadable_report_gets_a_follow_up_after_a_verified_merge() {
    let unmet = json!([{"criterion": 1, "status": "unmet", "reason": "not delivered"}]);
    let (fx, handoff) = merged(Authority::ApprovedStopped, "", unmet);
    append_event(
        &fx,
        &handoff.task,
        TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_REPORTED_EVENT)
            .with_note(Some("not json".into())),
    );
    let error = settle_through_store(&fx, &handoff, "unreadable", Vec::new())
        .expect_err("an unreadable report was accepted")
        .to_string();
    assert!(error.contains("unreadable"), "{error}");
    review_handed_off(&fx, &handoff, "unreadable store request");
    fx.settle_one(&handoff.task);
    assert_landed(&fx, &handoff, "verified merge with unreadable criteria");
    assert_follow_up(&fx, &handoff);
}

fn a_fence_still_holds_an_approved_shortfall() {
    let shortfall = || json!([{"criterion": 1, "status": "partial", "reason": "docs missing"}]);
    let approved = Authority::ApprovedStopped;

    let (fx, handoff) = merged_at(approved, "", shortfall(), true);
    let why = ["does not verify the accepted handoff"];
    assert_held(&fx, &handoff, &why, "merged code differs");
    assert!(fx.settle_all().is_empty());
    let refusals = super::manual_link::refusals(&fx, &handoff.task);
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert_eq!(refusals[0]["code"], "unverified_merged_head");

    let (fx, handoff) = merged(approved, "", shortfall());
    let bound = task::get_task(fx.runtime.stored(), &handoff.task).unwrap();
    let request = DecisionRequest::new(
        handoff.task.clone(),
        DecisionGate::AgentRequest,
        vec![
            DecisionAnswer::plain("accept", "Accept", "Proceed"),
            DecisionAnswer::plain("hold", "Hold", "Keep held"),
        ],
        DecisionBinding::for_task(&bound, None),
        "agent_request".into(),
        Utc::now(),
    );
    append_event(
        &fx,
        &handoff.task,
        TaskHistoryEntry::new(Utc::now(), "system", DECISION_REQUESTED_EVENT)
            .with_note(Some(serde_json::to_string(&request).unwrap())),
    );
    let why = ["an operator decision is still open"];
    assert_held(&fx, &handoff, &why, "open decision");
    assert!(fx.settle_all().is_empty());
    let refusals = super::manual_link::refusals(&fx, &handoff.task);
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert_eq!(refusals[0]["code"], "open_operator_decision");

    let fx = Fixture::with_config(LANDS_ON_BASE);
    *fx.handoff_unmet_criteria.borrow_mut() = Some(serde_json::from_value(shortfall()).unwrap());
    *fx.handoff_owed_criteria.borrow_mut() = vec![owed_measurement()];
    let handoff = fx.handed_off(LAND_PR, approved);
    merge_outside_at(&fx, &handoff, approved, LAND_PR, false);
    fx.settle_one(&handoff.task);
    assert_landed(&fx, &handoff, "post-deploy proof moves to follow-up");
    assert_follow_up(&fx, &handoff);
}

fn a_verified_merge_settles_even_after_approval_is_withdrawn() {
    let shortfall = json!([owing("merged")]);
    let (fx, handoff) = merged(Authority::ApprovedStopped, "", shortfall);
    let candidate = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id)
        .unwrap()
        .handoff
        .candidate;
    revoke_handoff_as_operator(
        fx.runtime.host(),
        &handoff.handoff_id,
        &ExpectedCandidate {
            candidate_commit: candidate.candidate.commit,
            base_commit: candidate.base.commit,
        },
        "operator",
        "the approval is withdrawn",
        "operator-revoke",
        "revoke",
    )
    .unwrap();
    fx.settle_one(&handoff.task);
    fx.assert_done(&handoff.task, "verified merge after withdrawal");
    fx.assert_phase(
        &handoff.claim_id,
        PhaseRevoked,
        "withdrawn authority remains revoked",
    );
    assert_eq!(met(&fx, &handoff.task).len(), 1);
}

/// The read found every criterion provable; the report in the write is not.
fn a_report_that_changes_before_the_write_is_weighed_in_it() {
    let report = |criteria: Value| {
        TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_REPORTED_EVENT).with_note(Some(
            json!({"run_id": "jrun-later", "criteria": criteria}).to_string(),
        ))
    };
    let (fx, handoff) = merged(Authority::Stopped, "", json!([owing("required_checks")]));
    let log = events_log(fx._root.path(), &handoff.task);
    let later = report(json!([
        {"criterion": 2, "status": "unmet", "reason": "found missing"}
    ]));
    fx.forge.0.lock().unwrap().during_checks_read = Some(Box::new(move || append_raw(&log, later)));
    fx.settle_one(&handoff.task);
    assert_landed(&fx, &handoff, "changed report");
    assert_follow_up(&fx, &handoff);
    assert!(met(&fx, &handoff.task).is_empty());
    let (fx, handoff) = merged(Authority::Stopped, "", json!([owing("required_checks")]));

    // The store alone decides: evidence for the old report meets nothing new,
    // and evidence for the new one settles.
    append_event(&fx, &handoff.task, report(json!([owing("merged")])));
    let seen = |kind| vec![ObservedEvidence::new(kind, "seen")];
    let checks_only = seen(PostHandoffEvidence::RequiredChecks);
    let error = settle_through_store(&fx, &handoff, "stale", checks_only)
        .expect_err("the owed merge was not observed")
        .to_string();
    assert!(error.contains("criterion 1 partial"), "{error}");
    let merge = seen(PostHandoffEvidence::Merged);
    settle_through_store(&fx, &handoff, "current", merge).expect("the current report is met");
    assert_landed(&fx, &handoff, "current report");
}

/// The approval is read before the merge is, and revoked before the write.
fn a_merge_is_retried_after_concurrent_withdrawal() {
    for (config, hold) in [("", "recorded hold"), (GUARDED, "matching rule")] {
        let (fx, handoff) = merged(Authority::ApprovedStopped, config, json!([]));
        if config.is_empty() {
            record_hold(&fx, &handoff);
        }
        let accepted = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id)
            .unwrap()
            .handoff
            .candidate;
        let expected = ExpectedCandidate {
            candidate_commit: accepted.candidate.commit,
            base_commit: accepted.base.commit,
        };
        let runtime = fx.runtime.clone();
        let handoff_id = handoff.handoff_id.clone();
        fx.forge.0.lock().unwrap().during_merged_read = Some(Box::new(move || {
            revoke_handoff_as_operator(
                runtime.host(),
                &handoff_id,
                &expected,
                "operator",
                "withdrawn while the sweep reads",
                "withdraw",
                "withdraw",
            )
            .expect("the operator revokes the approval");
        }));
        let error = task::settle_externally_merged_task(&fx.runtime, &handoff.task)
            .expect_err(hold)
            .to_string();
        assert!(error.contains("changed"), "{hold}: {error}");
        review_handed_off(&fx, &handoff, hold);
        fx.settle_one(&handoff.task);
        fx.assert_done(&handoff.task, hold);
    }
}
