//! A task whose delivery PR an operator merged outside Orbit settles to done
//! from that merge. Tests inject a fake forge (recent listing plus older
//! by-number lookup); claims and handoffs use the owner's own mutations, so
//! the store's guards decide.

mod auto_landing;
#[cfg(unix)]
mod awaiting_approval;
#[cfg(unix)]
mod base_ci_run;
mod close_refusal;
mod close_without_landing;
mod landing_stop;
mod manual_link;
mod owed_evidence;
#[cfg(unix)]
mod pinned_source;
mod pr_supersession;
pub(crate) mod reopening;
mod session_link;
mod settlement_refusal;
mod stopped_evidence;

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::governance::task::{TASK_CLI_OPTIONS_PARAM, TaskVerb};
use orbit_core::adapter::command::{
    ToolEntryPoint, execute_tool_command_dispatch_with_session_context as dispatch_tool,
};
use orbit_core::app::review::{
    accepted_task_handoff, landing_start_requests, recover_claim_as_operator,
};
use orbit_core::app::task;
use orbit_core::composition::core_for_command;
use orbit_core::runtime::task_pr_forge::{
    ForgePullRequest, ReviewDelivery, ReviewDeliveryHead, TaskPrForge,
};
use orbit_core::test_support::EngineHost;
use orbit_core::unit::landing;
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_store::contract::ExecutionClaimPhase::{HandedOff, Landed, Revoked as PhaseRevoked};
use orbit_store::contract::{
    ClaimInvocation, ClaimMutation, ClaimMutationResult, HandoffObservation, JobRunStepParams,
};
use orbit_types::task::TaskStatus::{Blocked, Done, InProgress, Review};
use orbit_types::task::{ExternalRef, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::{
    ExternalMergeSettlementEvidence, HandoffCandidate, HandoffDelivery, LandingAttemptState,
    LandingStartState,
};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField, DeliveryRefusal, JobRunState,
    JobTargetType, PipelineState, UNMET_CRITERIA_HELD_EVENT,
};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

use crate::external_merge_fixture::MergeabilityAnswer::{Conflicting, Mergeable, Unknown};
use crate::external_merge_fixture::*;

pub(crate) use crate::external_merge_fixture::{Fixture, Handoff};

crate::scenario_table!(
    released_claims,
    released_claim_pull_requests_settle_without_an_accepted_handoff_or_task_ref,
    released_claim_pull_requests_require_a_merge_naming_the_task_into_the_captured_branch,
    a_live_leaf_carrying_a_released_claim_task_prevents_settlement
);

crate::scenario_table!(
    eligible_and_blocked,
    external_merge_settlement_refuses_every_ineligible_status,
    a_blocked_task_settles_from_its_merged_delivery_pr_while_another_task_claims_its_files,
    the_operator_settles_one_task_from_a_merge_older_than_the_listing
);

crate::scenario_table!(
    handoff_claims,
    a_revoked_handoff_and_its_claim_settle_from_its_candidate_pr_merged_outside_orbit,
    landing_a_stopped_authorized_handoff_reports_its_stop_and_retry_path,
    a_handed_off_claim_refuses_settlement_unless_its_revoked_handoffs_own_pr_merged,
    external_merge_recovery_suggestions_include_the_observed_claim_phase,
    the_owner_store_settles_a_revoked_handoff_and_its_task_in_one_write_or_neither,
    a_template_body_without_a_task_placeholder_still_settles_an_external_merge
);

crate::scenario_table!(
    clock_ticks,
    clock_tick_settles_blocked_and_review_tasks_without_a_drain,
    clock_tick_leaves_guarded_tasks_and_follower_hosts_unsettled,
    clock_tick_forge_failure_does_not_fail_the_tick
);

crate::scenario_table!(
    unmet_criteria_hold,
    an_unmet_criteria_report_keeps_a_merged_review_task_unsettled_until_cleared,
    an_unmet_criteria_report_does_not_hold_a_merged_review_task_the_operator_merged,
    an_owner_landed_distributed_claim_held_for_unmet_criteria_stays_in_review,
    a_multi_task_complete_delivery_held_for_unmet_criteria_stays_in_review,
    an_in_progress_task_with_an_active_report_gets_usable_settlement_guidance,
    an_unmet_criteria_report_keeps_a_merged_blocked_task_blocked_with_a_usable_remedy,
    blocked_task_without_authored_plan_recovers_via_remedy,
    an_unreadable_unmet_criteria_report_holds_settlement_fail_closed,
    an_unreadable_unmet_criteria_report_on_an_unclaimed_blocked_task_holds_fail_closed,
    a_revoked_handoff_with_an_unmet_criteria_report_settles_only_once_cleared,
    a_revoked_handoff_held_for_unmet_criteria_recovers_through_the_suggested_claim_command,
    a_claimed_shortfall_is_accepted_by_its_claim_recovery_not_refused_by_the_merge_path,
    a_revoked_handoff_owing_a_partial_to_the_merge_names_claim_recovery_first,
    approving_a_task_held_for_unmet_criteria_reaches_done,
    merged_card_attention_items_name_their_pull_request_page
);

#[cfg(unix)]
crate::scenario_table!(
    stopped_landing_retry_values,
    a_stopped_landings_attention_command_opens_the_next_attempt_until_it_goes_stale
);

#[cfg(unix)]
crate::scenario_table!(
    unmet_criteria_hold_merged_publication,
    blocked_task_without_plan_and_merged_pr_recovers_via_remedy
);

crate::scenario_table!(
    stopped_handoff,
    stopped_handoff_settles_a_deleted_branch_after_two_operator_updates,
    stopped_handoff_verification_read_failures_stay_unexpected_execution_errors,
    stopped_handoff_proven_branch_and_tree_differences_are_expected_mismatches
);

crate::scenario_table!(
    recovered_rescued_delivery,
    a_recovered_claim_with_an_unrecorded_rescued_pr_can_settle
);

crate::scenario_table!(
    sibling_delivery_contract,
    external_merge_does_not_settle_a_sibling_delivery_named_in_an_external_ref
);

crate::scenario_table!(
    mergeability_unknown_landing,
    land_waits_out_unknown_mergeability_then_merges,
    land_refuses_unknown_mergeability_after_the_budget,
    land_refuses_a_conflicting_pull_request_immediately,
    land_refuses_a_pull_request_retargeted_before_merge,
);

crate::scenario_table!(
    settlement_refusal_logging,
    repeated_sweep_refusals_log_once_summarize_hourly_and_reset_on_restart,
);

#[derive(Clone, Debug)]
struct CapturedWarning {
    task_id: Option<String>,
    message: String,
    suppressed_repeats: Option<u64>,
    reasons: Option<String>,
}

/// An open delivery whose base is green, so attention offers the landing retry.
struct RetryableDelivery;

impl TaskPrForge for RetryableDelivery {
    fn review_delivery(
        &self,
        _: &std::path::Path,
        _: u64,
        _: Instant,
    ) -> Result<Option<ReviewDelivery>, OrbitError> {
        Ok(Some(ReviewDelivery::Open(ReviewDeliveryHead {
            head_sha: LAND_HEAD.into(),
            conflicting: false,
            failed_required_checks: Vec::new(),
            pending_required_checks: false,
            base_green: true,
            observed_at: Utc::now(),
            pushed_at: None,
            activity_at: None,
        })))
    }

    fn open_pull_requests(&self, _: &std::path::Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(Vec::new())
    }

    fn authenticated_login(&self, _: &std::path::Path) -> Result<String, OrbitError> {
        Ok(BOT.into())
    }

    fn close_pull_request(&self, _: &std::path::Path, _: u64, _: &str) -> Result<(), OrbitError> {
        panic!("attention must never write to the forge");
    }
}

fn has_all(text: &str, needles: &[&str], case: &str) {
    for needle in needles {
        assert!(text.contains(needle), "{case}: missing {needle:?}: {text}");
    }
}

fn has_none(text: &str, needles: &[&str], case: &str) {
    for needle in needles {
        assert!(
            !text.contains(needle),
            "{case}: unexpected {needle:?}: {text}"
        );
    }
}

fn append_history(fx: &Fixture, task: &str, event: &str, note: String) {
    let entry = TaskHistoryEntry::new(Utc::now(), "system", event).with_note(Some(note));
    let upd = TaskAutomationUpdate {
        append_history: vec![entry],
        ..Default::default()
    };
    EngineHost::new(&fx.runtime)
        .apply_task_automation_update(task, upd)
        .unwrap();
}

fn mutate(
    fx: &Fixture,
    inv: &ClaimInvocation,
    id: &str,
    mutation: ClaimMutation,
) -> Result<ClaimMutationResult, OrbitError> {
    task::mutate_execution_claim(fx.runtime.host(), Some(inv), id, &mutation)
}

fn obs(candidate: &HandoffCandidate, req: Vec<String>, auth: Option<&str>) -> HandoffObservation {
    HandoffObservation {
        candidate: candidate.clone(),
        required_commands: req,
        footprint_widening: vec![],
        owner_completion_authority: auth.map(str::to_string),
        review: None,
        known_red: vec![],
        light_delivery: vec![],
    }
}

fn review_handed_off(fx: &Fixture, handoff: &Handoff, case: &str) {
    fx.assert_status(&handoff.task, Review, case);
    fx.assert_phase(&handoff.claim_id, HandedOff, case);
}

fn check_evidence(
    fx: &Fixture,
    task: &str,
    pr: u64,
    base: &str,
    commit: &str,
    case: &str,
) -> TaskHistoryEntry {
    let entry = fx.settled_entry(task);
    let want = ExternalMergeSettlementEvidence {
        pr_number: pr,
        base_branch: base.into(),
        merge_commit: commit.into(),
    };
    let dec = Some(TaskDecision::ExternalMergeSettled(want.clone()));
    assert_eq!(entry.decision, dec, "{case}: decision");
    assert_eq!(
        ExternalMergeSettlementEvidence::from_history_entry(&entry),
        Some(want),
        "{case}: reader"
    );
    entry
}

fn tick_empty(fx: &Fixture, replica: bool, case: &str) {
    let out = tick(fx, false, replica);
    assert!(out.external_merge_settlements.is_empty(), "{case}: {out:?}");
}

fn set_plan(fx: &Fixture, task: &str, plan: &str) {
    let params = task::TaskUpdateParams {
        plan: Some(plan.into()),
        ..Default::default()
    };
    task::update_task_with_identity(&fx.runtime, task, params, None, None).unwrap();
}

fn cli_update_task(rt: &orbit_core::runtime::Run, fields: Value) -> Result<(), OrbitError> {
    let map: Map<String, Value> = serde_json::from_value(fields).unwrap();
    let cmd = task::Command::Operation(TaskVerb::Update, task::Input::new(map));
    task::exec(&core_for_command(rt.clone()), cmd).map(|_| ())
}

fn cli_upd(fx: &Fixture, task: &str, mut fields: Value) -> Result<(), OrbitError> {
    fields["id"] = json!(task);
    if fields.get(TASK_CLI_OPTIONS_PARAM).is_none() {
        fields[TASK_CLI_OPTIONS_PARAM] = json!({});
    }
    cli_update_task(&fx.runtime, fields)
}

/// Every automated settlement route leaves `task` in review and names the hold.
fn assert_unmet_hold_everywhere(fx: &Fixture, task: &str, expected: &str, case: &str) {
    let error = fx.settle_err(task, case);
    has_all(&error, &["held for review", expected], case);
    assert!(fx.settle_all().is_empty(), "{case}: owner pass");
    tick_empty(fx, false, case);
    fx.assert_status(task, Review, case);
}

fn unmet_blocked(fx: &Fixture, task: &str, case: &str) -> String {
    let error = fx.settle_err(task, case);
    has_all(&error, &["criterion 2 partial", "stays blocked"], case);
    fx.assert_status(task, Blocked, "settlement leaves it blocked");
    error
}

fn merged_task(
    title: &str,
    status: TaskStatus,
    pr: u64,
    run: Option<&str>,
    note: &str,
) -> (Fixture, String) {
    let fx = Fixture::new();
    let task = fx.add_task(title, status, &[pr]);
    if let Some(completion) = run {
        auto_landing::delivery_run(&fx, &task, completion, JobRunState::Success, None);
    }
    fx.report_unmet_criteria(&task, note);
    fx.merge(pr, &task, BOT, &fx.base.clone());
    (fx, task)
}

fn settle_only(fx: &Fixture, case: &str) -> orbit_core::app::task::ExternalMergeSettlement {
    let mut all = fx.settle_all();
    assert_eq!(all.len(), 1, "{case}: {all:?}");
    all.pop().unwrap()
}

fn assert_bare_ip_refused(fx: &Fixture, task: &str) {
    let err = cli_upd(fx, task, json!({"status": "in-progress"}))
        .expect_err("bare --status in-progress refuses without an authored plan")
        .to_string();
    assert!(err.contains("execution plan"), "{err}");
    fx.assert_status(task, Blocked, "bare in-progress keeps blocked");
}

fn clear_and_settle(fx: &Fixture, task: &str, pr: u64, case: &str) {
    fx.clear_unmet_criteria(task);
    assert_eq!(fx.settle_one(task).pr_number, pr, "{case}");
    fx.assert_done(task, case);
}

fn released_claim_pull_requests_settle_without_an_accepted_handoff_or_task_ref() {
    for held in [true, false] {
        let fx = Fixture::new();
        let landing = "captured-landing";
        let number = if held { 101 } else { 102 };
        let task = fx.released_pr(number, held, landing);
        fx.merge(number, &task, "follower-bot", landing);
        let settled = if held {
            fx.settle_one(&task)
        } else {
            settle_only(&fx, &format!("held={held}"))
        };
        assert_eq!(
            (settled.pr_number, &settled.task_id),
            (number, &task),
            "held={held}"
        );
        fx.assert_done(&task, "held settles to done");
        fx.note_has(
            &task,
            &[&format!("#{number}"), MERGE_COMMIT, landing],
            &format!("held={held}"),
        );
    }
}

fn released_claim_pull_requests_require_a_merge_naming_the_task_into_the_captured_branch() {
    let cases = [
        "open",
        "closed",
        "wrong-base",
        "wrong-task",
        "other-claim",
        "missing-receipt",
        "mismatched-receipt",
    ];
    for held in [true, false] {
        for rejected in cases {
            let case = format!("{held}/{rejected}");
            let fx = Fixture::new();
            let task = fx.released_pr(103, held, "captured-landing");
            let before = fx.status(&task);
            let sql = |query: &str| {
                rusqlite::Connection::open(fx.runtime.base().global_root().join("orbit.db"))
                    .unwrap()
                    .execute(query, [fx.runtime.base().workspace_id().unwrap()])
                    .unwrap()
            };
            match rejected {
                "open" | "closed" => fx.mark_unmerged(103, rejected),
                "wrong-base" => fx.merge(103, &task, BOT, &fx.base.clone()),
                "wrong-task" => fx.merge(103, "OTHER-1", BOT, "captured-landing"),
                "other-claim" => {
                    let other = fx.add_task("Unrelated", Blocked, &[]);
                    fx.merge(103, &other, BOT, "captured-landing");
                    assert!(
                        task::settle_externally_merged_task(&fx.runtime, &other).is_err(),
                        "{case}"
                    );
                    fx.assert_status(&other, Blocked, &case);
                }
                "missing-receipt" => {
                    fx.merge(103, &task, BOT, "captured-landing");
                    sql(
                        "DELETE FROM task_coordination_rows WHERE workspace_id = ?1 AND kind = 'distributed-admission-receipt-v1'",
                    );
                }
                "mismatched-receipt" => {
                    fx.merge(103, &task, BOT, "captured-landing");
                    sql(
                        "UPDATE task_coordination_rows SET payload_json = json_set(payload_json, '$.receipt.claim.task_id', 'OTHER-1') WHERE workspace_id = ?1 AND kind = 'distributed-admission-receipt-v1'",
                    );
                }
                _ => unreachable!(),
            }
            assert!(
                task::settle_externally_merged_task(&fx.runtime, &task).is_err(),
                "{case}"
            );
            assert!(fx.settle_all().is_empty(), "{case}");
            fx.assert_status(&task, before, &case);
            fx.assert_no_settled(&task, &case);
        }
    }
}

fn a_live_leaf_carrying_a_released_claim_task_prevents_settlement() {
    let fx = Fixture::new();
    let task = fx.released_pr(104, true, &fx.base);
    fx.merge(104, &task, BOT, &fx.base);
    let store = fx.runtime.stored().sqlite_store().unwrap();
    let jobs =
        orbit_core::runtime::JobRuns::shared(store, fx.runtime.base().workspace_id().unwrap());
    jobs.insert_job_run(
        "task_auto_pipeline",
        1,
        Utc::now(),
        Some(json!({"task_ids": [task]})),
        None,
    )
    .unwrap();
    let error = fx.settle_err(&task, "live leaf refuses");
    assert!(error.contains("live `run auto` leaf carries it"), "{error}");
    assert!(
        fx.settle_all().is_empty(),
        "live leaf: owner pass settles nothing"
    );
    fx.assert_status(&task, InProgress, "live leaf stays in progress");
}

fn external_merge_settlement_refuses_every_ineligible_status() {
    let fx = Fixture::new();
    for status in [
        TaskStatus::Proposed,
        TaskStatus::Backlog,
        TaskStatus::Someday,
        TaskStatus::Done,
        TaskStatus::Archived,
        TaskStatus::Rejected,
    ] {
        let initial = if status == TaskStatus::Archived {
            TaskStatus::Proposed
        } else {
            status
        };
        let task = fx.add_task("Ineligible status", initial, &[105]);
        if status == TaskStatus::Archived {
            task::archive_task_as_operator(&fx.runtime, &task, false).unwrap();
        }
        fx.merge(105, &task, BOT, &fx.base.clone());
        let err = task::settle_externally_merged_task(&fx.runtime, &task)
            .expect_err("ineligible refuses");
        let (msg, case) = (err.to_string(), format!("{status:?}"));
        if status == TaskStatus::Backlog {
            assert!(
                matches!(&err, OrbitError::InvalidInput(_)),
                "backlog invalid_input: {msg}"
            );
            assert_eq!(
                msg.matches("invalid input:").count(),
                1,
                "single prefix: {msg}"
            );
            has_all(
                &msg,
                &["delivery pull request", "settle-merged", "outside Orbit"],
                &case,
            );
            has_none(&msg, &["preserved delivery requeue"], &case);
        } else {
            has_all(
                &msg,
                &[
                    "only a blocked, in-progress, review or backlog task with a preserved delivery settles",
                ],
                &case,
            );
        }
        fx.assert_status(&task, status, "ineligible status unchanged");
    }
    assert!(
        fx.settle_all().is_empty(),
        "no ineligible task settles in owner pass"
    );
}

fn a_blocked_task_settles_from_its_merged_delivery_pr_while_another_task_claims_its_files() {
    // ORB-16371: operator merged the blocked task's delivery PR beside another claim.
    let fx = Fixture::new();
    let base = fx.base.clone();
    let merged = fx.add_task("Merged by hand", Blocked, &[4937]);
    let own = fx.add_task("Claimed by its own run", Blocked, &[50]);
    let other_br = fx.add_task("Merged elsewhere", Blocked, &[51]);
    let not_deliv = fx.add_task("Merged by a human", Review, &[52, 53]);
    let live = fx.add_task("Still running", InProgress, &[54]);
    let holder = fx.add_task("Claim holder", InProgress, &[]);
    fx.bind_live_run(&live);
    fx.claim(&holder, "jrun-20261017-0625-t1");
    fx.claim(&own, "jrun-own-claim");
    for (pr, id, author, br) in [
        (4937, &merged, BOT, base.as_str()),
        (50, &own, BOT, base.as_str()),
        (51, &other_br, BOT, "release"),
        (52, &not_deliv, "alice", base.as_str()),
        (54, &live, BOT, base.as_str()),
    ] {
        fx.merge(pr, id, author, br);
    }
    fx.push_merged(
        53,
        format!("orbit/{not_deliv}-dddd4444"),
        format!("Delivers {not_deliv}0."),
        BOT,
        &base,
    );
    let overlap = json!({"id": merged, "status": "in-progress", "model": "codex"});
    let refused =
        orbit_core::adapter::tool_execution::run_tool(&fx.runtime, "orbit.task.update", overlap)
            .expect_err("a start beside another task's claim is refused")
            .to_string();
    assert!(
        refused.contains("task footprint overlaps an execution claim"),
        "{refused}"
    );
    let settled = fx.settle_all();
    let ids: Vec<_> = settled
        .iter()
        .map(|s| (s.task_id.as_str(), s.pr_number))
        .collect();
    assert_eq!(
        ids,
        vec![(merged.as_str(), 4937)],
        "only target-branch delivery PR settles"
    );
    assert_eq!(
        (settled[0].previous_status, &settled[0].merge_commit),
        (Blocked, &MERGE_COMMIT.to_string())
    );
    let task = task::get_task(fx.runtime.stored(), &merged).unwrap();
    assert_eq!(task.status, Done, "merged task done");
    has_all(
        &task.execution_summary,
        &["#4937", MERGE_COMMIT],
        "summary names landing",
    );
    fx.history_is(&merged, Blocked, Done, "history");
    fx.note_has(&merged, &["#4937", MERGE_COMMIT, &base], "note");
    for (id, st, why) in [
        (&own, Blocked, "its own claim is live"),
        (&other_br, Blocked, "it merged into another branch"),
        (&not_deliv, Review, "no delivery PR of it merged"),
        (&live, InProgress, "its own run is live"),
        (&holder, InProgress, "it has no PR"),
    ] {
        fx.assert_status(id, st, why);
    }
    assert!(
        fx.settle_all().is_empty(),
        "a settled task does not settle twice"
    );
}

fn the_operator_settles_one_task_from_a_merge_older_than_the_listing() {
    let fx = Fixture::new();
    let reviewed = fx.add_task("Approved on the forge", Review, &[70, 71]);
    let claimed = fx.add_task("Claimed by its own run", Blocked, &[80]);
    fx.claim(&claimed, "jrun-own-claim");
    fx.older_merge(71, &reviewed);
    fx.older_merge(80, &claimed);
    assert!(
        fx.settle_all().is_empty(),
        "owner pass reads only recent listing"
    );
    fx.assert_status(&reviewed, Review, "older merge not in listing");
    let settled = fx.settle_one(&reviewed);
    assert_eq!(
        (settled.pr_number, settled.previous_status),
        (71, Review),
        "operator settlement"
    );
    fx.assert_done(&reviewed, "operator settles reviewed");
    assert!(
        fx.settle_err(&claimed, "live claim not settled")
            .contains("jrun-own-claim")
    );
    fx.assert_status(&claimed, Blocked, "claimed stays blocked");
    assert!(
        fx.settle_err(&reviewed, "done does not settle again")
            .contains("'done'")
    );
}

fn a_recovered_claim_with_an_unrecorded_rescued_pr_can_settle() {
    const CAND: &str = "42bfe17000000000000000000000000000000000";
    let fx = Fixture::new();
    let (task, cid, worker) = fx.bound_claim(4940, LANDING, false);
    let revs = (
        SourceRevision {
            commit: CAND.into(),
            tree: "b".repeat(40),
        },
        SourceRevision {
            commit: "c".repeat(40),
            tree: "d".repeat(40),
        },
    );
    let ho = fx.handoff_obj(
        &task,
        &cid,
        4940,
        revs,
        HandoffDelivery::PullRequest { number: 4940 },
        "Follower candidate is complete",
    );
    let observation = obs(&ho.candidate, vec!["newly-required-check".into()], None);
    let ref_err = mutate(
        &fx,
        &worker.with_handoff_observation(observation),
        "refused-handoff",
        ClaimMutation::AcceptHandoff(ho),
    )
    .expect_err("newly required validation missing");
    assert!(ref_err.to_string().contains("validation"), "{ref_err}");
    recover_claim_as_operator(
        &fx.runtime,
        &cid,
        "running",
        Blocked,
        "operator",
        "Follower stopped; its refused handoff's PR was rescued by hand",
        ("operator-recover", "recover-rescued"),
    )
    .unwrap();
    fx.merge(4940, &task, BOT, LANDING);
    assert!(
        task::get_task(fx.runtime.stored(), &task)
            .unwrap()
            .external_refs
            .is_empty(),
        "no task PR ref"
    );
    assert!(
        fx.boundary().find_accepted_handoff(&cid).unwrap().is_none(),
        "no accepted handoff"
    );
    let merged = fx.forge.0.lock().unwrap().recent[0].clone();
    for case in [
        "other-branch",
        "other-base",
        "other-author",
        "other-task",
        "missing-head",
    ] {
        let mut wrong = merged.clone();
        match case {
            "other-branch" => wrong.pull.head_branch = "unrelated-branch".into(),
            "other-base" => wrong.base_branch = fx.base.clone(),
            "other-author" => wrong.pull.author = "unrelated-author".into(),
            "other-task" => wrong.pull.body = "Delivers some other task".into(),
            _ => wrong.head_sha.clear(),
        }
        fx.forge.0.lock().unwrap().recent[0] = wrong;
        task::settle_recovered_claim_merge(&fx.runtime, &task, &cid, 4940, CAND).expect_err(case);
        fx.assert_status(&task, Blocked, case);
    }
    fx.forge.0.lock().unwrap().recent[0] = merged;
    task::settle_recovered_claim_merge(&fx.runtime, &task, &cid, 4940, CAND)
        .expect("settle recovered");
    fx.assert_done(&task, "recovered settles");
    fx.assert_phase(&cid, PhaseRevoked, "recovered claim revoked");
    fx.note_has(
        &task,
        &[
            "operator-rescued",
            &cid,
            CAND,
            LAND_HEAD,
            MERGE_COMMIT,
            LANDING,
        ],
        "recovered note",
    );
}

fn a_revoked_handoff_and_its_claim_settle_from_its_candidate_pr_merged_outside_orbit() {
    for owner_pass in [false, true] {
        let fx = Fixture::new();
        let handoff = fx.handed_off(4930, Authority::Revoked);
        let task = handoff.task.as_str();
        fx.assert_phase(&handoff.claim_id, HandedOff, "revoked claim handed off");
        let auth = fx.console_authority(task);
        assert_eq!(auth["state"], "revoked", "console revoked: {auth}");
        let cmd = auth["settle_command"]
            .as_str()
            .expect("revoked PR handoff names settle command");
        assert_eq!(
            cmd,
            format!("orbit task settle-merged {task}"),
            "console settle command"
        );
        assert!(
            auth["summary"].as_str().unwrap().contains(cmd),
            "summary carries cmd: {auth}"
        );
        fx.merge(4930, task, "alice", LANDING);
        let reqs = landing_start_requests(fx.runtime.stored()).unwrap();
        let atts = landing::landing_attempts(fx.runtime.stored()).unwrap();
        assert_eq!(
            (reqs.len(), reqs[0].state, atts[0].state),
            (1, LandingStartState::Revoked, LandingAttemptState::Stopped)
        );
        let settlement = if owner_pass {
            settle_only(&fx, "revoked owner pass")
        } else {
            fx.settle_one(task)
        };
        assert_eq!(
            (
                &settlement.task_id,
                settlement.pr_number,
                settlement.previous_status,
                &settlement.base_branch,
                &settlement.merge_commit
            ),
            (
                &task.to_string(),
                4930,
                Review,
                &LANDING.to_string(),
                &MERGE_COMMIT.to_string()
            ),
            "revoked settlement"
        );
        let settled = task::get_task(fx.runtime.stored(), task).unwrap();
        assert_eq!(settled.status, Done, "revoked task done");
        assert!(
            settled
                .external_refs
                .contains(&ExternalRef::github_pr("4930").unwrap()),
            "{:?}",
            settled.external_refs
        );
        fx.history_is(task, Review, Done, "revoked history");
        fx.note_has(task, &["#4930", MERGE_COMMIT, LANDING], "revoked note");
        check_evidence(&fx, task, 4930, LANDING, MERGE_COMMIT, "revoked settlement");
        for st in task::inspect_execution_claims(fx.runtime.stored())
            .unwrap()
            .iter()
            .filter(|claim| claim.claim.task_id == task)
        {
            assert!(
                !st.claim.phase.is_unsettled() && !st.claim.phase.protects_footprint(),
                "{st:?}"
            );
            assert_eq!(st.unresolved_merge_intent, None);
        }
        assert_eq!(landing_start_requests(fx.runtime.stored()).unwrap(), reqs);
        assert_eq!(
            landing::landing_attempts(fx.runtime.stored()).unwrap(),
            atts
        );
        assert!(
            fx.settle_all().is_empty(),
            "a settled task does not settle twice"
        );
    }
}

fn landing_a_stopped_authorized_handoff_reports_its_stop_and_retry_path() {
    for auth in [Authority::Stopped, Authority::Revoked] {
        let fx = Fixture::new();
        let handoff = fx.handed_off(4939, auth);
        let before = landing::landing_attempts(fx.runtime.stored()).unwrap();
        let err = task::land_task_pull_request(&fx.runtime, &handoff.task, None)
            .unwrap_err()
            .to_string();
        let case = format!("{auth:?}");
        assert!(err.contains("task_landing_refused"), "{case}: {err}");
        if auth == Authority::Stopped {
            has_all(
                &err,
                &["required checks are not green", "retry-handoff"],
                &case,
            );
            has_none(&err, &["operator revoked"], &case);
        } else {
            assert!(err.contains("operator revoked"), "{err}");
        }
        assert_eq!(
            landing::landing_attempts(fx.runtime.stored()).unwrap(),
            before,
            "{case}"
        );
        review_handed_off(&fx, &handoff, "stopped/revoked stays review and handed off");
    }
}

/// The input `orbit task retry-handoff` would send for `command`.
fn retry_input(command: &str) -> Value {
    let words: Vec<&str> = command
        .split_whitespace()
        .map(|word| word.trim_matches('\''))
        .collect();
    assert_eq!(words[..3], ["orbit", "task", "retry-handoff"], "{command}");
    let mut input = json!({"action": "retry_handoff", "handoff_id": words[3]});
    for flag in words[4..].chunks(2) {
        let name = match flag[0] {
            "--owner-workspace" => "workspace",
            "--candidate" => "expected_candidate_commit",
            "--base" => "expected_base_commit",
            "--attempt" => "expected_latest_attempt",
            "--state" => "expected_latest_state",
            "--reason" => "reason",
            "--request" => "request_key",
            other => panic!("unknown retry flag {other}: {command}"),
        };
        input[name] = if name == "expected_latest_attempt" {
            json!(flag[1].parse::<u32>().unwrap())
        } else {
            json!(flag[1])
        };
    }
    input
}

/// Answer the retry's fresh read of the open pull request: a `gh` that only
/// views it, and a local remote standing in for its repository.
#[cfg(unix)]
fn serve_open_delivery(
    fx: &mut Fixture,
    number: u64,
    candidate: &HandoffCandidate,
) -> orbit_common::test_env::ScopedEnv {
    use std::os::unix::fs::PermissionsExt;

    let root = fx._root.path();
    let repo = fx.runtime.base().paths().repo_root.clone();
    // Its path ends in the slug the handoff names.
    let remote = root.join("owner/repository.git");
    let remote_path = remote.to_str().unwrap();
    std::fs::create_dir_all(root.join("owner")).unwrap();
    settlement_git(&repo, &["clone", "-q", "--bare", ".", remote_path]);
    settlement_git(
        &repo,
        &[
            "config",
            &format!("url.{remote_path}.insteadOf"),
            "https://github.com/owner/repository.git",
        ],
    );
    let answer = root.join("pr.json");
    let status = json!({
        "number": number, "state": "OPEN", "headRefName": candidate.source_branch,
        "headRefOid": candidate.candidate.commit, "baseRefName": candidate.base_branch,
        "url": format!("https://github.com/owner/repository/pull/{number}"),
        "mergedAt": null, "mergeCommit": null, "mergeable": "MERGEABLE",
        "mergeStateStatus": "CLEAN", "statusCheckRollup": [], "reviewDecision": "",
        "isDraft": false, "autoMergeRequest": null,
    });
    std::fs::write(&answer, status.to_string()).unwrap();
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\n[ \"$1 $2 $3\" = \"pr view {number}\" ] || exit 99\ncat '{}'\n",
            answer.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let env = orbit_common::test_env::scoped([("PATH", Some(path.to_str().unwrap()))]);
    fx.runtime = orbit_core::test_support::with_runtime_env(
        fx.runtime.clone(),
        orbit_common::Env::capture(),
    );
    let jobs = fx.runtime.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/jobs/task_landing_pipeline.yaml"),
        jobs.join("task_landing_pipeline.yaml"),
    )
    .unwrap();
    orbit_core::test_support::install_substitute_pipeline_worker(["true".to_string()]);
    env
}

#[cfg(unix)]
fn a_stopped_landings_attention_command_opens_the_next_attempt_until_it_goes_stale() {
    let mut fx = Fixture::with_config("[workflow]\ndistributed_completion = \"done\"\n");
    let handoff = fx.handed_off(4939, Authority::Stopped);
    let accepted = fx
        .runtime
        .stored()
        .stores()
        .tasks()
        .find_accepted_handoff(&handoff.claim_id)
        .unwrap()
        .unwrap()
        .handoff
        .candidate;
    let repo = fx.runtime.base().paths().repo_root.clone();
    // Attention reads a pull request only for a checkout with a forge remote.
    git2::Repository::open(&fx.runtime.base().paths().repo_root)
        .unwrap()
        .remote("origin", "https://github.com/owner/repository.git")
        .unwrap();
    let forge = std::sync::Arc::new(RetryableDelivery);
    let runtime = orbit_core::runtime::with_task_pr_forge(fx.runtime.clone(), forge.clone());
    let operator = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    let next_step = |runtime: &orbit_core::runtime::Run| {
        let response =
            orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
                runtime,
                "orbit.attention",
                json!({"kind": "review_delivery_stalled", "task": handoff.task}),
                None,
                None,
                orbit_core::adapter::command::ToolEntryPoint::Mcp,
                operator.clone(),
            )
            .unwrap()
            .value;
        assert_eq!(response["degraded"], json!([]), "{response}");
        response["items"][0]["next"].clone()
    };
    let workspace = runtime.base().workspace_id().unwrap();
    let command = |attempt: u32| {
        format!(
            "orbit task retry-handoff '{}' --owner-workspace '{workspace}' \
             --candidate '{}' --base '{}' --attempt '{attempt}' --state stopped \
             --reason '<reason>' --request '<request-key>'",
            handoff.handoff_id, accepted.candidate.commit, accepted.base.commit
        )
    };

    let next = next_step(&runtime);
    assert_eq!(next["command"], command(1), "{next}");
    assert_eq!(next["needs"], json!(["reason", "request_key"]), "{next}");
    let refusal = task::land_task_pull_request(&fx.runtime, &handoff.task, None)
        .unwrap_err()
        .to_string();
    assert!(refusal.contains(&command(1)), "{refusal}");

    let filled = |request_key: &str| {
        let mut input = next["input"].clone();
        input["reason"] = json!("checks-passed-since");
        input["request_key"] = json!(request_key);
        let command = next["command"]
            .as_str()
            .unwrap()
            .replace("<reason>", "checks-passed-since")
            .replace("<request-key>", request_key);
        assert_eq!(retry_input(&command), input, "command and input differ");
        input
    };
    let _gh = serve_open_delivery(&mut fx, 4939, &accepted);
    let runtime = orbit_core::runtime::with_task_pr_forge(fx.runtime.clone(), forge);
    let run = |input: Value| {
        orbit_engine::HostEnvironment::run_tool_with_context(
            &EngineHost::new(&runtime),
            "orbit.task.recover",
            input,
            orbit_tools::ToolContext {
                session_context: operator.clone(),
                ..Default::default()
            },
        )
    };
    run(filled("retry-1")).expect("the filled command opens the next attempt");
    let attempts = landing::landing_attempts(runtime.stored()).unwrap();
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    assert_eq!(attempts[0].attempt, 2, "{attempts:?}");

    // Stop the new attempt too, so only the attempt number is out of date.
    task::mutate_execution_claim(
        runtime.host(),
        Some(&ClaimInvocation::trusted_operator(
            handoff.task.clone(),
            handoff.claim_id.clone(),
            "operator".into(),
        )),
        "stop-again",
        &ClaimMutation::StopLanding {
            handoff_id: handoff.handoff_id.clone(),
            reason: "the pull request's required checks are not green".into(),
            disposition: orbit_store::contract::LandingStopDisposition::Hold,
        },
    )
    .unwrap();
    // The retry path refuses while attempt 2's job run is not recorded terminal.
    // The worker's observer records that once its substitute exits, so wait on
    // the same unreconciled read the retry makes instead of racing it.
    let job_run_id = attempts[0]
        .job_run_id
        .clone()
        .expect("attempt 2 carries its landing job run");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !orbit_core::app::run::show_job_run_observed(runtime.stored(), &job_run_id)
        .unwrap()
        .state
        .is_terminal()
    {
        assert!(
            Instant::now() < deadline,
            "attempt 2's job run {job_run_id} never recorded a terminal state"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let before = landing::landing_attempts(runtime.stored()).unwrap();
    let error = run(filled("retry-2")).expect_err("a stale command is refused");
    assert!(error.to_string().contains("stale"), "{error}");
    assert_eq!(landing::landing_attempts(runtime.stored()).unwrap(), before);
    // libgit2 applies the fixture redirect to the remote URL attention checks.
    settlement_git(
        &repo,
        &[
            "config",
            "--remove-section",
            &format!(
                "url.{}",
                fx._root.path().join("owner/repository.git").display()
            ),
        ],
    );
    assert_eq!(next_step(&runtime)["command"], command(2));
}

fn a_handed_off_claim_refuses_settlement_unless_its_revoked_handoffs_own_pr_merged() {
    for (case, auth, reason) in [
        (
            "unapproved",
            Authority::Unapproved,
            "awaits completion approval",
        ),
        (
            "authorized",
            Authority::Authorized,
            "holds completion authority",
        ),
        (
            "dispatched",
            Authority::RevokedWhileDispatched,
            "an owner landing job still carries",
        ),
        ("other-pr", Authority::Revoked, "recover the claim"),
        ("other-branch", Authority::Revoked, "not its landing branch"),
        ("unmerged", Authority::Revoked, "recover the claim"),
    ] {
        let fx = Fixture::new();
        let handoff = fx.handed_off(4931, auth);
        let task = handoff.task.as_str();
        match case {
            "other-pr" => fx.merge(4932, task, BOT, LANDING),
            "other-branch" => fx.merge(4931, task, BOT, &fx.base.clone()),
            "unmerged" => fx.mark_unmerged(4931, "open"),
            _ => fx.merge(4931, task, BOT, LANDING),
        }
        assert!(fx.settle_err(task, case).contains(reason), "{case}");
        assert!(fx.settle_all().is_empty(), "{case}");
        review_handed_off(&fx, &handoff, case);
        if auth == Authority::Authorized {
            assert!(
                fx.console_authority(task)["settle_command"].is_null(),
                "only revoked names settle-merged"
            );
        }
    }
}

fn external_merge_recovery_suggestions_include_the_observed_claim_phase() {
    let rec = |claim_id: &str, phase: &str| {
        format!(
            "orbit task recover-claim {claim_id} --phase {phase} --status blocked --reason <reason> --request <key>"
        )
    };
    for phase in ["claimed", "running", "repair_pending"] {
        let fx = Fixture::new();
        let task = fx.add_task("Live claim refusal", InProgress, &[4935]);
        fx.claim_with_phase(&task, &format!("live-{phase}"), phase);
        fx.merge(4935, &task, BOT, &fx.base.clone());
        let msg = fx.settle_err(&task, "live claim refuses settlement");
        assert!(
            msg.contains(&rec(&format!("claim-live-{phase}"), phase)),
            "{phase}: {msg}"
        );
    }
    for (case, auth) in [
        ("unapproved", Authority::Unapproved),
        ("authorized-pending", Authority::Authorized),
    ] {
        let fx = Fixture::new();
        let handoff = fx.handed_off(4936, auth);
        fx.merge(4936, &handoff.task, BOT, LANDING);
        assert!(
            fx.settle_err(&handoff.task, case)
                .contains(&rec(&handoff.claim_id, "handed_off")),
            "{case}"
        );
    }
    let fx = Fixture::new();
    let handoff =
        fx.handed_off_with_delivery(4937, Authority::Revoked, HandoffDelivery::LocalCandidate);
    assert!(
        fx.settle_err(&handoff.task, "revoked local candidate refuses")
            .contains(&rec(&handoff.claim_id, "handed_off"))
    );
}

fn the_owner_store_settles_a_revoked_handoff_and_its_task_in_one_write_or_neither() {
    let settle = |fx: &Fixture, handoff: &Handoff, pr: u64, branch: &str, mid: &str| {
        let op = ClaimInvocation::trusted_operator(
            handoff.task.clone(),
            handoff.claim_id.clone(),
            "operator".into(),
        );
        let mutation = ClaimMutation::SettleExternalMerge {
            handoff_id: handoff.handoff_id.clone(),
            pull_request: pr,
            base_branch: branch.into(),
            merge_commit: MERGE_COMMIT.into(),
            note: format!("settled from pull request #{pr}"),
            verified_candidate_head: None,
            observed: Vec::new(),
        };
        mutate(fx, &op, mid, mutation)
    };
    let auth_fx = Fixture::new();
    let auth_h = auth_fx.handed_off(4933, Authority::Authorized);
    let fx = Fixture::new();
    let rev_h = fx.handed_off(4934, Authority::Revoked);
    for (owner, handoff, pr, br, why) in [
        (
            &auth_fx,
            &auth_h,
            4933,
            LANDING,
            "its authority is not revoked",
        ),
        (&fx, &rev_h, 4933, LANDING, "another handoff's pull request"),
        (&fx, &rev_h, 4934, "main", "a merge into another branch"),
    ] {
        assert!(
            settle(owner, handoff, pr, br, &format!("refused-{pr}-{br}")).is_err(),
            "{why}"
        );
        review_handed_off(owner, handoff, why);
    }
    let result = settle(&fx, &rev_h, 4934, LANDING, "settle").expect("the exact settlement");
    assert_eq!(
        (result.phase, result.status),
        (PhaseRevoked, Done),
        "owner store settlement"
    );
    fx.assert_done(&rev_h.task, "owner store task done");
    fx.assert_phase(&rev_h.claim_id, PhaseRevoked, "owner store claim revoked");
    let entry = check_evidence(
        &fx,
        &rev_h.task,
        4934,
        LANDING,
        MERGE_COMMIT,
        "owner store claim settlement",
    );
    assert_eq!(
        entry.note.as_deref(),
        Some("settled from pull request #4934"),
        "display note byte-identical"
    );
}

/// Template body without a placeholder settles via the identity comment;
/// another author/branch, no token, or a longer id does not.
fn a_template_body_without_a_task_placeholder_still_settles_an_external_merge() {
    let fx = Fixture::new();
    let body =
        |id: &str| format!("## Summary\n\nFix the widget\n\n<!-- orbit-delivery-task: {id} -->");
    let base = fx.base.clone();
    let specs: [(u64, &str, &str, &str, Option<&str>); 6] = [
        (61, "Fix the widget", BOT, &base, None),
        (
            62,
            "Template text only",
            BOT,
            &base,
            Some("the template text has no task token"),
        ),
        (
            63,
            "Merged by a human",
            "alice",
            &base,
            Some("a human author is not the delivery identity"),
        ),
        (
            64,
            "Merged elsewhere",
            BOT,
            "release",
            Some("it merged into another branch"),
        ),
        (
            65,
            "Another branch",
            BOT,
            &base,
            Some("the head branch names a longer id"),
        ),
        (
            66,
            "Lookalike id",
            BOT,
            &base,
            Some("the body names only a longer id"),
        ),
    ];
    let mut ids = Vec::new();
    for (n, title, author, bs, why) in specs {
        let id = fx.add_task(title, Review, &[n]);
        let head = if n == 65 {
            format!("orbit/{id}0-0123abcd")
        } else {
            format!("orbit/{id}-0123abcd")
        };
        let b = match n {
            62 => "## Summary\n\nFix the widget".into(),
            66 => body(&format!("{id}0")),
            _ => body(&id),
        };
        fx.push_merged(n, head, b, author, bs);
        ids.push((n, id, why));
    }
    let settled = fx.settle_one(&ids[0].1);
    assert_eq!(
        (settled.pr_number, &settled.task_id),
        (61, &ids[0].1),
        "template settlement"
    );
    fx.assert_done(&ids[0].1, "template settles");
    for (_, id, why) in &ids[1..] {
        let why = why.unwrap();
        assert!(
            task::settle_externally_merged_task(&fx.runtime, id).is_err(),
            "{why}"
        );
        fx.assert_status(id, Review, why);
    }
}

fn external_merge_does_not_settle_a_sibling_delivery_named_in_an_external_ref() {
    let fx = Fixture::with_config(
        "[branch]\nname_template = 'feature/{{ext.jira}}-{{task_id}}-{{hash}}'\n",
    );
    let sibling = fx.add_task("Mentioned task", Review, &[61]);
    let owner = fx.add_task("Merged task", Review, &[61]);
    let head = format!("feature/X-{sibling}-{owner}-0123abcd");
    let body = format!("Delivers {owner}; follows {sibling}.");
    fx.push_merged(61, head, body, BOT, &fx.base.clone());
    assert!(
        task::settle_externally_merged_task(&fx.runtime, &sibling).is_err(),
        "sibling does not settle"
    );
    fx.assert_status(&sibling, Review, "sibling stays in review");
    let settled = fx.settle_one(&owner);
    assert_eq!(
        (settled.pr_number, &settled.task_id),
        (61, &owner),
        "sibling owner settlement"
    );
    fx.assert_done(&owner, "sibling owner done");
}

fn clock_tick_settles_blocked_and_review_tasks_without_a_drain() {
    let fx = Fixture::new();
    let blocked = fx.add_task("Tick blocked", Blocked, &[601]);
    let reviewed = fx.add_task("Tick reviewed", Review, &[602]);
    fx.merge(601, &blocked, BOT, &fx.base.clone());
    fx.merge(602, &reviewed, BOT, &fx.base.clone());
    assert!(
        tick(&fx, true, false).external_merge_settlements.is_empty(),
        "dry tick"
    );
    fx.assert_status(&blocked, Blocked, "dry tick settles nothing");
    let out = tick(&fx, false, false);
    fx.assert_done(&blocked, "tick blocked done");
    fx.assert_done(&reviewed, "tick reviewed done");
    let mut got: Vec<_> = out
        .external_merge_settlements
        .iter()
        .map(|r| (r.task_id.as_str(), r.pr_number))
        .collect();
    got.sort();
    let mut want = vec![(blocked.as_str(), 601), (reviewed.as_str(), 602)];
    want.sort();
    assert_eq!(got, want, "{out:?}");
    assert!(
        out.external_merge_settlements
            .iter()
            .all(|r| r.source == "tick-workspace"),
        "tick source"
    );
    for (task, pr) in [(&blocked, 601), (&reviewed, 602)] {
        fx.history_to(task, Done, "tick history");
        fx.note_has(task, &[MERGE_COMMIT], "tick note");
        check_evidence(&fx, task, pr, &fx.base, MERGE_COMMIT, "ordinary settlement");
    }
}

fn clock_tick_leaves_guarded_tasks_and_follower_hosts_unsettled() {
    let fx = Fixture::new();
    let live = fx.add_task("Tick live run", InProgress, &[611]);
    let claimed = fx.add_task("Tick claimed", Blocked, &[612]);
    fx.bind_live_run(&live);
    fx.claim(&claimed, "jrun-tick-claim");
    fx.merge(611, &live, BOT, &fx.base.clone());
    fx.merge(612, &claimed, BOT, &fx.base.clone());
    tick_empty(&fx, false, "tick guarded");
    fx.assert_status(&live, InProgress, "tick live guarded");
    fx.assert_status(&claimed, Blocked, "tick claimed guarded");
    let eligible = fx.add_task("Tick follower", Blocked, &[613]);
    fx.merge(613, &eligible, BOT, &fx.base.clone());
    tick_empty(&fx, true, "tick follower");
    fx.assert_status(&eligible, Blocked, "tick follower unsettled");
}

fn an_unmet_criteria_report_keeps_a_merged_review_task_unsettled_until_cleared() {
    let partial = partial_criterion_report().to_string();
    let (fx, task) = merged_task(
        "Delivered with a shortfall",
        Review,
        701,
        Some("done"),
        &partial,
    );
    assert!(
        fx.settle_err(&task, "unclaimed active report")
            .contains("approve the task")
    );
    assert_unmet_hold_everywhere(&fx, &task, "criterion 2 partial", "active report");
    clear_and_settle(
        &fx,
        &task,
        701,
        "a later handoff with no unmet criteria releases it",
    );
}

/// A review task whose delivery run lacked completion authority is settled by
/// the operator's merge on the next tick; an authorised run's shortfall still holds.
fn an_unmet_criteria_report_does_not_hold_a_merged_review_task_the_operator_merged() {
    let partial = partial_criterion_report().to_string();
    for (run, pr, holds) in [
        (Some("review"), 702, false),
        (None, 702, false),
        (Some("done"), 703, true),
    ] {
        let (fx, task) = merged_task("Operator merged", Review, pr, run, &partial);
        if holds {
            assert_unmet_hold_everywhere(&fx, &task, "criterion 2 partial", "authorised run");
        } else {
            let out = tick(&fx, false, false);
            assert_eq!(out.external_merge_settlements.len(), 1, "{run:?}: {out:?}");
            fx.assert_done(&task, "operator's merge settles on next tick");
        }
    }
}

/// An owner-landed distributed claim under `workflow.distributed_completion = "done"`
/// settles to `Landed` with `unmet_criteria_held` and stays in `review`.
fn an_owner_landed_distributed_claim_held_for_unmet_criteria_stays_in_review() {
    let rows = [
        (
            "active-report",
            None,
            Some(partial_criterion()),
            "criterion 2 partial",
        ),
        (
            "unreadable-report",
            Some("not json".to_string()),
            None,
            "unreadable",
        ),
    ];
    for (idx, (case, before_claim, handoff_unmet, expected)) in rows.into_iter().enumerate() {
        let fx = Fixture::with_config("[workflow]\ndistributed_completion = \"done\"\n");
        let pr = 4971 + idx as u64;
        *fx.report_before_claim.borrow_mut() = before_claim;
        *fx.handoff_unmet_criteria.borrow_mut() = handoff_unmet;
        let handoff = fx.handed_off(pr, Authority::Authorized);
        let task = handoff.task.as_str();
        let acc = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id).unwrap();
        let observation = obs(&acc.handoff.candidate, vec![], Some(COMPLETION_POLICY));
        let op = ClaimInvocation::trusted_operator(
            handoff.task.clone(),
            handoff.claim_id.clone(),
            "operator".into(),
        )
        .with_handoff_observation(observation);
        let disp = ClaimMutation::DispatchLanding {
            handoff_id: handoff.handoff_id.clone(),
            job_run_id: None,
        };
        mutate(&fx, &op, "dispatch-owner-land", disp).expect("dispatch owner landing");
        let ev = json!({"delivery": {"pr_number": pr.to_string()}, "merge_commit": MERGE_COMMIT})
            .to_string();
        let comp = ClaimMutation::CompleteLanding {
            handoff_id: handoff.handoff_id.clone(),
            evidence: ev,
        };
        mutate(&fx, &op, "complete-owner-land", comp).expect("complete owner landing");
        fx.assert_phase(&handoff.claim_id, Landed, "claim settles to landed");
        fx.assert_status(task, Review, case);
        let held = task::get_task_history(fx.runtime.stored(), task)
            .unwrap()
            .iter()
            .any(|entry| entry.event == UNMET_CRITERIA_HELD_EVENT);
        assert!(held, "{case}: owner landing recorded unmet_criteria_held");
        fx.merge(pr, task, BOT, LANDING);
        assert_unmet_hold_everywhere(&fx, task, expected, case);
        if idx == 0 {
            task::approve_task(&fx.runtime, task, None, None)
                .expect("approval releases landed task");
            fx.assert_done(task, "approved landed task done");
        } else {
            clear_and_settle(&fx, task, pr, "cleared report releases held landed task");
        }
    }
}

/// A multi-task `task_pr_pipeline` run with `completion: "done"` keeps a held
/// `review` task from settling until an active or unreadable report is cleared.
fn a_multi_task_complete_delivery_held_for_unmet_criteria_stays_in_review() {
    let rows = [
        (
            "active-with-hold",
            partial_criterion_report().to_string(),
            true,
            true,
            "criterion 2 partial",
        ),
        (
            "unreadable-with-hold",
            "not json".to_string(),
            true,
            false,
            "unreadable",
        ),
        (
            "active-without-hold",
            partial_criterion_report().to_string(),
            false,
            true,
            "criterion 2 partial",
        ),
    ];
    for (idx, (case, note, record_hold, prior_rev, expected)) in rows.into_iter().enumerate() {
        let fx = Fixture::new();
        let pr = 741 + idx as u64;
        let task = fx.add_task("Batch held task", Review, &[pr]);
        let sibling = fx.add_task("Batch sibling task", Review, &[pr]);
        let now = Utc::now();
        if prior_rev {
            let earlier = now - chrono::Duration::seconds(60);
            auto_landing::delivery_run_for_tasks_at(
                &fx,
                &[&task],
                "review",
                JobRunState::Success,
                None,
                earlier,
            );
        }
        let batch = auto_landing::delivery_run_for_tasks_at(
            &fx,
            &[&task, &sibling],
            "done",
            JobRunState::Success,
            None,
            now,
        );
        fx.report_unmet_criteria(&task, &note);
        if record_hold {
            append_history(
                &fx,
                &task,
                UNMET_CRITERIA_HELD_EVENT,
                format!("held for review: {expected}; completion run {batch}"),
            );
        }
        fx.merge(pr, &task, BOT, &fx.base.clone());
        assert_unmet_hold_everywhere(&fx, &task, expected, case);
        clear_and_settle(
            &fx,
            &task,
            pr,
            "clearing the report releases the batch hold",
        );
    }
}

fn an_in_progress_task_with_an_active_report_gets_usable_settlement_guidance() {
    let fx = Fixture::new();
    let task = fx.add_task("Return to work with a shortfall", Review, &[721]);
    fx.report_partial_criterion(&task);
    cli_upd(
        &fx,
        &task,
        json!({"status": "in-progress", "plan": "Finish criterion 2"}),
    )
    .expect("review can return to work with a plan");
    fx.merge(721, &task, BOT, &fx.base.clone());
    let err = fx.settle_err(&task, "in-progress active report");
    has_all(
        &err,
        &["criterion 2 partial", "stays in-progress", "continue work"],
        "in-progress",
    );
    has_none(
        &err,
        &["approve the task", "held for review"],
        "in-progress",
    );
    fx.assert_status(&task, InProgress, "settlement preserves in-progress");
    fx.clear_unmet_criteria(&task);
    assert_eq!(fx.settle_one(&task).pr_number, 721);
}

fn an_unmet_criteria_report_keeps_a_merged_blocked_task_blocked_with_a_usable_remedy() {
    let partial = partial_criterion_report().to_string();
    let (fx, task) = merged_task("Blocked with a shortfall", Blocked, 702, None, &partial);
    let err = unmet_blocked(&fx, &task, "blocked active report");
    has_none(&err, &["approve the task"], "approval refused from blocked");
    assert!(err.contains("--status in-progress"), "{err}");
    cli_upd(&fx, &task, json!({"status": "in-progress"})).expect("authored plan admits the move");
    fx.assert_status(&task, InProgress, "moved back to work");
    let held = fx.settle_err(&task, "report stays active after moving back to work");
    assert!(held.contains("criterion 2 partial"), "{held}");
    clear_and_settle(
        &fx,
        &task,
        702,
        "cleared report settles after returning to work",
    );
}

fn blocked_task_without_authored_plan_recovers_via_remedy() {
    let partial = partial_criterion_report().to_string();
    for (idx, missing) in ["", "To be authored by executing agent at start time."]
        .into_iter()
        .enumerate()
    {
        let pr = 720 + idx as u64;
        let (fx, task) = merged_task("Blocked missing plan", Blocked, pr, None, &partial);
        set_plan(&fx, &task, missing);
        let err = unmet_blocked(&fx, &task, "blocked without plan");
        let rem = format!("orbit task update {task} --status in-progress --plan");
        has_all(&err, &[&rem, "execution plan"], "missing plan remedy");
        assert_bare_ip_refused(&fx, &task);
        cli_upd(
            &fx,
            &task,
            json!({"status": "in-progress", "plan": "Finish criterion 2"}),
        )
        .expect("advertised --status in-progress --plan succeeds");
        fx.assert_status(&task, InProgress, "moved to in-progress");
        cli_upd(&fx, &task, json!({"plan": ""})).expect("clearing plan leaves report active");
        let held = fx.settle_err(&task, "report stays active after clearing plan");
        assert!(held.contains("criterion 2 partial"), "{held}");
        clear_and_settle(&fx, &task, pr, "eligible clearing handoff settles to done");
    }
}

#[cfg(unix)]
fn setup_merged_pr_publication(
    index: usize,
    pr: u64,
    missing_plan: &str,
) -> (Fixture, orbit_common::test_env::ScopedEnv, String) {
    use std::fs::{create_dir_all, set_permissions, write};
    use std::os::unix::fs::PermissionsExt;

    const CFG: &str = "[crews.fixture]\nprovider = \"codex\"\nmodel = \"fixture-model\"\n\
        backend = \"cli\"\n[workflow]\ndefault_crew = \"fixture\"\nbase_branch = \"main\"\n";
    let mut fx = Fixture::with_config(CFG);
    let root = fx._root.path().to_path_buf();
    let repo = fx.runtime.base().paths().repo_root.clone();
    let remote = root.join("origin.git");
    create_dir_all(&remote).unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| settlement_git(dir, args);
    let url = "https://github.com/owner/repository.git";
    let instead = format!("url.{}.insteadOf", remote.display());
    git(&remote, &["init", "--bare", "-q"]);
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["remote", "add", "origin", url],
        &["config", &instead, url],
        &["add", "shared.txt"],
        &["commit", "-qm", "base"],
    ] {
        git(&repo, args);
    }
    let base_sha = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["push", "-q", "-u", "origin", "main"]);

    let pr_url = format!("https://github.com/owner/repository/pull/{pr}");
    let params = task::TaskAddParams {
        title: format!("Blocked without plan {index}"),
        description: "Stopped native publication with merged PR and shortfall".into(),
        acceptance_criteria: vec![
            "First criterion met.".into(),
            "Second criterion needs follow-up.".into(),
        ],
        plan: "Initial plan".into(),
        context_files: vec!["file:shared.txt".into()],
        crew: Some("fixture".into()),
        status: Some(Blocked),
        external_refs: vec![ExternalRef {
            system: "github-pr".into(),
            id: pr.to_string(),
            url: Some(pr_url.clone()),
        }],
        ..Default::default()
    };
    let task = task::add_task(&fx.runtime, params).unwrap().id;
    let br = format!("orbit/{task}-47642870");
    git(&repo, &["checkout", "-qb", &br]);
    write(repo.join("shared.txt"), "candidate\n").unwrap();
    for args in [&["add", "shared.txt"][..], &["commit", "-qm", "candidate"]] {
        git(&repo, args);
    }
    let head = git(&repo, &["rev-parse", "HEAD"]);
    for args in [
        &["push", "-q", "-u", "origin", &br][..],
        &["checkout", "-q", "main"],
    ] {
        git(&repo, args);
    }

    let answer = root.join("pr.json");
    let pr_json = json!({
        "number": pr, "state": "MERGED", "headRefName": br, "headRefOid": head,
        "baseRefName": "main", "url": pr_url, "autoMergeRequest": null,
        "mergedAt": "2026-12-08T00:00:00Z", "mergeCommit": {"oid": MERGE_COMMIT},
        "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "statusCheckRollup": [],
        "reviewDecision": "", "isDraft": false,
    });
    write(&answer, pr_json.to_string()).unwrap();
    let bin = root.join("bin");
    create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    write(
        &gh,
        format!(
            "#!/bin/sh\n[ \"$1 $2 $3\" = \"pr view {pr}\" ] || exit 99\ncat '{}'\n",
            answer.display()
        ),
    )
    .unwrap();
    set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let env = orbit_common::test_env::scoped([
        ("PATH", Some(path.to_str().unwrap())),
        ("ORBIT_OPERATOR", Some("1")),
    ]);
    fx.runtime = orbit_core::test_support::with_runtime_env(
        fx.runtime.clone(),
        orbit_common::Env::capture(),
    );

    let host = EngineHost::new(&fx.runtime);
    let inp = Some(json!({"task_ids": [task], "completion": "done", "auto_fix": true}));
    let mut src = host
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), inp, None)
        .unwrap();
    let mut st = PipelineState::new(
        src.run_id.clone(),
        src.job_id.clone(),
        src.input.clone().unwrap(),
    );
    let run_id = src.run_id.clone();
    let step = |idx, tt, tid, state, fin, err: Option<(String, String)>| {
        let ok = err.is_none();
        let (error_code, error_message) =
            err.map_or((None, None), |(code, msg)| (Some(code), Some(msg)));
        let params = JobRunStepParams {
            step_index: idx,
            target_type: tt,
            target_id: tid,
            state,
            started_at: src.created_at,
            finished_at: fin,
            duration_ms: ok.then_some(1),
            exit_code: ok.then_some(0),
            lock_wait_ms: None,
            agent_response_json: None,
            error_code,
            error_message,
        };
        host.complete_job_run_step(&run_id, &params).unwrap();
    };
    let br_out = |phase: &str, extra: Value| {
        let mut obj = json!({
            "phase": phase, "base": "main", "base_ref": "origin/main",
            "base_sha": base_sha, "head": br,
        });
        obj.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        obj
    };
    let steps = [
        (
            "worktree",
            json!({"head_ref": br, "base_sha": base_sha, "job_run_id": run_id}),
        ),
        (
            "commit",
            json!({
                "phase": "commit", "decision": "performed", "committed": true,
                "task_id": task, "job_run_id": run_id, "base_sha": base_sha, "commit_sha": head,
            }),
        ),
        (
            "prepare_branch",
            br_out(
                "prepare",
                json!({"head_sha": head, "remote_sha": null, "sync_required": true}),
            ),
        ),
        (
            "sync_base",
            br_out(
                "rebase",
                json!({
                    "head_sha_before": head, "head_sha": head,
                    "rewritten": false, "remote_sha_before": null,
                }),
            ),
        ),
        (
            "push",
            json!({"phase": "push", "local_sha": head, "branch": br, "remote_sha_before": null}),
        ),
        (
            "pr_open",
            br_out(
                "pr_open",
                json!({"pr_number": pr.to_string(), "pr_url": pr_url}),
            ),
        ),
    ];
    for (idx, (id, out)) in steps.into_iter().enumerate() {
        st.record_step(idx as u32, JobRunState::Success, Some(out.clone()), None);
        st.record_pipeline_output(id, out);
        step(
            idx,
            JobTargetType::Activity,
            id.into(),
            JobRunState::Success,
            Utc::now(),
            None,
        );
    }
    src.state = JobRunState::Held;
    src.finished_at = Some(Utc::now());
    let code = DeliveryRefusal::CheckEvidenceInconclusive
        .error_code()
        .to_string();
    step(
        6,
        JobTargetType::Job,
        src.job_id.clone(),
        JobRunState::Held,
        src.finished_at.unwrap(),
        Some((code, "held".into())),
    );
    st.compact_for_terminal(JobRunState::Held);
    fx.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run()
                .put(&fx.runtime.base().workspace_id().unwrap(), &src, None)
        })
        .unwrap();
    orbit_core::app::run::write_run_state(fx.runtime.stored(), &run_id, &st).unwrap();
    host.apply_task_automation_update(
        &task,
        TaskAutomationUpdate {
            job_run_id: Some(run_id.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    set_plan(&fx, &task, missing_plan);
    let mut merged = FakeForge::merged(
        pr,
        br,
        format!("Delivers {task}.\n\nOrbit run {run_id}"),
        BOT,
        "main",
    );
    (merged.head_sha, merged.url) = (head, pr_url);
    fx.forge.0.lock().unwrap().recent.push(merged);
    fx.report_partial_criterion(&task);
    (fx, env, task)
}

#[cfg(unix)]
fn blocked_task_without_plan_and_merged_pr_recovers_via_remedy() {
    for (idx, missing) in ["", "To be authored by executing agent at start time."]
        .into_iter()
        .enumerate()
    {
        let pr = 703 + idx as u64;
        let (fx, _env, task) = setup_merged_pr_publication(idx, pr, missing);
        let err = unmet_blocked(&fx, &task, "held blocked task without plan and merged PR");
        has_none(&err, &["approve"], "blocked missing plan + merged PR");
        let plan_rem = format!("orbit task update {task} --status in-progress --plan");
        let disc_rem = format!("orbit task update {task} --status backlog --discard-candidate");
        has_all(&err, &[&plan_rem, "execution plan"], "missing plan remedy");
        has_all(&err, &[&disc_rem, "merged"], "merged PR remedy");
        assert_bare_ip_refused(&fx, &task);
        let bare_bl = cli_upd(&fx, &task, json!({"status": "backlog"}))
            .expect_err("bare backlog refuses")
            .to_string();
        assert!(
            bare_bl.contains("settle-merged") || bare_bl.contains("--discard-candidate"),
            "{bare_bl}"
        );
        fx.assert_status(&task, Blocked, "bare backlog keeps blocked");
        let held_case = if idx == 0 {
            cli_upd(
                &fx,
                &task,
                json!({"status": "in-progress", "plan": "Complete criterion 2 docs"}),
            )
            .expect("plan move");
            fx.assert_status(&task, InProgress, "moved to in-progress");
            cli_upd(&fx, &task, json!({"plan": ""}))
                .expect("clearing plan succeeds while report remains");
            "report persists after clearing plan"
        } else {
            cli_upd(
                &fx,
                &task,
                json!({"status": "backlog", TASK_CLI_OPTIONS_PARAM: {"discard_candidate": true}}),
            )
            .expect("discard move");
            fx.assert_status(&task, TaskStatus::Backlog, "moved to backlog");
            cli_upd(
                &fx,
                &task,
                json!({"status": "in-progress", "plan": "Re-implement criterion 2"}),
            )
            .expect("backlog -> in-progress");
            "report persists across backlog discard"
        };
        assert!(
            fx.settle_err(&task, held_case)
                .contains("criterion 2 partial"),
            "{held_case}"
        );
        cli_upd(&fx, &task, json!({"status": "review"})).expect("move to review");
        has_all(
            &fx.settle_err(&task, "review hold"),
            &["held for review", "criterion 2 partial"],
            "review hold",
        );
        clear_and_settle(&fx, &task, pr, "eligible clearing handoff settles to done");
    }
}

fn an_unreadable_unmet_criteria_report_on_an_unclaimed_blocked_task_holds_fail_closed() {
    let (fx, task) = merged_task("Blocked unreadable report", Blocked, 712, None, "not json");
    let err = fx.settle_err(&task, "blocked unreadable report");
    has_all(
        &err,
        &["held for review", "unreadable"],
        "blocked unreadable",
    );
    has_none(
        &err,
        &["orbit task update", "approve", "recover-claim"],
        "unreadable unclaimed prints reason only",
    );
    fx.assert_status(&task, Blocked, "settlement leaves it blocked");
    assert!(
        task::approve_task(&fx.runtime, &task, None, None).is_err(),
        "review-only guard"
    );
}

fn an_unreadable_unmet_criteria_report_holds_settlement_fail_closed() {
    let (fx, task) = merged_task("Unreadable report", Review, 711, Some("done"), "not json");
    assert_unmet_hold_everywhere(&fx, &task, "unreadable", "unreadable report");
    fx.clear_unmet_criteria(&task);
    fx.report_unmet_criteria(&task, "{\"run_id\":\"r\"}");
    assert_unmet_hold_everywhere(&fx, &task, "unreadable", "newest unreadable");
}

fn a_revoked_handoff_with_an_unmet_criteria_report_settles_only_once_cleared() {
    // Earlier report precedes claim bind; an all-met handoff clears any earlier report.
    let reports = [
        (None, Some(partial_criterion()), Some("criterion 2 partial")),
        (
            Some(partial_criterion_report().to_string()),
            Some(vec![]),
            None,
        ),
        (Some("not json".to_string()), Some(vec![]), None),
        (
            Some(json!({"run_id": "jrun-later", "criteria": []}).to_string()),
            Some(vec![]),
            None,
        ),
        (
            Some(partial_criterion_report().to_string()),
            None,
            Some("criterion 2 partial"),
        ),
        (Some("not json".to_string()), None, Some("unreadable")),
    ];
    for (idx, (earlier, carried, held)) in reports.into_iter().enumerate() {
        let fx = Fixture::new();
        let pr = 4931 + idx as u64;
        *fx.report_before_claim.borrow_mut() = earlier;
        *fx.handoff_unmet_criteria.borrow_mut() = carried;
        let handoff = fx.handed_off(pr, Authority::Revoked);
        let task = handoff.task.as_str();
        fx.merge(pr, task, "alice", LANDING);
        match held {
            Some(expected) => {
                let err = fx.settle_err(task, "revoked handoff");
                has_none(
                    &err.to_ascii_lowercase(),
                    &["approve"],
                    "revoked handoff hold",
                );
                let rec = format!(
                    "orbit task recover-claim {} --phase handed_off --status",
                    handoff.claim_id
                );
                assert!(err.contains(&rec), "must suggest claim recovery: {err}");
                assert!(
                    task::approve_task(&fx.runtime, task, None, None).is_err(),
                    "approval fails under claim"
                );
                assert_unmet_hold_everywhere(&fx, task, expected, "revoked handoff");
                fx.assert_phase(
                    &handoff.claim_id,
                    HandedOff,
                    "claim stays handed off while held",
                );
            }
            None => {
                assert_eq!(fx.settle_one(task).pr_number, pr);
                fx.assert_done(task, "cleared report settles revoked handoff");
            }
        }
    }
}

/// For a claimed shortfall that no merge can discharge, settlement refuses the
/// merge and names the claim recovery, and that recovery accepts the shortfall.
fn a_claimed_shortfall_is_accepted_by_its_claim_recovery_not_refused_by_the_merge_path() {
    // A partial with no `owed_to` cannot be discharged by a merge: settlement
    // refuses it and names the claim recovery, which must accept it.
    let fx = Fixture::new();
    *fx.handoff_unmet_criteria.borrow_mut() = Some(partial_criterion());
    let handoff = fx.handed_off(4971, Authority::Revoked);
    let task = handoff.task.as_str();
    fx.merge(4971, task, "alice", LANDING);
    let msg = fx.settle_err(task, "a merge cannot discharge the held partial");
    has_all(
        &msg,
        &["held for review", "criterion 2 partial", "recover-claim"],
        "non-dischargeable hold",
    );
    // The refusal names the claim recovery that accepts the shortfall; the
    // attention item's first step for this claimed hold is that command
    // (`attention_observation` seeds this state and asserts it, since a live
    // claim refuses the history writes that would record the hold here).
    assert!(
        msg.contains(&handoff.claim_id),
        "refusal names the claim: {msg}"
    );
    let out = recover_claim_as_operator(
        &fx.runtime,
        &handoff.claim_id,
        "handed_off",
        Done,
        "operator",
        "accept the criterion 2 shortfall",
        ("operator-recover", "accept-shortfall"),
    )
    .expect("the named recover-claim accepts the shortfall");
    assert_eq!(out["task_status"], "done", "{out}");
    fx.assert_done(task, "the named step accepted the shortfall");
}

/// A merge could discharge a `partial` owed to it, but revoked authority
/// observes no post-handoff evidence: settlement refuses the merge, so
/// attention must not send the operator there first.
fn a_revoked_handoff_owing_a_partial_to_the_merge_names_claim_recovery_first() {
    let fx = Fixture::new();
    let mut report = partial_criterion_report();
    report["criteria"][0]["owed_to"] = json!("merged");
    *fx.report_before_claim.borrow_mut() = Some(report.to_string());
    fx.hold_report_before_claim.set(true);
    // The handoff carries no report of its own, so the held one stays current.
    *fx.handoff_unmet_criteria.borrow_mut() = None;
    let handoff = fx.handed_off(4972, Authority::Revoked);
    let task = handoff.task.as_str();
    fx.merge(4972, task, "alice", LANDING);
    let refusal = fx.settle_err(task, "revoked authority discharges nothing");
    has_all(
        &refusal,
        &["held for review", "criterion 2 partial", "recover-claim"],
        "revoked merged-owed hold",
    );

    let resp = dispatch_tool(
        &fx.runtime,
        "orbit.attention",
        json!({"kind": "review_waiting", "task": task}),
        None,
        None,
        ToolEntryPoint::Mcp,
        ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        },
    )
    .unwrap()
    .value;
    let item = &resp["items"][0];
    assert_eq!(
        item["detail"]["waiting_on"], "unmet_criteria_held",
        "{resp}"
    );
    let next = &item["next"];
    let ws = fx.runtime.base().workspace_id().unwrap();
    assert_eq!(
        next["command"],
        format!(
            "orbit --workspace '{ws}' task recover-claim {} --phase handed_off --status done --reason '<reason>' --request '<key>'",
            handoff.claim_id
        ),
        "{resp}"
    );
    assert_eq!(next["tool"], "orbit.task.recover", "{resp}");
    assert_eq!(next["input"]["action"], "recover_claim", "{resp}");
    assert_eq!(next["also"][0]["tool"], "orbit.task.show", "{resp}");
    assert!(!next.to_string().contains("settle-merged"), "{resp}");

    recover_claim_as_operator(
        &fx.runtime,
        &handoff.claim_id,
        "handed_off",
        Done,
        "operator",
        "accept the shortfall on the merged pull request",
        ("operator-recover", "accept-merged-owed"),
    )
    .expect("the named recover-claim accepts the shortfall");
    fx.assert_done(task, "the named step accepted the shortfall");
}

fn a_revoked_handoff_held_for_unmet_criteria_recovers_through_the_suggested_claim_command() {
    let query_review_waiting = |fx: &Fixture, task: &str| -> Value {
        let sess = ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        };
        let resp = dispatch_tool(
            &fx.runtime,
            "orbit.attention",
            json!({"kind": "review_waiting", "task": task}),
            None,
            None,
            ToolEntryPoint::Mcp,
            sess,
        )
        .unwrap()
        .value;
        assert_eq!(resp["degraded"], json!([]), "{resp}");
        let items = resp["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{resp}");
        items[0].clone()
    };
    let record_landing_completion_hold = |fx: &Fixture, handoff: &Handoff| {
        let operator = ClaimInvocation::trusted_operator(
            handoff.task.clone(),
            handoff.claim_id.clone(),
            "operator".into(),
        );
        mutate(
            fx,
            &operator,
            "dispatch-hold",
            ClaimMutation::DispatchLanding {
                handoff_id: handoff.handoff_id.clone(),
                job_run_id: None,
            },
        )
        .unwrap();
        let entry = TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
            .with_decision(Some(TaskDecision::CompletionHeld(CompletionHold {
                rule: "guarded".into(),
                field: CompletionHoldField::Paths,
                pattern: "delivery.txt".into(),
                matched: "delivery.txt".into(),
                matched_task_id: None,
                run_id: "jrun-held".into(),
            })));
        mutate(
            fx,
            &operator,
            "record-hold",
            ClaimMutation::RecordLandingCompletionHold {
                handoff_id: handoff.handoff_id.clone(),
                history: entry,
                comment: "held for review".into(),
            },
        )
        .unwrap();
        mutate(
            fx,
            &operator,
            "stop-hold",
            ClaimMutation::StopLanding {
                handoff_id: handoff.handoff_id.clone(),
                reason: "held by completion.hold".into(),
                disposition: orbit_store::contract::LandingStopDisposition::Hold,
            },
        )
        .unwrap();
    };

    for (idx, target) in [Done, Blocked].into_iter().enumerate() {
        let fx = Fixture::new();
        let pr = 4961 + idx as u64;
        *fx.handoff_unmet_criteria.borrow_mut() = Some(partial_criterion());
        let handoff = fx.handed_off(pr, Authority::Revoked);
        let task = handoff.task.as_str();
        fx.merge(pr, task, "alice", LANDING);
        let msg = fx.settle_err(task, "revoked handoff with unmet criteria");
        let rec = format!(
            "orbit task recover-claim {} --phase handed_off --status done --reason <reason> --request <key>",
            handoff.claim_id
        );
        has_all(
            &msg,
            &["held for review", "criterion 2 partial", &rec],
            "revoked held",
        );
        has_none(&msg.to_ascii_lowercase(), &["approve"], "revoked held");
        let app_err = task::approve_task(&fx.runtime, task, None, None)
            .expect_err("approval refuses")
            .to_string();
        assert!(app_err.contains("active execution claim"), "{app_err}");
        review_handed_off(&fx, &handoff, "refusals leave claim and review intact");
        let out = recover_claim_as_operator(
            &fx.runtime,
            &handoff.claim_id,
            "handed_off",
            target,
            "operator",
            "operator disposition for held delivery",
            ("operator-recover", &format!("recover-held-{idx}")),
        )
        .expect("suggested recover-claim remedy succeeds");
        let target_s = target.to_string();
        assert_eq!(
            (out["phase"].as_str(), out["task_status"].as_str()),
            (Some("revoked"), Some(target_s.as_str())),
            "{out}"
        );
        fx.assert_phase(&handoff.claim_id, PhaseRevoked, "recovered");
        fx.assert_status(task, target, "recovered target status");
    }

    // Completion hold on an open PR handed-off claim sends the operator to the
    // pull request. Orbit refuses settle-merged and recovery to done until it
    // is merged, so neither is named.
    let pr_fx = Fixture::new();
    let pr_handoff = pr_fx.handed_off(4964, Authority::Authorized);
    record_landing_completion_hold(&pr_fx, &pr_handoff);
    let pr_item = query_review_waiting(&pr_fx, &pr_handoff.task);
    assert_eq!(pr_item["detail"]["waiting_on"], "completion_hold");
    assert_eq!(
        pr_item["next"]["summary"], "Review it, then merge it on GitHub.",
        "{pr_item}"
    );
    assert_eq!(pr_item["next"]["command"], "", "{pr_item}");
    assert!(pr_item["next"].get("tool").is_none(), "{pr_item}");
    let pr_next = pr_item["next"].to_string();
    for refused in ["settle-merged", "recover-claim"] {
        assert!(!pr_next.contains(refused), "{refused}: {pr_item}");
    }

    // A local-candidate completion hold names recover-claim as its action.
    let local_fx = Fixture::new();
    let local_handoff = local_fx.handed_off_with_delivery(
        4965,
        Authority::Authorized,
        HandoffDelivery::LocalCandidate,
    );
    record_landing_completion_hold(&local_fx, &local_handoff);
    let local_ws = local_fx.runtime.base().workspace_id().unwrap();
    let local_item = query_review_waiting(&local_fx, &local_handoff.task);
    assert_eq!(local_item["detail"]["waiting_on"], "completion_hold");
    assert_eq!(
        local_item["next"]["command"],
        format!(
            "orbit --workspace '{local_ws}' task recover-claim {} --phase handed_off --status done --reason '<reason>' --request '<key>'",
            local_handoff.claim_id
        ),
        "{local_item}"
    );
    assert_eq!(
        local_item["next"]["tool"], "orbit.task.recover",
        "{local_item}"
    );
    assert_eq!(
        local_item["next"]["needs"],
        json!(["reason", "request_key"]),
        "{local_item}"
    );
}

fn approving_a_task_held_for_unmet_criteria_reaches_done() {
    let fx = Fixture::new();
    let task = fx.add_task("Accepted shortfall", Review, &[]);
    fx.report_partial_criterion(&task);
    append_history(
        &fx,
        &task,
        UNMET_CRITERIA_HELD_EVENT,
        "held for review: criterion 2 partial".into(),
    );
    let sess = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    let ws = fx.runtime.base().workspace_id().unwrap();
    let resp = dispatch_tool(
        &fx.runtime,
        "orbit.attention",
        json!({"kind": "review_waiting", "task": task}),
        None,
        None,
        ToolEntryPoint::Mcp,
        sess,
    )
    .unwrap()
    .value;
    let item = &resp["items"][0];
    assert_eq!(
        item["detail"]["waiting_on"], "unmet_criteria_held",
        "{resp}"
    );
    assert_eq!(
        item["next"]["command"],
        format!("orbit --workspace '{ws}' task update {task} --approve"),
        "{resp}"
    );
    task::approve_task(&fx.runtime, &task, None, None).expect("approval releases the hold");
    fx.assert_done(&task, "operator approval");
}

fn merged_card_attention_items_name_their_pull_request_page() {
    let query = |fx: &Fixture, kind: &str, task: &str| {
        dispatch_tool(
            &fx.runtime,
            "orbit.attention",
            json!({"kind": kind, "task": task}),
            None,
            None,
            ToolEntryPoint::Mcp,
            ToolSessionContext {
                effective_capabilities: [McpCapability::Operator].into(),
                ..Default::default()
            },
        )
        .unwrap()
        .value
    };
    let attach_refs = |fx: &Fixture, task: &str, refs: Vec<ExternalRef>| {
        EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                task,
                TaskAutomationUpdate {
                    external_refs: refs,
                    ..Default::default()
                },
            )
            .unwrap();
    };
    let record_refusal = |fx: &Fixture, task: &str, pull_request: u64| {
        let refusal = task::MergeSettlementRefusal {
            code: task::MergeSettlementRefusalCode::UnmetCriteriaHeld,
            pull_request,
            head_sha: LAND_HEAD.into(),
            merge_commit: Some(MERGE_COMMIT.into()),
            reason: format!("PR #{pull_request} held for review: criterion 2 partial"),
        };
        append_history(
            fx,
            task,
            task::MERGE_SETTLEMENT_REFUSED_EVENT,
            serde_json::to_string(&refusal).unwrap(),
        );
    };

    // Case 1: merge_settlement_refused populates pr_url for its own PR number
    // and ignores a later non-PR external ref sharing the same numeric ID.
    let fx = Fixture::new();
    let matched = fx.add_task("Refused with PR URL", Review, &[]);
    attach_refs(
        &fx,
        &matched,
        vec![
            ExternalRef::try_new(
                "github-pr".into(),
                "811".into(),
                Some("https://forge.example/pull/811".into()),
            )
            .unwrap(),
            ExternalRef::try_new(
                "github-issue".into(),
                "811".into(),
                Some("https://forge.example/issues/811".into()),
            )
            .unwrap(),
        ],
    );
    record_refusal(&fx, &matched, 811);
    let resp = query(&fx, "merge_settlement_refused", &matched);
    let item = &resp["items"][0];
    assert_eq!(item["refs"]["pr_number"], "811", "{resp}");
    assert_eq!(
        item["refs"]["pr_url"], "https://forge.example/pull/811",
        "{resp}"
    );

    // Case 2: merge_settlement_refused preserves the refusal's PR number and
    // omits pr_url when only a different PR or a non-PR ref has a URL.
    let mismatched = fx.add_task("Refused with other PR URL", Review, &[]);
    attach_refs(
        &fx,
        &mismatched,
        vec![
            ExternalRef::try_new(
                "github-issue".into(),
                "811".into(),
                Some("https://forge.example/issues/811".into()),
            )
            .unwrap(),
            ExternalRef::try_new(
                "github-pr".into(),
                "999".into(),
                Some("https://forge.example/pull/999".into()),
            )
            .unwrap(),
        ],
    );
    record_refusal(&fx, &mismatched, 811);
    let resp = query(&fx, "merge_settlement_refused", &mismatched);
    let item = &resp["items"][0];
    assert_eq!(item["refs"]["pr_number"], "811", "{resp}");
    assert_eq!(item["refs"]["pr_url"], Value::Null, "{resp}");

    // Case 3: unmet_criteria_held populates both pr_number and pr_url, ignoring
    // a non-PR ref sharing the same numeric ID.
    let held = fx.add_task("Held with PR URL", Review, &[]);
    fx.report_partial_criterion(&held);
    attach_refs(
        &fx,
        &held,
        vec![
            ExternalRef::try_new(
                "github-pr".into(),
                "812".into(),
                Some("https://forge.example/pull/812".into()),
            )
            .unwrap(),
            ExternalRef::try_new(
                "github-issue".into(),
                "812".into(),
                Some("https://forge.example/issues/812".into()),
            )
            .unwrap(),
        ],
    );
    append_history(
        &fx,
        &held,
        UNMET_CRITERIA_HELD_EVENT,
        "held for review: criterion 2 partial".into(),
    );
    let resp = query(&fx, "review_waiting", &held);
    let item = &resp["items"][0];
    assert_eq!(
        item["detail"]["waiting_on"], "unmet_criteria_held",
        "{resp}"
    );
    assert_eq!(item["refs"]["pr_number"], "812", "{resp}");
    assert_eq!(
        item["refs"]["pr_url"], "https://forge.example/pull/812",
        "{resp}"
    );

    // Case 4: unmet_criteria_held omits non-http/https URLs while keeping pr_number.
    let unsafe_url = fx.add_task("Held with unsafe URL", Review, &[]);
    fx.report_partial_criterion(&unsafe_url);
    attach_refs(
        &fx,
        &unsafe_url,
        vec![
            ExternalRef::try_new(
                "github-pr".into(),
                "813".into(),
                Some("javascript:alert(1)".into()),
            )
            .unwrap(),
        ],
    );
    append_history(
        &fx,
        &unsafe_url,
        UNMET_CRITERIA_HELD_EVENT,
        "held for review: criterion 2 partial".into(),
    );
    let resp = query(&fx, "review_waiting", &unsafe_url);
    let item = &resp["items"][0];
    assert_eq!(
        item["detail"]["waiting_on"], "unmet_criteria_held",
        "{resp}"
    );
    assert_eq!(item["refs"]["pr_number"], "813", "{resp}");
    assert_eq!(item["refs"]["pr_url"], Value::Null, "{resp}");
}

fn clock_tick_forge_failure_does_not_fail_the_tick() {
    let fx = Fixture::new();
    let task = fx.add_task("Tick forge down", Blocked, &[621]);
    fx.merge(621, &task, BOT, &fx.base.clone());
    fx.set_forge_down(true);
    tick_empty(&fx, false, "forge down");
    fx.assert_status(&task, Blocked, "forge down stays blocked");
    fx.set_forge_down(false);
    assert_eq!(
        tick(&fx, false, false).external_merge_settlements.len(),
        1,
        "forge recovered"
    );
    fx.assert_done(&task, "forge recovered done");
}

fn stopped_handoff_settles_a_deleted_branch_after_two_operator_updates() {
    const CFG: &str =
        "[workflow]\nbase_branch = \"release-landing\"\ndistributed_completion = \"done\"\n";
    for foreign in [false, true] {
        let fx = Fixture::with_config(CFG);
        let handoff = fx.handed_off(4938, Authority::Stopped);
        let repo = fx.runtime.base().paths().repo_root.clone();
        let acc = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id).unwrap();
        let cand = &acc.handoff.candidate;
        let remote = fx._root.path().join("remote.git");
        let rstr = remote.to_str().unwrap().to_string();
        settlement_git(&repo, &["clone", "-q", "--bare", ".", &rstr]);
        let mut head = cand.candidate.commit.clone();
        for update in 1..=2 {
            let base = commit_tree(
                &remote,
                &tree_of(&remote, LANDING),
                &[LANDING],
                &format!("base update {update}"),
            );
            update_ref(&remote, &format!("refs/heads/{LANDING}"), &base);
            let tree = settlement_git(&remote, &["merge-tree", "--write-tree", &head, &base]);
            head = commit_tree(&remote, &tree, &[&head, &base], "operator base update");
        }
        if foreign {
            head = commit_tree(
                &remote,
                &tree_of(&remote, &head),
                &[&head],
                "foreign source commit",
            );
        }
        let merge = commit_tree(
            &remote,
            &tree_of(&remote, &head),
            &[LANDING],
            "external squash merge",
        );
        update_ref(&remote, &format!("refs/heads/{LANDING}"), &merge);
        update_ref(&remote, "refs/pull/4938/head", &head);
        settlement_git(
            &remote,
            &[
                "update-ref",
                "-d",
                &format!("refs/heads/{}", cand.source_branch),
            ],
        );
        settlement_git(&repo, &["remote", "add", "origin", &rstr]);
        let absent = crate::git_test_support::command()
            .args(["cat-file", "-e", &head])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            !absent.status.success(),
            "updated PR head starts outside owner checkout"
        );
        fx.merge(4938, &handoff.task, "alice", LANDING);
        {
            let mut st = fx.forge.0.lock().unwrap();
            (st.recent[0].head_sha, st.recent[0].merge_commit) = (head.clone(), merge.clone());
        }
        if foreign {
            use orbit_types::telemetry::AuditEventStatus;
            use orbit_types::telemetry::incident::{FailureClass, classify_failure};

            let (result, sweep_codes) = capture_sweep_refusal_codes(|| fx.settle_all());
            assert!(result.is_empty(), "foreign: settles nothing");
            assert_eq!(
                sweep_codes,
                vec![(
                    handoff.task.clone(),
                    task::MergeSettlementRefusalCode::UnverifiedMergedHead
                        .as_str()
                        .to_string(),
                )],
                "sweep must still classify a proven mismatch as UnverifiedMergedHead"
            );

            let err = task::settle_externally_merged_task(&fx.runtime, &handoff.task)
                .expect_err("foreign refuses");
            let error = err.to_string();
            assert!(
                matches!(err, OrbitError::InvalidInput(_)),
                "proven mismatch must return a typed input refusal: {err:?}"
            );
            assert_eq!(
                classify_failure(
                    "task settle-merged",
                    AuditEventStatus::Failure,
                    Some(&error),
                ),
                FailureClass::Expected,
                "proven mismatch must classify as Expected: {error}"
            );
            assert_eq!(
                error.matches("execution failed:").count(),
                0,
                "typed refusal should not carry execution failed: {error}"
            );
            has_all(
                &error,
                &[
                    "reconcile_review is required",
                    "is not a two-parent base merge of candidate",
                ],
                "foreign refusal names mismatch and recovery",
            );
            review_handed_off(&fx, &handoff, "foreign stays review and handed off");
            // Replay real refusal on an unclaimed review task to exercise the
            // public attention projection (an active handed_off claim blocks
            // unscoped history writes until ORB-40319 lands).
            let att = fx.add_task("Refusal projection", Review, &[]);
            let refusal = task::MergeSettlementRefusal {
                code: task::MergeSettlementRefusalCode::UnverifiedMergedHead,
                pull_request: 4938,
                head_sha: head,
                merge_commit: Some(merge),
                reason: error,
            };
            append_history(
                &fx,
                &att,
                task::MERGE_SETTLEMENT_REFUSED_EVENT,
                serde_json::to_string(&refusal).unwrap(),
            );
            let sess = ToolSessionContext {
                effective_capabilities: [McpCapability::Operator].into(),
                ..Default::default()
            };
            let args = json!({"kind": "merge_settlement_refused", "task": att});
            let resp = dispatch_tool(
                &fx.runtime,
                "orbit.attention",
                args,
                None,
                None,
                ToolEntryPoint::Mcp,
                sess,
            )
            .unwrap()
            .value;
            assert_eq!(resp["degraded"], json!([]));
            let item = &resp["items"][0];
            assert_eq!(item["detail"]["code"], "unverified_merged_head", "{resp}");
            let next = item["next"]["command"].as_str().unwrap();
            assert!(
                next.contains(&format!("task reconcile-review inspect {att}")),
                "{item}"
            );
            assert!(
                item["next"]["also"].as_array().unwrap().iter().all(|alt| {
                    let cmd = alt["command"].as_str().unwrap_or_default();
                    !cmd.contains("--approve") && !cmd.contains("settle-merged")
                }),
                "{item}"
            );
        } else {
            let result = fx.settle_all();
            assert_eq!(result.len(), 1, "stopped settles one");
            fx.assert_done(&handoff.task, "stopped done");
            fx.assert_phase(&handoff.claim_id, Landed, "stopped landed");
            assert_eq!(
                landing::landing_attempts(fx.runtime.stored()).unwrap()[0].state,
                LandingAttemptState::Merged
            );
            assert_eq!(
                landing_start_requests(fx.runtime.stored()).unwrap()[0].state,
                LandingStartState::Completed
            );
            let entry = check_evidence(
                &fx,
                &handoff.task,
                4938,
                LANDING,
                &merge,
                "stopped verified-head",
            );
            let suffix = format!(
                " outside Orbit; verified accepted candidate plus base merges at head {head}"
            );
            assert!(
                entry
                    .note
                    .as_deref()
                    .expect("stopped note")
                    .ends_with(&suffix),
                "suffix: {:?}",
                entry.note
            );
            let legacy = TaskHistoryEntry {
                decision: None,
                ..entry
            };
            let want = ExternalMergeSettlementEvidence {
                pr_number: 4938,
                base_branch: LANDING.into(),
                merge_commit: merge,
            };
            assert_eq!(
                ExternalMergeSettlementEvidence::from_history_entry(&legacy),
                Some(want),
                "legacy reader"
            );
        }
    }
}

/// Capture `(task_id, code)` pairs logged by `orbit.core.external_merge`
/// refusal warnings during a sweep.
fn capture_sweep_refusal_codes<T>(run: impl FnOnce() -> T) -> (T, Vec<(String, String)>) {
    use std::sync::{Arc, Mutex};
    use tracing::field::{Field, Visit};
    use tracing_subscriber::layer::{Context, Layer};
    use tracing_subscriber::prelude::*;

    #[derive(Default)]
    struct Fields {
        task_id: Option<String>,
        code: Option<String>,
    }

    impl Visit for Fields {
        fn record_str(&mut self, field: &Field, value: &str) {
            match field.name() {
                "task_id" => self.task_id = Some(value.to_string()),
                "code" => self.code = Some(value.to_string()),
                _ => {}
            }
        }

        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            let rendered = format!("{value:?}");
            let trimmed = rendered.trim_matches('"');
            match field.name() {
                "task_id" if self.task_id.is_none() => self.task_id = Some(trimmed.to_string()),
                "code" if self.code.is_none() => self.code = Some(trimmed.to_string()),
                _ => {}
            }
        }
    }

    struct Capture(Arc<Mutex<Vec<(String, String)>>>);

    impl<S: tracing::Subscriber> Layer<S> for Capture {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            if event.metadata().target() != "orbit.core.external_merge" {
                return;
            }
            let mut fields = Fields::default();
            event.record(&mut fields);
            if let (Some(task_id), Some(code)) = (fields.task_id, fields.code) {
                self.0.lock().unwrap().push((task_id, code));
            }
        }
    }

    let captured = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Capture(Arc::clone(&captured)));
    let result = tracing::subscriber::with_default(subscriber, run);
    let codes = captured.lock().unwrap().clone();
    (result, codes)
}

fn stopped_handoff_verification_read_failures_stay_unexpected_execution_errors() {
    use orbit_types::telemetry::AuditEventStatus;
    use orbit_types::telemetry::incident::{FailureClass, classify_failure};

    const CFG: &str =
        "[workflow]\nbase_branch = \"release-landing\"\ndistributed_completion = \"done\"\n";

    let assert_unexpected_execution = |fx: &Fixture, handoff: &Handoff, case: &str| {
        let err = task::settle_externally_merged_task(&fx.runtime, &handoff.task).expect_err(case);
        let text = err.to_string();
        assert!(
            matches!(err, OrbitError::Execution(_)),
            "{case}: read/fetch failure must remain Execution: {err:?}"
        );
        assert_eq!(
            classify_failure("task settle-merged", AuditEventStatus::Failure, Some(&text)),
            FailureClass::Unexpected,
            "{case}: read/fetch failure must stay Unexpected: {text}"
        );
        assert_eq!(
            text.matches("execution failed:").count(),
            1,
            "{case}: message must say execution failed at most once: {text}"
        );
        review_handed_off(fx, handoff, case);
    };

    // 1. Base-branch fetch failure (broken origin) stays Execution / Unexpected
    //    and is not classified as UnverifiedMergedHead in the sweep.
    {
        let fx = Fixture::with_config(CFG);
        let handoff = fx.handed_off(4941, Authority::Stopped);
        let repo = fx.runtime.base().paths().repo_root.clone();
        let missing_remote = fx._root.path().join("missing-remote.git");
        settlement_git(
            &repo,
            &["remote", "add", "origin", missing_remote.to_str().unwrap()],
        );
        fx.merge(4941, &handoff.task, "alice", LANDING);
        let (settled, codes) = capture_sweep_refusal_codes(|| fx.settle_all());
        assert!(settled.is_empty(), "broken origin: sweep empty");
        assert!(
            codes.is_empty(),
            "broken origin must not emit UnverifiedMergedHead: {codes:?}"
        );
        assert_unexpected_execution(&fx, &handoff, "base fetch failure");
    }

    // 2. Missing PR head object on remote (head fetch yields nothing, so
    //    rev-list cannot read the commit) stays Execution / Unexpected.
    {
        let fx = Fixture::with_config(CFG);
        let handoff = fx.handed_off(4942, Authority::Stopped);
        let repo = fx.runtime.base().paths().repo_root.clone();
        let acc = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id).unwrap();
        let cand = &acc.handoff.candidate;
        let remote = fx._root.path().join("remote-no-head.git");
        let rstr = remote.to_str().unwrap().to_string();
        settlement_git(&repo, &["clone", "-q", "--bare", ".", &rstr]);
        let base = commit_tree(
            &remote,
            &tree_of(&remote, LANDING),
            &[LANDING],
            "base advance",
        );
        update_ref(&remote, &format!("refs/heads/{LANDING}"), &base);
        let tree = settlement_git(
            &remote,
            &["merge-tree", "--write-tree", &cand.candidate.commit, &base],
        );
        let head = commit_tree(
            &remote,
            &tree,
            &[&cand.candidate.commit, &base],
            "unfetched head",
        );
        let merge = commit_tree(
            &remote,
            &tree_of(&remote, &head),
            &[LANDING],
            "external merge",
        );
        update_ref(&remote, &format!("refs/heads/{LANDING}"), &merge);
        // Delete the source branch and omit refs/pull/4942/head so the owner
        // cannot fetch `head` while `origin/release-landing` still fetches.
        settlement_git(
            &remote,
            &[
                "update-ref",
                "-d",
                &format!("refs/heads/{}", cand.source_branch),
            ],
        );
        settlement_git(&repo, &["remote", "add", "origin", &rstr]);
        fx.merge(4942, &handoff.task, "alice", LANDING);
        {
            let mut st = fx.forge.0.lock().unwrap();
            (st.recent[0].head_sha, st.recent[0].merge_commit) = (head, merge);
        }
        let (settled, codes) = capture_sweep_refusal_codes(|| fx.settle_all());
        assert!(settled.is_empty(), "unfetched head: sweep empty");
        assert!(
            codes.is_empty(),
            "unfetched head must not emit UnverifiedMergedHead: {codes:?}"
        );
        assert_unexpected_execution(&fx, &handoff, "unfetched head read failure");
    }

    // 3. Forge read failure (forge unavailable, or incomplete forge merge
    //    metadata with missing head/merge commit) stays Execution / Unexpected.
    {
        let fx = Fixture::with_config(CFG);
        let handoff = fx.handed_off(4943, Authority::Stopped);
        fx.merge(4943, &handoff.task, "alice", LANDING);

        fx.set_forge_down(true);
        assert_unexpected_execution(&fx, &handoff, "forge read error");
        fx.set_forge_down(false);

        {
            let mut st = fx.forge.0.lock().unwrap();
            st.recent[0].head_sha.clear();
        }
        let (settled, codes) = capture_sweep_refusal_codes(|| fx.settle_all());
        assert!(settled.is_empty(), "missing head_sha: sweep empty");
        assert!(
            codes.is_empty(),
            "missing head_sha must not emit UnverifiedMergedHead: {codes:?}"
        );
        assert_unexpected_execution(&fx, &handoff, "forge missing head_sha");
    }

    // 4. A branch the forge did not report proves nothing. The settlement's own
    //    delivery-naming gate precedes this, so ask the verifier directly.
    {
        let fx = Fixture::with_config(CFG);
        let handoff = fx.handed_off(4944, Authority::Stopped);
        let acc = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id).unwrap();
        let cand = &acc.handoff.candidate;
        let status = orbit_engine::PullRequestStatus::from_status_response(&json!({
            "pull_request": {"number": 4944, "baseRefName": cand.base_branch}
        }));
        let unverified = orbit_engine::verify_handoff_pull_request_head(
            fx.runtime.base().env(),
            &fx.runtime.base().paths().repo_root,
            cand,
            &status,
        )
        .expect_err("unreported branch");
        assert!(
            matches!(
                unverified,
                orbit_engine::HandoffHeadVerificationError::Failed(_)
            ),
            "{unverified:?}"
        );
        has_all(
            &unverified.to_string(),
            &["execution failed:", "did not report headRefName"],
            "unreported branch",
        );
    }

    // 5. A failed ancestor read names the question it could not answer.
    {
        let fx = Fixture::with_config(CFG);
        let handoff = fx.handed_off(4945, Authority::Stopped);
        let repo = fx.runtime.base().paths().repo_root.clone();
        let acc = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id).unwrap();
        let cand = &acc.handoff.candidate;
        settlement_git(
            &repo,
            &["update-ref", "-d", &format!("refs/heads/{LANDING}")],
        );
        fx.merge(4945, &handoff.task, "alice", LANDING);
        fx.forge.0.lock().unwrap().recent[0].head_sha = cand.candidate.commit.clone();
        let (settled, codes) = capture_sweep_refusal_codes(|| fx.settle_all());
        assert!(settled.is_empty() && codes.is_empty(), "{codes:?}");
        assert_unexpected_execution(&fx, &handoff, "ancestor read failure");
        has_all(
            &fx.settle_err(&handoff.task, "ancestor read failure"),
            &[&format!(
                "accepted base {} cannot be verified on '{LANDING}'",
                cand.base.commit
            )],
            "ancestor read names its check",
        );
    }
}

fn stopped_handoff_proven_branch_and_tree_differences_are_expected_mismatches() {
    use orbit_types::telemetry::AuditEventStatus;
    use orbit_types::telemetry::incident::{FailureClass, classify_failure};

    const CFG: &str =
        "[workflow]\nbase_branch = \"release-landing\"\ndistributed_completion = \"done\"\n";

    for (number, case, difference) in [
        (4951, "head branch", "pull request head branch is 'orbit/"),
        (
            4952,
            "base branch",
            "pull request base branch is 'release-landing', not the accepted",
        ),
        (4953, "candidate tree", "candidate commit"),
        (4954, "base tree", "base commit"),
    ] {
        // A handoff accepted against another base than it lands on is the
        // base difference the earlier landing-branch gate lets through.
        let fx = match case {
            "base branch" => Fixture::new(),
            _ => Fixture::with_config(CFG),
        };
        let handoff = fx.handed_off(number, Authority::Stopped);
        let repo = fx.runtime.base().paths().repo_root.clone();
        let acc = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id).unwrap();
        let cand = &acc.handoff.candidate;
        let (head, base) = (&cand.candidate.commit, &cand.base.commit);
        // Keep the commit id but read it with another tree than was accepted.
        match case {
            "candidate tree" => {
                let other = commit_tree(&repo, &cand.base.tree, &[base], "other tree");
                settlement_git(&repo, &["replace", head, &other]);
            }
            "base tree" => {
                let other = commit_tree(&repo, &cand.candidate.tree, &[], "other tree");
                settlement_git(&repo, &["replace", base, &other]);
            }
            _ => {}
        }
        let merge = commit_tree(&repo, &tree_of(&repo, head), &[base], "external merge");
        update_ref(&repo, &format!("refs/heads/{LANDING}"), &merge);
        fx.merge(number, &handoff.task, "alice", LANDING);
        {
            let mut st = fx.forge.0.lock().unwrap();
            let pull = &mut st.recent[0];
            (pull.head_sha, pull.merge_commit) = (head.clone(), merge);
            if case == "head branch" {
                // Still names the task, so the delivery-naming gate passes it.
                pull.pull.head_branch = format!("orbit/{}-00000000", handoff.task);
            }
        }

        let (settled, codes) = capture_sweep_refusal_codes(|| fx.settle_all());
        assert!(settled.is_empty(), "{case}: settles nothing");
        assert_eq!(
            codes,
            vec![(
                handoff.task.clone(),
                task::MergeSettlementRefusalCode::UnverifiedMergedHead
                    .as_str()
                    .to_string(),
            )],
            "{case}"
        );
        let err = task::settle_externally_merged_task(&fx.runtime, &handoff.task).expect_err(case);
        let text = err.to_string();
        assert!(
            matches!(err, OrbitError::InvalidInput(_)),
            "{case}: {err:?}"
        );
        assert_eq!(
            classify_failure("task settle-merged", AuditEventStatus::Failure, Some(&text)),
            FailureClass::Expected,
            "{case}: {text}"
        );
        has_all(&text, &["reconcile_review is required", difference], case);
        has_none(&text, &["execution failed:"], case);
        review_handed_off(&fx, &handoff, case);
    }
}

fn land_err(fx: &Fixture, task: &str, case: &str) -> String {
    task::land_task_pull_request(&fx.runtime, task, Some("operator"))
        .expect_err(case)
        .to_string()
}

fn land_refused(
    (fx, forge, task): (&Fixture, &FakeForge, &str),
    max_s: u64,
    reads: Option<u32>,
    want: &[&str],
    deny: &[&str],
    case: &str,
) {
    let t0 = Instant::now();
    let msg = land_err(fx, task, case);
    assert!(
        t0.elapsed() < Duration::from_secs(max_s),
        "{case}: {:?}",
        t0.elapsed()
    );
    has_all(&msg, want, case);
    has_none(&msg, deny, case);
    if let Some(expected_reads) = reads {
        assert_eq!(forge.reads(), expected_reads, "{case}: read count");
    }
    assert!(forge.merges().is_empty(), "{case}: must never merge");
    fx.assert_status(task, Review, case);
}

fn land_waits_out_unknown_mergeability_then_merges() {
    let _wait = virtual_mergeability_wait();
    let (fx, forge, task) = mergeability_land(&[Unknown, Unknown, Mergeable], Mergeable);
    let t0 = Instant::now();
    let landed = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
        .expect("yields to mergeable");
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "advanced without sleeping"
    );
    assert_eq!(
        (landed.pull_request, &landed.merge_commit, landed.status),
        (LAND_PR, &MERGE_COMMIT.to_string(), Done),
        "landed identity"
    );
    assert!(landed.settlement_pending.is_none(), "{landed:?}");
    assert_eq!(
        forge.reads(),
        4,
        "two unknown, one mergeable, reread before merge"
    );
    assert_eq!(
        forge.merges(),
        vec![(LAND_PR, LAND_HEAD.to_string())],
        "land merges once"
    );
    fx.assert_done(&task, "land waits done");
}

fn land_refuses_unknown_mergeability_after_the_budget() {
    let _wait = virtual_mergeability_wait();
    let (fx, forge, task) = mergeability_land(&[], Unknown);
    let want = format!("pull request #{LAND_PR} mergeability is unknown");
    land_refused(
        (&fx, &forge, &task),
        5,
        Some(6),
        &["task_landing_refused", &want],
        &[],
        "budget refusal",
    );
}

fn land_refuses_a_conflicting_pull_request_immediately() {
    let _wait = virtual_mergeability_wait();
    let (fx, forge, task) = mergeability_land(&[Conflicting], Mergeable);
    let want = format!("pull request #{LAND_PR} conflicts with its base");
    land_refused(
        (&fx, &forge, &task),
        2,
        Some(1),
        &["task_landing_refused", &want],
        &["mergeability is unknown"],
        "conflict refusal",
    );
}

fn land_refuses_a_pull_request_retargeted_before_merge() {
    let _wait = virtual_mergeability_wait();
    let (fx, forge, task) = mergeability_land(&[Unknown, Mergeable], Mergeable);
    let stable = fx.base.clone();
    forge.script_base_answers(&[&stable, "other-branch"], "other-branch");
    land_refused(
        (&fx, &forge, &task),
        5,
        None,
        &["task_landing_refused", "other-branch"],
        &[],
        "retargeted refusal",
    );
    forge.script_base_answers(&[], &stable);
    let landed = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
        .expect("stable target lands");
    assert_eq!(landed.status, Done);
    assert_eq!(forge.merges(), vec![(LAND_PR, LAND_HEAD.to_string())]);
    fx.assert_done(&task, "restored target lands and settles");
}

fn capture_external_merge_warnings<T>(run: impl FnOnce() -> T) -> (T, Vec<CapturedWarning>) {
    use std::sync::{Arc, Mutex};
    use tracing::field::{Field, Visit};
    use tracing_subscriber::layer::{Context, Layer};
    use tracing_subscriber::prelude::*;

    #[derive(Default)]
    struct Fields {
        task_id: Option<String>,
        message: Option<String>,
        suppressed_repeats: Option<u64>,
        reasons: Option<String>,
    }

    impl Visit for Fields {
        fn record_str(&mut self, field: &Field, value: &str) {
            match field.name() {
                "task_id" => self.task_id = Some(value.to_string()),
                "message" => self.message = Some(value.to_string()),
                "reasons" => self.reasons = Some(value.to_string()),
                _ => {}
            }
        }

        fn record_u64(&mut self, field: &Field, value: u64) {
            if field.name() == "suppressed_repeats" {
                self.suppressed_repeats = Some(value);
            }
        }

        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            let rendered = format!("{value:?}");
            let trimmed = rendered.trim_matches('"');
            match field.name() {
                "task_id" if self.task_id.is_none() => self.task_id = Some(trimmed.to_string()),
                "message" if self.message.is_none() => self.message = Some(trimmed.to_string()),
                "reasons" if self.reasons.is_none() => self.reasons = Some(trimmed.to_string()),
                _ => {}
            }
        }
    }

    struct Capture(Arc<Mutex<Vec<CapturedWarning>>>);

    impl<S: tracing::Subscriber> Layer<S> for Capture {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            if event.metadata().target() != "orbit.core.external_merge" {
                return;
            }
            let mut fields = Fields::default();
            event.record(&mut fields);
            if let Some(message) = fields.message {
                self.0.lock().unwrap().push(CapturedWarning {
                    task_id: fields.task_id,
                    message,
                    suppressed_repeats: fields.suppressed_repeats,
                    reasons: fields.reasons,
                });
            }
        }
    }

    let captured = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Capture(Arc::clone(&captured)));
    let result = tracing::subscriber::with_default(subscriber, run);
    let events = captured.lock().unwrap().clone();
    (result, events)
}

fn repeated_sweep_refusals_log_once_summarize_hourly_and_reset_on_restart() {
    const CFG: &str =
        "[workflow]\nbase_branch = \"release-landing\"\ndistributed_completion = \"done\"\n";

    let fx = Fixture::with_config(CFG);
    let repo = fx.runtime.base().paths().repo_root.clone();
    let handoff = fx.handed_off(4940, Authority::Stopped);
    let acc = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id).unwrap();
    let cand = &acc.handoff.candidate;
    let (head, base) = (&cand.candidate.commit, &cand.base.commit);
    let merge = commit_tree(&repo, &tree_of(&repo, head), &[base], "external merge");
    update_ref(&repo, &format!("refs/heads/{LANDING}"), &merge);
    fx.merge(4940, &handoff.task, "alice", LANDING);
    {
        let mut st = fx.forge.0.lock().unwrap();
        let pull = &mut st.recent[0];
        (pull.head_sha, pull.merge_commit) = (head.clone(), merge);
        pull.pull.head_branch = format!("orbit/{}-00000000", handoff.task);
    }

    let (_, events) = capture_external_merge_warnings(|| {
        for _ in 0..100 {
            let settled = fx.settle_all();
            assert!(settled.is_empty());
            task::advance_refusal_log_clock(std::time::Duration::from_secs(40));
        }
    });
    let per_task: Vec<_> = events
        .iter()
        .filter(|event| {
            event.task_id.as_deref() == Some(handoff.task.as_str())
                && event.message == "could not settle a task from its merged delivery pull request"
        })
        .collect();
    assert_eq!(
        per_task.len(),
        1,
        "100 identical refusals must leave one line: {events:?}"
    );
    let record_warnings: Vec<_> = events
        .iter()
        .filter(|event| {
            event.task_id.as_deref() == Some(handoff.task.as_str())
                && event.message == "could not record external-merge settlement refusal"
        })
        .collect();
    assert_eq!(
        record_warnings.len(),
        1,
        "100 identical record-refusal errors must leave one line: {events:?}"
    );
    let summaries: Vec<_> = events
        .iter()
        .filter(|event| event.message == "settlement pass refusals still waiting")
        .collect();
    assert_eq!(
        summaries.len(),
        1,
        "~66 minutes of repeats must emit one hourly summary: {events:?}"
    );
    assert_eq!(
        summaries[0].suppressed_repeats,
        Some(180),
        "90 repeats each for record-refusal and settle-merged: {summaries:?}"
    );
    assert!(
        summaries[0].reasons.as_deref().is_some_and(|reasons| {
            reasons.contains("unverified_merged_head")
                && reasons.contains("could not record external-merge settlement refusal")
        }),
        "summary must name both waiting refusal reasons: {summaries:?}"
    );

    // Changing the head branch changes the reason and logs at once.
    {
        let mut st = fx.forge.0.lock().unwrap();
        st.recent[0].pull.head_branch = format!("orbit/{}-11111111", handoff.task);
    }
    let (_, changed_events) = capture_external_merge_warnings(|| {
        let settled = fx.settle_all();
        assert!(settled.is_empty());
    });
    assert_eq!(
        changed_events
            .iter()
            .filter(|event| {
                event.task_id.as_deref() == Some(handoff.task.as_str())
                    && event.message
                        == "could not settle a task from its merged delivery pull request"
            })
            .count(),
        1,
        "changed refusal reason must log at once: {changed_events:?}"
    );

    // Clearing in-memory state simulates a process restart: current refusals log once each.
    task::reset_refusal_log(&repo);
    let (_, restart_events) = capture_external_merge_warnings(|| {
        let settled = fx.settle_all();
        assert!(settled.is_empty());
        let settled = fx.settle_all();
        assert!(settled.is_empty());
    });
    assert_eq!(
        restart_events
            .iter()
            .filter(|event| {
                event.task_id.as_deref() == Some(handoff.task.as_str())
                    && event.message
                        == "could not settle a task from its merged delivery pull request"
            })
            .count(),
        1,
        "after restart, the current refusal must log once: {restart_events:?}"
    );
}
