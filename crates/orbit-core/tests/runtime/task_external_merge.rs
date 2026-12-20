//! A task whose delivery PR an operator merged outside Orbit settles to done
//! from that merge. Tests inject a fake forge (recent listing plus older
//! by-number lookup); claims and handoffs use the owner's own mutations, so
//! the store's guards decide.

mod auto_landing;
mod landing_stop;
mod owed_evidence;
#[cfg(unix)]
mod pinned_source;
mod pr_supersession;
mod settlement_refusal;

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::governance::task::{TASK_CLI_OPTIONS_PARAM, TaskVerb};
use orbit_core::app::task;
use orbit_core::app::task::EXTERNAL_MERGE_SETTLED_EVENT;
use orbit_core::composition::core_for_command;
use orbit_core::runtime::task_pr_forge::ForgePullRequest;
use orbit_core::unit::landing;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::contract::HandoffObservation;
use orbit_store::contract::{
    ClaimInvocation, ClaimMutation, ExecutionClaimPhase, JobRunStepParams,
};
use orbit_types::task::{ExternalRef, TaskDecision, TaskStatus};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::{
    ExternalMergeSettlementEvidence, HandoffDelivery, LandingAttemptState, LandingStartState,
};
use orbit_types::workflow::{DeliveryRefusal, JobRunState, JobTargetType, PipelineState};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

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
    approving_a_task_held_for_unmet_criteria_reaches_done
);

#[cfg(unix)]
crate::scenario_table!(
    unmet_criteria_hold_merged_publication,
    blocked_task_without_plan_and_merged_pr_recovers_via_remedy
);

crate::scenario_table!(
    stopped_handoff,
    stopped_handoff_settles_a_deleted_branch_after_two_operator_updates
);

fn released_claim_pull_requests_settle_without_an_accepted_handoff_or_task_ref() {
    for held in [true, false] {
        let fx = Fixture::new();
        let landing = "captured-landing"; // captured branch stays authoritative
        let number = if held { 101 } else { 102 };
        let task = fx.released_pr(number, held, landing);
        fx.merge(number, &task, "follower-bot", landing);
        let settlement = if held {
            fx.settle_one(&task)
        } else {
            let mut settled = fx.settle_all();
            assert_eq!(settled.len(), 1, "held={held}");
            settled.pop().unwrap()
        };
        assert_eq!(
            (settlement.pr_number, &settlement.task_id),
            (number, &task),
            "held={held}"
        );
        fx.assert_done(&task, "held settles to done");
        let note = fx.settled_note(&task);
        assert!(
            note.contains(&format!("#{number}"))
                && note.contains(MERGE_COMMIT)
                && note.contains(landing),
            "{note}"
        );
    }
}

fn released_claim_pull_requests_require_a_merge_naming_the_task_into_the_captured_branch() {
    for held in [true, false] {
        for rejected in [
            "open",
            "closed",
            "wrong-base",
            "wrong-task",
            "other-claim",
            "missing-receipt",
            "mismatched-receipt",
        ] {
            let case = format!("{held}/{rejected}");
            let fx = Fixture::new();
            let task = fx.released_pr(103, held, "captured-landing");
            let before = fx.status(&task);
            let receipt_sql = |sql: &str| {
                rusqlite::Connection::open(fx.runtime.base().global_root().join("orbit.db"))
                    .unwrap()
                    .execute(sql, [fx.runtime.base().workspace_id().unwrap()])
                    .unwrap()
            };
            match rejected {
                "open" | "closed" => fx.mark_unmerged(103, rejected),
                "wrong-base" => fx.merge(103, &task, BOT, &fx.base.clone()),
                "wrong-task" => fx.merge(103, "OTHER-1", BOT, "captured-landing"),
                "other-claim" => {
                    let unrelated = fx.add_task("Unrelated", TaskStatus::Blocked, &[]);
                    fx.merge(103, &unrelated, BOT, "captured-landing");
                    assert!(
                        task::settle_externally_merged_task(&fx.runtime, &unrelated).is_err(),
                        "{case}"
                    );
                    fx.assert_status(&unrelated, TaskStatus::Blocked, &case);
                }
                "missing-receipt" => {
                    fx.merge(103, &task, BOT, "captured-landing");
                    receipt_sql(
                        "DELETE FROM task_coordination_rows WHERE workspace_id = ?1 AND kind = 'distributed-admission-receipt-v1'",
                    );
                }
                "mismatched-receipt" => {
                    fx.merge(103, &task, BOT, "captured-landing");
                    receipt_sql(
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
    let jobs = orbit_core::runtime::JobRuns::shared(
        fx.runtime.stored().sqlite_store().unwrap(),
        fx.runtime.base().workspace_id().unwrap(),
    );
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
    fx.assert_status(&task, TaskStatus::InProgress, "live leaf stays in progress");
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
        let task = fx.add_task(
            "Ineligible status",
            if status == TaskStatus::Archived {
                TaskStatus::Proposed
            } else {
                status
            },
            &[105],
        );
        if status == TaskStatus::Archived {
            task::archive_task_as_operator(&fx.runtime, &task, false).unwrap();
        }
        fx.merge(105, &task, BOT, &fx.base.clone());
        let error = task::settle_externally_merged_task(&fx.runtime, &task)
            .expect_err("ineligible status refuses");
        let display = error.to_string();
        let condition = if status == TaskStatus::Backlog {
            assert!(
                matches!(&error, OrbitError::InvalidInput(_)),
                "backlog refusal must retain invalid_input: {display}"
            );
            assert_eq!(
                display.matches("invalid input:").count(),
                1,
                "backlog refusal must have one invalid_input prefix: {display}"
            );
            assert!(
                display.contains("delivery pull request")
                    && display.contains("settle-merged")
                    && display.contains("outside Orbit"),
                "backlog refusal must explain the missing delivery and next step: {display}"
            );
            assert!(
                !display.contains("preserved delivery requeue"),
                "backlog refusal must use operator terms: {display}"
            );
            "delivery pull request"
        } else {
            "only a blocked, in-progress, review or backlog task with a preserved delivery settles"
        };
        assert!(display.contains(condition), "{status:?}: {display}");
        fx.assert_status(&task, status, "ineligible status unchanged");
    }
    assert!(
        fx.settle_all().is_empty(),
        "no ineligible task settles in owner pass"
    );
}

fn a_blocked_task_settles_from_its_merged_delivery_pr_while_another_task_claims_its_files() {
    let fx = Fixture::new();
    // ORB-16371: the operator merged the blocked task's delivery PR while
    // another task's run held a claim on the same files.
    let merged = fx.add_task("Merged by hand", TaskStatus::Blocked, &[4937]);
    let own_claim = fx.add_task("Claimed by its own run", TaskStatus::Blocked, &[50]);
    let other_branch = fx.add_task("Merged elsewhere", TaskStatus::Blocked, &[51]);
    let not_delivery = fx.add_task("Merged by a human", TaskStatus::Review, &[52, 53]);
    let live_run = fx.add_task("Still running", TaskStatus::InProgress, &[54]);
    let holder = fx.add_task("Claim holder", TaskStatus::InProgress, &[]);
    fx.bind_live_run(&live_run);
    fx.claim(&holder, "jrun-20261017-0625-t1");
    fx.claim(&own_claim, "jrun-own-claim");
    fx.merge(4937, &merged, BOT, &fx.base.clone());
    fx.merge(50, &own_claim, BOT, &fx.base.clone());
    fx.merge(51, &other_branch, BOT, "release");
    fx.merge(52, &not_delivery, "alice", &fx.base.clone());
    fx.push_merged(
        53,
        format!("orbit/{not_delivery}-dddd4444"),
        format!("Delivers {not_delivery}0."),
        BOT,
        &fx.base.clone(),
    );
    fx.merge(54, &live_run, BOT, &fx.base.clone());
    // A manual start beside another claim is refused; settlement must not depend on it.
    let refused = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.task.update",
        json!({"id": merged, "status": "in-progress", "model": "codex"}),
    )
    .expect_err("a start beside another task's claim is refused");
    assert!(
        refused
            .to_string()
            .contains("task footprint overlaps an execution claim"),
        "{refused}"
    );
    let settled = fx.settle_all();
    assert_eq!(
        settled
            .iter()
            .map(|s| (s.task_id.as_str(), s.pr_number))
            .collect::<Vec<_>>(),
        vec![(merged.as_str(), 4937)],
        "only the delivery PR merged into the target branch settles its task"
    );
    assert_eq!(
        (settled[0].previous_status, &settled[0].merge_commit),
        (TaskStatus::Blocked, &MERGE_COMMIT.to_string()),
        "blocked settlement identity"
    );
    let task = task::get_task(fx.runtime.stored(), &merged).unwrap();
    assert_eq!(task.status, TaskStatus::Done, "merged task done");
    assert!(
        task.execution_summary.contains("#4937") && task.execution_summary.contains(MERGE_COMMIT),
        "the summary names the landing: {}",
        task.execution_summary
    );
    fx.history_is(&merged, TaskStatus::Blocked, TaskStatus::Done, "history");
    fx.note_has(&merged, &["#4937", MERGE_COMMIT, fx.base.as_str()], "note");
    for (task_id, status, why) in [
        (&own_claim, TaskStatus::Blocked, "its own claim is live"),
        (
            &other_branch,
            TaskStatus::Blocked,
            "it merged into another branch",
        ),
        (
            &not_delivery,
            TaskStatus::Review,
            "no delivery PR of it merged",
        ),
        (&live_run, TaskStatus::InProgress, "its own run is live"),
        (&holder, TaskStatus::InProgress, "it has no PR"),
    ] {
        fx.assert_status(task_id, status, why);
    }
    assert!(
        fx.settle_all().is_empty(),
        "a settled task does not settle twice"
    );
}

fn the_operator_settles_one_task_from_a_merge_older_than_the_listing() {
    let fx = Fixture::new();
    let reviewed = fx.add_task("Approved on the forge", TaskStatus::Review, &[70, 71]);
    let claimed = fx.add_task("Claimed by its own run", TaskStatus::Blocked, &[80]);
    fx.claim(&claimed, "jrun-own-claim");
    fx.older_merge(71, &reviewed);
    fx.older_merge(80, &claimed);
    assert!(
        fx.settle_all().is_empty(),
        "the owner pass reads only the recent listing"
    );
    fx.assert_status(&reviewed, TaskStatus::Review, "older merge not in listing");
    let settlement = fx.settle_one(&reviewed);
    assert_eq!(
        (settlement.pr_number, settlement.previous_status),
        (71, TaskStatus::Review),
        "operator settlement"
    );
    fx.assert_done(&reviewed, "operator settles reviewed");
    let refused = fx.settle_err(&claimed, "a task with its own live claim is not settled");
    assert!(
        refused.contains("jrun-own-claim"),
        "the refusal names the task's own claim: {refused}"
    );
    fx.assert_status(&claimed, TaskStatus::Blocked, "claimed stays blocked");
    let refused = fx.settle_err(&reviewed, "a done task does not settle again");
    assert!(refused.contains("'done'"), "{refused}");
}

crate::scenario_table!(
    recovered_rescued_delivery,
    a_recovered_claim_with_an_unrecorded_rescued_pr_can_settle
);

fn a_recovered_claim_with_an_unrecorded_rescued_pr_can_settle() {
    let fx = Fixture::new();
    let (task, claim_id, worker) = fx.bound_claim(4940, LANDING, false);
    let rev = |c: &str, t: &str| SourceRevision {
        commit: c.into(),
        tree: t.into(),
    };
    let handoff = fx.handoff_obj(
        &task,
        &claim_id,
        4940,
        (
            rev("42bfe17000000000000000000000000000000000", &"b".repeat(40)),
            rev(&"c".repeat(40), &"d".repeat(40)),
        ),
        HandoffDelivery::PullRequest { number: 4940 },
        "Follower candidate is complete",
    );
    let observation = HandoffObservation {
        candidate: handoff.candidate.clone(),
        required_commands: vec!["newly-required-check".into()],
        footprint_widening: vec![],
        owner_completion_authority: None,
        review: None,
        known_red: vec![],
        light_delivery: vec![],
    };
    let refusal = task::mutate_execution_claim(
        fx.runtime.host(),
        Some(&worker.with_handoff_observation(observation)),
        "refused-handoff",
        &ClaimMutation::AcceptHandoff(handoff),
    )
    .expect_err("the owner's newly required validation was not in the follower handoff");
    assert!(refusal.to_string().contains("validation"), "{refusal}");
    orbit_core::app::review::recover_claim_as_operator(
        &fx.runtime,
        &claim_id,
        "running",
        TaskStatus::Blocked,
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
        "recovered: no task PR ref"
    );
    assert!(
        fx.boundary()
            .find_accepted_handoff(&claim_id)
            .unwrap()
            .is_none(),
        "recovered: no accepted handoff"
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
        task::settle_recovered_claim_merge(
            &fx.runtime,
            &task,
            &claim_id,
            4940,
            "42bfe17000000000000000000000000000000000",
        )
        .expect_err(case);
        fx.assert_status(&task, TaskStatus::Blocked, case);
    }
    fx.forge.0.lock().unwrap().recent[0] = merged;
    task::settle_recovered_claim_merge(
        &fx.runtime,
        &task,
        &claim_id,
        4940,
        "42bfe17000000000000000000000000000000000",
    )
    .expect("an operator can settle the recovered delivery without force");
    fx.assert_done(&task, "recovered settles");
    fx.assert_phase(
        &claim_id,
        ExecutionClaimPhase::Revoked,
        "recovered claim revoked",
    );
    fx.note_has(
        &task,
        &[
            "operator-rescued",
            &claim_id,
            "42bfe17000000000000000000000000000000000",
            "0dbd8e2000000000000000000000000000000000",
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
        fx.assert_phase(
            &handoff.claim_id,
            ExecutionClaimPhase::HandedOff,
            "revoked claim handed off",
        );
        let authority = fx.console_authority(task); // console names the way out
        assert_eq!(
            authority["state"], "revoked",
            "console revoked: {authority}"
        );
        let command = authority["settle_command"]
            .as_str()
            .expect("a revoked pull-request handoff names its settle command");
        assert_eq!(
            command,
            format!("orbit task settle-merged {task}"),
            "console settle command"
        );
        assert!(
            authority["summary"].as_str().unwrap().contains(command),
            "the summary the dashboard shows carries the command: {authority}"
        );

        // A human merged the handoff's own PR into its landing branch.
        fx.merge(4930, task, "alice", LANDING);
        let requests =
            orbit_core::app::review::landing_start_requests(fx.runtime.stored()).unwrap();
        let attempts = landing::landing_attempts(fx.runtime.stored()).unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].state, LandingStartState::Revoked);
        assert_eq!(attempts[0].state, LandingAttemptState::Stopped);

        let settlement = if owner_pass {
            let mut settled = fx.settle_all();
            assert_eq!(settled.len(), 1, "{settled:?}");
            settled.pop().unwrap()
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
                TaskStatus::Review,
                &LANDING.to_string(),
                &MERGE_COMMIT.to_string()
            ),
            "revoked settlement"
        );
        let settled = task::get_task(fx.runtime.stored(), task).unwrap();
        assert_eq!(settled.status, TaskStatus::Done, "revoked task done");
        assert!(
            settled
                .external_refs
                .contains(&ExternalRef::github_pr("4930".to_string()).unwrap()),
            "the landing PR is recorded on the task: {:?}",
            settled.external_refs
        );
        fx.history_is(
            task,
            TaskStatus::Review,
            TaskStatus::Done,
            "revoked history",
        );
        fx.note_has(task, &["#4930", MERGE_COMMIT, LANDING], "revoked note");
        let entry = fx.settled_entry(task);
        let expected_evidence = ExternalMergeSettlementEvidence {
            pr_number: 4930,
            base_branch: LANDING.into(),
            merge_commit: MERGE_COMMIT.into(),
        };
        assert_eq!(
            entry.decision,
            Some(TaskDecision::ExternalMergeSettled(
                expected_evidence.clone()
            )),
            "revoked settlement attaches typed decision"
        );
        assert_eq!(
            ExternalMergeSettlementEvidence::from_history_entry(&entry),
            Some(expected_evidence),
            "revoked settlement resolves through shared reader"
        );

        // The claim settled in the same write and protects nothing.
        let claims = task::inspect_execution_claims(fx.runtime.stored()).unwrap();
        for state in claims.iter().filter(|state| state.claim.task_id == task) {
            assert!(!state.claim.phase.is_unsettled(), "{state:?}");
            assert!(!state.claim.phase.protects_footprint(), "{state:?}");
            assert_eq!(state.unresolved_merge_intent, None);
        }
        // No authorization, landing request or attempt was added or reopened.
        assert_eq!(
            orbit_core::app::review::landing_start_requests(fx.runtime.stored()).unwrap(),
            requests
        );
        assert_eq!(
            landing::landing_attempts(fx.runtime.stored()).unwrap(),
            attempts
        );
        assert!(
            fx.settle_all().is_empty(),
            "a settled task does not settle twice"
        );
    }
}

fn landing_a_stopped_authorized_handoff_reports_its_stop_and_retry_path() {
    for authority in [Authority::Stopped, Authority::Revoked] {
        let fx = Fixture::new();
        let handoff = fx.handed_off(4939, authority);
        let before = landing::landing_attempts(fx.runtime.stored()).unwrap();
        let error = task::land_task_pull_request(&fx.runtime, &handoff.task, None)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("task_landing_refused"),
            "{authority:?}: {error}"
        );
        if authority == Authority::Stopped {
            assert!(
                error.contains("required checks are not green")
                    && error.contains("retry-handoff")
                    && !error.contains("operator revoked"),
                "{error}"
            );
        } else {
            assert!(error.contains("operator revoked"), "{error}");
        }
        assert_eq!(
            landing::landing_attempts(fx.runtime.stored()).unwrap(),
            before,
            "{authority:?}"
        );
        fx.assert_phase(
            &handoff.claim_id,
            ExecutionClaimPhase::HandedOff,
            "stopped/revoked claim handed off",
        );
        fx.assert_status(
            &handoff.task,
            TaskStatus::Review,
            "stopped/revoked task in review",
        );
    }
}

fn a_handed_off_claim_refuses_settlement_unless_its_revoked_handoffs_own_pr_merged() {
    for (case, authority, reason) in [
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
        let handoff = fx.handed_off(4931, authority);
        let task = handoff.task.as_str();
        match case {
            // only the handoff's own PR counts
            "other-pr" => fx.merge(4932, task, BOT, LANDING),
            "other-branch" => fx.merge(4931, task, BOT, &fx.base.clone()),
            "unmerged" => fx.mark_unmerged(4931, "open"),
            _ => fx.merge(4931, task, BOT, LANDING),
        }
        let refused = fx.settle_err(task, case);
        assert!(refused.contains(reason), "{case}: {refused}");
        assert!(fx.settle_all().is_empty(), "{case}");
        fx.assert_status(task, TaskStatus::Review, case);
        fx.assert_phase(&handoff.claim_id, ExecutionClaimPhase::HandedOff, case);
        if authority == Authority::Authorized {
            assert!(
                fx.console_authority(task)["settle_command"].is_null(),
                "only a revoked handoff names settle-merged"
            );
        }
    }
}

fn external_merge_recovery_suggestions_include_the_observed_claim_phase() {
    let recover = |claim: &str, phase: &str| {
        format!(
            "orbit task recover-claim {claim} --phase {phase} --status blocked --reason <reason> --request <key>"
        )
    };
    for phase in ["claimed", "running", "repair_pending"] {
        let fx = Fixture::new();
        let task = fx.add_task("Live claim refusal", TaskStatus::InProgress, &[4935]);
        fx.claim_with_phase(&task, &format!("live-{phase}"), phase);
        fx.merge(4935, &task, BOT, &fx.base.clone());
        let refusal = fx.settle_err(&task, "a live claim refuses settlement");
        assert!(
            refusal.contains(&recover(&format!("claim-live-{phase}"), phase)),
            "{phase}: {refusal}"
        );
    }
    for (case, authority) in [
        ("unapproved", Authority::Unapproved),
        ("authorized-pending", Authority::Authorized),
    ] {
        let fx = Fixture::new();
        let handoff = fx.handed_off(4936, authority);
        fx.merge(4936, &handoff.task, BOT, LANDING);
        let refusal = fx.settle_err(&handoff.task, case);
        assert!(
            refusal.contains(&recover(&handoff.claim_id, "handed_off")),
            "{case}: {refusal}"
        );
    }
    let fx = Fixture::new();
    let handoff =
        fx.handed_off_with_delivery(4937, Authority::Revoked, HandoffDelivery::LocalCandidate);
    let refusal = fx.settle_err(
        &handoff.task,
        "a revoked handoff without a pull request refuses settlement",
    );
    assert!(
        refusal.contains(&recover(&handoff.claim_id, "handed_off")),
        "{refusal}"
    );
}

fn the_owner_store_settles_a_revoked_handoff_and_its_task_in_one_write_or_neither() {
    fn settle(
        fx: &Fixture,
        handoff: &Handoff,
        number: u64,
        branch: &str,
        mutation_id: &str,
    ) -> Result<orbit_store::contract::ClaimMutationResult, OrbitError> {
        let operator = ClaimInvocation::trusted_operator(
            handoff.task.clone(),
            handoff.claim_id.clone(),
            "operator".into(),
        );
        task::mutate_execution_claim(
            fx.runtime.host(),
            Some(&operator),
            mutation_id,
            &ClaimMutation::SettleExternalMerge {
                handoff_id: handoff.handoff_id.clone(),
                pull_request: number,
                base_branch: branch.into(),
                merge_commit: MERGE_COMMIT.into(),
                note: format!("settled from pull request #{number}"),
                verified_candidate_head: None,
            },
        )
    }
    let authorized_fx = Fixture::new(); // each claim holds the one file: own owner per fixture
    let authorized = authorized_fx.handed_off(4933, Authority::Authorized);
    let fx = Fixture::new();
    let revoked = fx.handed_off(4934, Authority::Revoked);
    for (owner, handoff, number, branch, why) in [
        (
            &authorized_fx,
            &authorized,
            4933,
            LANDING,
            "its authority is not revoked",
        ),
        (
            &fx,
            &revoked,
            4933,
            LANDING,
            "another handoff's pull request",
        ),
        (&fx, &revoked, 4934, "main", "a merge into another branch"),
    ] {
        assert!(
            settle(
                owner,
                handoff,
                number,
                branch,
                &format!("refused-{number}-{branch}")
            )
            .is_err(),
            "{why}"
        );
        owner.assert_status(&handoff.task, TaskStatus::Review, why);
        owner.assert_phase(&handoff.claim_id, ExecutionClaimPhase::HandedOff, why);
    }
    let result = settle(&fx, &revoked, 4934, LANDING, "settle").expect("the exact settlement");
    assert_eq!(
        (result.phase, result.status),
        (ExecutionClaimPhase::Revoked, TaskStatus::Done),
        "owner store settlement"
    );
    fx.assert_done(&revoked.task, "owner store task done");
    fx.assert_phase(
        &revoked.claim_id,
        ExecutionClaimPhase::Revoked,
        "owner store claim revoked",
    );
    let entry = fx.settled_entry(&revoked.task);
    let expected = ExternalMergeSettlementEvidence {
        pr_number: 4934,
        base_branch: LANDING.into(),
        merge_commit: MERGE_COMMIT.into(),
    };
    assert_eq!(
        entry.note.as_deref(),
        Some("settled from pull request #4934"),
        "owner store keeps display note byte-identical"
    );
    assert_eq!(
        entry.decision,
        Some(TaskDecision::ExternalMergeSettled(expected.clone())),
        "owner store claim settlement attaches typed evidence"
    );
    assert_eq!(
        ExternalMergeSettlementEvidence::from_history_entry(&entry),
        Some(expected),
        "owner store claim settlement resolves typed evidence"
    );
}

/// Template body without a placeholder settles via the identity comment;
/// another author/branch, no token, or a longer id does not.
fn a_template_body_without_a_task_placeholder_still_settles_an_external_merge() {
    let fx = Fixture::new();
    let (task, bare, human, other_base, other_head, lookalike) = (
        fx.add_task("Fix the widget", TaskStatus::Review, &[61]),
        fx.add_task("Template text only", TaskStatus::Review, &[62]),
        fx.add_task("Merged by a human", TaskStatus::Review, &[63]),
        fx.add_task("Merged elsewhere", TaskStatus::Review, &[64]),
        fx.add_task("Another branch", TaskStatus::Review, &[65]),
        fx.add_task("Lookalike id", TaskStatus::Review, &[66]),
    );
    let idc = |id: &str| format!("<!-- orbit-delivery-task: {id} -->");
    let body = |id: &str| format!("## Summary\n\nFix the widget\n\n{}", idc(id));
    let base = fx.base.clone();
    for (n, head, b, author, bs) in [
        (
            61,
            format!("orbit/{task}-0123abcd"),
            body(&task),
            BOT,
            base.as_str(),
        ),
        (
            62,
            format!("orbit/{bare}-0123abcd"),
            "## Summary\n\nFix the widget".into(),
            BOT,
            base.as_str(),
        ),
        (
            63,
            format!("orbit/{human}-0123abcd"),
            body(&human),
            "alice",
            base.as_str(),
        ),
        (
            64,
            format!("orbit/{other_base}-0123abcd"),
            body(&other_base),
            BOT,
            "release",
        ),
        (
            65,
            format!("orbit/{other_head}0-0123abcd"),
            body(&other_head),
            BOT,
            base.as_str(),
        ),
        (
            66,
            format!("orbit/{lookalike}-0123abcd"),
            body(&format!("{lookalike}0")),
            BOT,
            base.as_str(),
        ),
    ] {
        fx.push_merged(n, head, b, author, bs);
    }
    // Row 66 body must name only the longer id, as `body(&format!(...))` does.
    let settlement = fx.settle_one(&task);
    assert_eq!(
        (settlement.pr_number, &settlement.task_id),
        (61, &task),
        "template settlement"
    );
    fx.assert_done(&task, "template settles");
    for (id, why) in [
        (&bare, "the template text has no task token"),
        (&human, "a human author is not the delivery identity"),
        (&other_base, "it merged into another branch"),
        (&other_head, "the head branch names a longer id"),
        (&lookalike, "the body names only a longer id"),
    ] {
        assert!(
            task::settle_externally_merged_task(&fx.runtime, id).is_err(),
            "{why}"
        );
        fx.assert_status(id, TaskStatus::Review, why);
    }
}

crate::scenario_table!(
    sibling_delivery_contract,
    external_merge_does_not_settle_a_sibling_delivery_named_in_an_external_ref
);

fn external_merge_does_not_settle_a_sibling_delivery_named_in_an_external_ref() {
    let fx = Fixture::with_config(
        "[branch]\nname_template = 'feature/{{ext.jira}}-{{task_id}}-{{hash}}'\n",
    );
    let sibling = fx.add_task("Mentioned task", TaskStatus::Review, &[61]);
    let owner = fx.add_task("Merged task", TaskStatus::Review, &[61]);
    fx.push_merged(
        61,
        format!("feature/X-{sibling}-{owner}-0123abcd"),
        format!("Delivers {owner}; follows {sibling}."),
        BOT,
        &fx.base.clone(),
    );
    assert!(
        task::settle_externally_merged_task(&fx.runtime, &sibling).is_err(),
        "sibling does not settle"
    );
    fx.assert_status(&sibling, TaskStatus::Review, "sibling stays in review");
    let settlement = fx.settle_one(&owner);
    assert_eq!(
        (settlement.pr_number, &settlement.task_id),
        (61, &owner),
        "sibling owner settlement"
    );
    fx.assert_done(&owner, "sibling owner done");
}

fn clock_tick_settles_blocked_and_review_tasks_without_a_drain() {
    let fx = Fixture::new();
    let blocked = fx.add_task("Tick blocked", TaskStatus::Blocked, &[601]);
    let reviewed = fx.add_task("Tick reviewed", TaskStatus::Review, &[602]);
    fx.merge(601, &blocked, BOT, &fx.base.clone());
    fx.merge(602, &reviewed, BOT, &fx.base.clone());
    let dry = tick(&fx, true, false);
    assert!(dry.external_merge_settlements.is_empty(), "{dry:?}");
    fx.assert_status(&blocked, TaskStatus::Blocked, "dry tick settles nothing");
    let outcome = tick(&fx, false, false);
    fx.assert_done(&blocked, "tick blocked done");
    fx.assert_done(&reviewed, "tick reviewed done");
    let mut settled: Vec<(&str, u64)> = outcome
        .external_merge_settlements
        .iter()
        .map(|r| (r.task_id.as_str(), r.pr_number))
        .collect();
    settled.sort();
    let mut expected = vec![(blocked.as_str(), 601), (reviewed.as_str(), 602)];
    expected.sort();
    assert_eq!(settled, expected, "{outcome:?}");
    assert!(
        outcome
            .external_merge_settlements
            .iter()
            .all(|r| r.source == "tick-workspace"),
        "tick source"
    );
    for (task, pr_number) in [(&blocked, 601), (&reviewed, 602)] {
        fx.history_to(task, TaskStatus::Done, "tick history");
        fx.note_has(task, &[MERGE_COMMIT], "tick note");
        let entry = fx.settled_entry(task);
        assert_eq!(
            entry.decision,
            Some(TaskDecision::ExternalMergeSettled(
                ExternalMergeSettlementEvidence {
                    pr_number,
                    base_branch: fx.base.clone(),
                    merge_commit: MERGE_COMMIT.into(),
                }
            )),
            "ordinary settlement attaches typed evidence"
        );
    }
}

fn clock_tick_leaves_guarded_tasks_and_follower_hosts_unsettled() {
    let fx = Fixture::new();
    let live = fx.add_task("Tick live run", TaskStatus::InProgress, &[611]);
    let claimed = fx.add_task("Tick claimed", TaskStatus::Blocked, &[612]);
    fx.bind_live_run(&live);
    fx.claim(&claimed, "jrun-tick-claim");
    fx.merge(611, &live, BOT, &fx.base.clone());
    fx.merge(612, &claimed, BOT, &fx.base.clone());
    let outcome = tick(&fx, false, false);
    assert!(outcome.external_merge_settlements.is_empty(), "{outcome:?}");
    fx.assert_status(&live, TaskStatus::InProgress, "tick live guarded");
    fx.assert_status(&claimed, TaskStatus::Blocked, "tick claimed guarded");
    let eligible = fx.add_task("Tick follower", TaskStatus::Blocked, &[613]); // replica settles nothing
    fx.merge(613, &eligible, BOT, &fx.base.clone());
    let replica = tick(&fx, false, true);
    assert!(replica.external_merge_settlements.is_empty(), "{replica:?}");
    fx.assert_status(&eligible, TaskStatus::Blocked, "tick follower unsettled");
}

/// Every automated settlement route leaves `task` in review and names the hold.
fn assert_unmet_hold_everywhere(fx: &Fixture, task: &str, expected: &str, case: &str) {
    let error = fx.settle_err(task, case);
    assert!(
        error.contains("held for review") && error.contains(expected),
        "{case}: {error}"
    );
    assert!(fx.settle_all().is_empty(), "{case}: owner pass");
    let outcome = tick(fx, false, false);
    assert!(
        outcome.external_merge_settlements.is_empty(),
        "{case}: {outcome:?}"
    );
    fx.assert_status(task, TaskStatus::Review, case);
}

fn an_unmet_criteria_report_keeps_a_merged_review_task_unsettled_until_cleared() {
    let fx = Fixture::new();
    let task = fx.add_task("Delivered with a shortfall", TaskStatus::Review, &[701]);
    fx.merge(701, &task, BOT, &fx.base.clone());
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    fx.report_partial_criterion(&task);
    let error = fx.settle_err(&task, "unclaimed active report");
    assert!(error.contains("approve the task"), "{error}");
    assert_unmet_hold_everywhere(&fx, &task, "criterion 2 partial", "active report");
    fx.clear_unmet_criteria(&task);
    let settlement = fx.settle_one(&task);
    assert_eq!(settlement.pr_number, 701, "cleared report settles");
    fx.assert_done(&task, "a later handoff with no unmet criteria releases it");
}

/// A review task whose delivery run never carried completion authority (an
/// operator's approval starts one with `completion: review`) is merged by the
/// operator, whose merge is the decision: the pipeline's unmet-criteria report
/// (here a shortfall only the merge itself closes) does not hold the next
/// clock tick from settling it. Without a delivery run the same holds.
fn an_unmet_criteria_report_does_not_hold_a_merged_review_task_the_operator_merged() {
    for run_completion in [Some("review"), None] {
        let fx = Fixture::new();
        let task = fx.add_task("Operator merged", TaskStatus::Review, &[702]);
        if let Some(completion) = run_completion {
            auto_landing::delivery_run(&fx, &task, completion, JobRunState::Success, None);
        }
        fx.report_partial_criterion(&task);
        fx.merge(702, &task, BOT, &fx.base.clone());
        let outcome = tick(&fx, false, false);
        assert_eq!(
            outcome.external_merge_settlements.len(),
            1,
            "{run_completion:?}: {outcome:?}"
        );
        fx.assert_done(&task, "the operator's merge settles it on the next tick");
    }
    // An authorised run's shortfall still holds the same task.
    let fx = Fixture::new();
    let task = fx.add_task("Authorised shortfall", TaskStatus::Review, &[703]);
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    fx.report_partial_criterion(&task);
    fx.merge(703, &task, BOT, &fx.base.clone());
    assert_unmet_hold_everywhere(&fx, &task, "criterion 2 partial", "authorised run");
}

/// An owner-landed distributed claim under `workflow.distributed_completion = "done"`
/// settles its claim to `Landed`, records `unmet_criteria_held`, and leaves the task
/// in `review` when an unmet-criteria report or unreadable report is active. External-merge
/// settlement (clock ticks and `orbit task settle-merged`) must keep it in `review`
/// despite the owner having no local `task_pr_pipeline` run.
fn an_owner_landed_distributed_claim_held_for_unmet_criteria_stays_in_review() {
    for (index, (case, before_claim, handoff_unmet, expected)) in [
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
    ]
    .into_iter()
    .enumerate()
    {
        let fx = Fixture::with_config("[workflow]\ndistributed_completion = \"done\"\n");
        let number = 4971 + index as u64;
        *fx.report_before_claim.borrow_mut() = before_claim;
        *fx.handoff_unmet_criteria.borrow_mut() = handoff_unmet;
        let handoff = fx.handed_off(number, Authority::Authorized);
        let task = handoff.task.as_str();
        let accepted =
            orbit_core::app::review::accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id)
                .unwrap();
        let observation = HandoffObservation {
            footprint_widening: vec![],
            candidate: accepted.handoff.candidate.clone(),
            required_commands: vec![],
            owner_completion_authority: Some(COMPLETION_POLICY.to_string()),
            review: None,
            known_red: vec![],
            light_delivery: vec![],
        };
        let operator = ClaimInvocation::trusted_operator(
            handoff.task.clone(),
            handoff.claim_id.clone(),
            "operator".into(),
        )
        .with_handoff_observation(observation);
        task::mutate_execution_claim(
            fx.runtime.host(),
            Some(&operator),
            "dispatch-owner-land",
            &ClaimMutation::DispatchLanding {
                handoff_id: handoff.handoff_id.clone(),
                job_run_id: None,
            },
        )
        .expect("dispatch owner landing");
        task::mutate_execution_claim(
            fx.runtime.host(),
            Some(&operator),
            "complete-owner-land",
            &ClaimMutation::CompleteLanding {
                handoff_id: handoff.handoff_id.clone(),
                evidence: json!({
                    "delivery": {"pr_number": number.to_string()},
                    "merge_commit": MERGE_COMMIT,
                })
                .to_string(),
            },
        )
        .expect("complete owner landing");
        fx.assert_phase(
            &handoff.claim_id,
            ExecutionClaimPhase::Landed,
            "claim settles to landed",
        );
        fx.assert_status(task, TaskStatus::Review, case);
        assert!(
            task::get_task_history(fx.runtime.stored(), task)
                .unwrap()
                .iter()
                .any(|entry| entry.event == orbit_types::workflow::UNMET_CRITERIA_HELD_EVENT),
            "{case}: owner landing recorded unmet_criteria_held"
        );

        fx.merge(number, task, BOT, LANDING);
        assert_unmet_hold_everywhere(&fx, task, expected, case);

        // Clearing the report lets external settlement finish, and approval also works.
        if index == 0 {
            task::approve_task(&fx.runtime, task, None, None)
                .expect("operator approval releases held landed task");
            fx.assert_done(task, "approved landed task done");
        } else {
            fx.clear_unmet_criteria(task);
            assert_eq!(fx.settle_one(task).pr_number, number);
            fx.assert_done(task, "cleared report releases held landed task");
        }
    }
}

/// A multi-task (batch) `task_pr_pipeline` run with `completion: "done"` must keep
/// a held `review` task from settling to `done` on clock ticks and `settle-merged`
/// when an unmet-criteria report or unreadable report is active (including when an
/// older single-task `completion: "review"` run exists or before `unmet_criteria_held`
/// is written).
fn a_multi_task_complete_delivery_held_for_unmet_criteria_stays_in_review() {
    for (index, (case, report_note, record_hold, prior_review_run, expected)) in [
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
    ]
    .into_iter()
    .enumerate()
    {
        let fx = Fixture::new();
        let pr_number = 741 + index as u64;
        let task = fx.add_task("Batch held task", TaskStatus::Review, &[pr_number]);
        let sibling = fx.add_task("Batch sibling task", TaskStatus::Review, &[pr_number]);
        let now = Utc::now();
        if prior_review_run {
            auto_landing::delivery_run_for_tasks_at(
                &fx,
                &[&task],
                "review",
                JobRunState::Success,
                None,
                now - chrono::Duration::seconds(60),
            );
        }
        let batch_run = auto_landing::delivery_run_for_tasks_at(
            &fx,
            &[&task, &sibling],
            "done",
            JobRunState::Success,
            None,
            now,
        );
        fx.report_unmet_criteria(&task, &report_note);
        if record_hold {
            orbit_core::test_support::EngineHost::new(&fx.runtime)
                .apply_task_automation_update(
                    &task,
                    TaskAutomationUpdate {
                        append_history: vec![
                            orbit_types::task::TaskHistoryEntry::new(
                                now,
                                "system",
                                orbit_types::workflow::UNMET_CRITERIA_HELD_EVENT,
                            )
                            .with_note(Some(format!(
                                "held for review: {expected}; completion run {batch_run}"
                            ))),
                        ],
                        ..TaskAutomationUpdate::default()
                    },
                )
                .unwrap();
        }
        fx.merge(pr_number, &task, BOT, &fx.base.clone());
        assert_unmet_hold_everywhere(&fx, &task, expected, case);

        fx.clear_unmet_criteria(&task);
        assert_eq!(fx.settle_one(&task).pr_number, pr_number);
        fx.assert_done(&task, "clearing the report releases the batch hold");
    }
}

fn cli_update_task(rt: &orbit_core::runtime::Run, fields: Value) -> Result<(), OrbitError> {
    let map: Map<String, Value> = serde_json::from_value(fields).unwrap();
    task::exec(
        &core_for_command(rt.clone()),
        task::Command::Operation(TaskVerb::Update, task::Input::new(map)),
    )
    .map(|_| ())
}

fn an_in_progress_task_with_an_active_report_gets_usable_settlement_guidance() {
    let fx = Fixture::new();
    let task = fx.add_task(
        "Return to work with a shortfall",
        TaskStatus::Review,
        &[721],
    );
    fx.report_partial_criterion(&task);
    cli_update_task(
        &fx.runtime,
        json!({
            "id": task,
            "status": "in-progress",
            "plan": "Finish criterion 2",
            TASK_CLI_OPTIONS_PARAM: {},
        }),
    )
    .expect("review can return to work with a plan");
    fx.merge(721, &task, BOT, &fx.base.clone());
    let error = fx.settle_err(&task, "in-progress active report");
    assert!(error.contains("criterion 2 partial"), "{error}");
    assert!(
        error.contains("stays in-progress") && error.contains("continue work"),
        "{error}"
    );
    assert!(
        !error.contains("approve the task") && !error.contains("held for review"),
        "{error}"
    );
    fx.assert_status(
        &task,
        TaskStatus::InProgress,
        "settlement preserves in-progress",
    );
    fx.clear_unmet_criteria(&task);
    assert_eq!(fx.settle_one(&task).pr_number, 721);
}

fn an_unmet_criteria_report_keeps_a_merged_blocked_task_blocked_with_a_usable_remedy() {
    let fx = Fixture::new();
    let task = fx.add_task("Blocked with a shortfall", TaskStatus::Blocked, &[702]);
    fx.merge(702, &task, BOT, &fx.base.clone());
    fx.report_partial_criterion(&task);
    let error = fx.settle_err(&task, "blocked active report");
    assert!(error.contains("criterion 2 partial"), "{error}");
    assert!(
        !error.contains("approve the task"),
        "approval is refused from blocked: {error}"
    );
    assert!(
        error.contains("stays blocked") && error.contains("--status in-progress"),
        "{error}"
    );
    fx.assert_status(&task, TaskStatus::Blocked, "settlement leaves it blocked");

    cli_update_task(
        &fx.runtime,
        json!({
            "id": task,
            "status": "in-progress",
            TASK_CLI_OPTIONS_PARAM: {},
        }),
    )
    .expect("authored plan admits the advertised in-progress move");
    fx.assert_status(&task, TaskStatus::InProgress, "moved back to work");
    let still_held = fx.settle_err(&task, "report stays active after moving back to work");
    assert!(still_held.contains("criterion 2 partial"), "{still_held}");
    fx.clear_unmet_criteria(&task);
    assert_eq!(fx.settle_one(&task).pr_number, 702);
    fx.assert_done(&task, "cleared report settles after returning to work");
}

fn blocked_task_without_authored_plan_recovers_via_remedy() {
    use orbit_core::app::task::TaskUpdateParams;

    for (index, missing_plan) in ["", "To be authored by executing agent at start time."]
        .into_iter()
        .enumerate()
    {
        let pr_number = 720 + index as u64;
        let fx = Fixture::new();
        let task = fx.add_task("Blocked missing plan", TaskStatus::Blocked, &[pr_number]);
        task::update_task_with_identity(
            &fx.runtime,
            &task,
            TaskUpdateParams {
                plan: Some(missing_plan.into()),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        fx.merge(pr_number, &task, BOT, &fx.base.clone());
        fx.report_partial_criterion(&task);

        let error = fx.settle_err(&task, "blocked without plan");
        assert!(error.contains("criterion 2 partial"), "{error}");
        assert!(error.contains("stays blocked"), "{error}");
        assert!(
            error.contains(&format!(
                "orbit task update {task} --status in-progress --plan"
            )) && error.contains("execution plan"),
            "{error}"
        );
        fx.assert_status(&task, TaskStatus::Blocked, "settlement leaves it blocked");

        let bare_error = cli_update_task(
            &fx.runtime,
            json!({
                "id": task,
                "status": "in-progress",
                TASK_CLI_OPTIONS_PARAM: {},
            }),
        )
        .expect_err("bare --status in-progress refuses without an authored plan")
        .to_string();
        assert!(bare_error.contains("execution plan"), "{bare_error}");
        fx.assert_status(&task, TaskStatus::Blocked, "bare move keeps blocked");

        cli_update_task(
            &fx.runtime,
            json!({
                "id": task,
                "status": "in-progress",
                "plan": "Finish criterion 2",
                TASK_CLI_OPTIONS_PARAM: {},
            }),
        )
        .expect("advertised --status in-progress --plan succeeds");
        fx.assert_status(&task, TaskStatus::InProgress, "moved to in-progress");

        cli_update_task(
            &fx.runtime,
            json!({
                "id": task,
                "plan": "",
                TASK_CLI_OPTIONS_PARAM: {},
            }),
        )
        .expect("clearing plan leaves report active");
        let still_held = fx.settle_err(&task, "report stays active after clearing plan");
        assert!(still_held.contains("criterion 2 partial"), "{still_held}");

        fx.clear_unmet_criteria(&task);
        assert_eq!(fx.settle_one(&task).pr_number, pr_number);
        fx.assert_done(&task, "eligible clearing handoff settles to done");
    }
}

#[cfg(unix)]
fn blocked_task_without_plan_and_merged_pr_recovers_via_remedy() {
    use orbit_core::app::task::TaskUpdateParams;
    use orbit_core::runtime::Run;
    use std::os::unix::fs::PermissionsExt;

    for (index, missing_plan) in ["", "To be authored by executing agent at start time."]
        .into_iter()
        .enumerate()
    {
        let pr_number = 703 + index as u64;
        let mut fx = Fixture::with_config(
            "[crews.fixture]\nprovider = \"codex\"\nmodel = \"fixture-model\"\n\
             backend = \"cli\"\n[workflow]\ndefault_crew = \"fixture\"\nbase_branch = \"main\"\n",
        );
        let root = fx._root.path().to_path_buf();
        let repo = fx.runtime.base().paths().repo_root.clone();
        let remote = root.join("origin.git");
        std::fs::create_dir_all(&remote).unwrap();
        settlement_git(&remote, &["init", "--bare", "-q"]);
        settlement_git(&repo, &["init", "-q", "-b", "main"]);
        settlement_git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/owner/repository.git",
            ],
        );
        settlement_git(
            &repo,
            &[
                "config",
                &format!("url.{}.insteadOf", remote.display()),
                "https://github.com/owner/repository.git",
            ],
        );
        settlement_git(&repo, &["add", "shared.txt"]);
        settlement_git(&repo, &["commit", "-qm", "base"]);
        let base_sha = settlement_git(&repo, &["rev-parse", "HEAD"]);
        settlement_git(&repo, &["push", "-q", "-u", "origin", "main"]);

        let pr_url = format!("https://github.com/owner/repository/pull/{pr_number}");
        let task = task::add_task(
            &fx.runtime,
            orbit_core::app::task::TaskAddParams {
                title: format!("Blocked without plan {index}"),
                description: "Stopped native publication with merged PR and shortfall".into(),
                acceptance_criteria: vec![
                    "First criterion met.".into(),
                    "Second criterion needs follow-up.".into(),
                ],
                plan: "Initial plan".into(),
                context_files: vec!["file:shared.txt".into()],
                crew: Some("fixture".into()),
                status: Some(TaskStatus::Blocked),
                external_refs: vec![ExternalRef {
                    system: "github-pr".into(),
                    id: pr_number.to_string(),
                    url: Some(pr_url.clone()),
                }],
                ..Default::default()
            },
        )
        .unwrap()
        .id;

        let branch = format!("orbit/{task}-47642870");
        settlement_git(&repo, &["checkout", "-qb", &branch]);
        std::fs::write(repo.join("shared.txt"), "candidate\n").unwrap();
        settlement_git(&repo, &["add", "shared.txt"]);
        settlement_git(&repo, &["commit", "-qm", "candidate"]);
        let head = settlement_git(&repo, &["rev-parse", "HEAD"]);
        settlement_git(&repo, &["push", "-q", "-u", "origin", &branch]);
        settlement_git(&repo, &["checkout", "-q", "main"]);

        let answer = root.join("pr.json");
        std::fs::write(
            &answer,
            json!({
                "number": pr_number,
                "state": "MERGED",
                "headRefName": branch,
                "headRefOid": head,
                "baseRefName": "main",
                "url": pr_url,
                "autoMergeRequest": null,
                "mergedAt": "2026-12-08T00:00:00Z",
                "mergeCommit": {"oid": MERGE_COMMIT},
                "mergeable": "MERGEABLE",
                "mergeStateStatus": "CLEAN",
                "statusCheckRollup": [],
                "reviewDecision": "",
                "isDraft": false,
            })
            .to_string(),
        )
        .unwrap();
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let gh = bin.join("gh");
        let gh_script = format!(
            "#!/bin/sh\n[ \"$1 $2 $3\" = \"pr view {pr_number}\" ] || exit 99\ncat '{}'\n",
            answer.display()
        );
        std::fs::write(&gh, gh_script).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .unwrap();
        let _env = orbit_common::test_env::scoped([
            ("PATH", Some(path.to_str().unwrap())),
            ("ORBIT_OPERATOR", Some("1")),
        ]);
        let rt: Run = orbit_core::test_support::with_runtime_env(
            fx.runtime.clone(),
            orbit_common::Env::capture(),
        );
        fx.runtime = rt;

        let mut source = orbit_core::test_support::EngineHost::new(&fx.runtime)
            .insert_job_run(
                "task_pr_pipeline",
                1,
                Utc::now(),
                Some(json!({"task_ids": [task], "completion": "done", "auto_fix": true})),
                None,
            )
            .unwrap();
        let mut state = PipelineState::new(
            source.run_id.clone(),
            source.job_id.clone(),
            source.input.clone().unwrap(),
        );
        let run_id = source.run_id.clone();
        let pr_str = pr_number.to_string();
        let steps = [
            (
                "worktree",
                json!({"head_ref": branch, "base_sha": base_sha, "job_run_id": run_id}),
            ),
            (
                "commit",
                json!({
                    "phase": "commit", "decision": "performed", "committed": true,
                    "task_id": task, "job_run_id": run_id,
                    "base_sha": base_sha, "commit_sha": head
                }),
            ),
            (
                "prepare_branch",
                json!({
                    "phase": "prepare", "base": "main", "base_ref": "origin/main",
                    "base_sha": base_sha, "head": branch, "head_sha": head,
                    "remote_sha": null, "sync_required": true
                }),
            ),
            (
                "sync_base",
                json!({
                    "phase": "rebase", "base": "main", "base_ref": "origin/main",
                    "base_sha": base_sha, "head": branch, "head_sha_before": head,
                    "head_sha": head, "rewritten": false, "remote_sha_before": null
                }),
            ),
            (
                "push",
                json!({
                    "phase": "push", "local_sha": head, "branch": branch,
                    "remote_sha_before": null
                }),
            ),
            (
                "pr_open",
                json!({
                    "phase": "pr_open", "pr_number": pr_str, "head": branch,
                    "base": "main", "base_ref": "origin/main", "base_sha": base_sha,
                    "pr_url": pr_url
                }),
            ),
        ];
        for (step_idx, (step_id, output)) in steps.into_iter().enumerate() {
            state.record_step(
                step_idx as u32,
                JobRunState::Success,
                Some(output.clone()),
                None,
            );
            state.record_pipeline_output(step_id, output);
            orbit_core::test_support::EngineHost::new(&fx.runtime)
                .complete_job_run_step(
                    &source.run_id,
                    &JobRunStepParams {
                        step_index: step_idx,
                        target_type: JobTargetType::Activity,
                        target_id: step_id.into(),
                        state: JobRunState::Success,
                        started_at: source.created_at,
                        finished_at: Utc::now(),
                        duration_ms: Some(1),
                        exit_code: Some(0),
                        lock_wait_ms: None,
                        agent_response_json: None,
                        error_code: None,
                        error_message: None,
                    },
                )
                .unwrap();
        }
        source.state = JobRunState::Held;
        source.finished_at = Some(Utc::now());
        let held_code = DeliveryRefusal::CheckEvidenceInconclusive
            .error_code()
            .to_string();
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .complete_job_run_step(
                &source.run_id,
                &JobRunStepParams {
                    step_index: 6,
                    target_type: JobTargetType::Job,
                    target_id: source.job_id.clone(),
                    state: JobRunState::Held,
                    started_at: source.created_at,
                    finished_at: source.finished_at.unwrap(),
                    duration_ms: None,
                    exit_code: None,
                    lock_wait_ms: None,
                    agent_response_json: None,
                    error_code: Some(held_code),
                    error_message: Some("held".into()),
                },
            )
            .unwrap();
        state.compact_for_terminal(JobRunState::Held);
        fx.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                tx.job_run()
                    .put(&fx.runtime.base().workspace_id().unwrap(), &source, None)
            })
            .unwrap();
        orbit_core::app::run::write_run_state(fx.runtime.stored(), &source.run_id, &state).unwrap();
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &task,
                TaskAutomationUpdate {
                    job_run_id: Some(source.run_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();

        task::update_task_with_identity(
            &fx.runtime,
            &task,
            TaskUpdateParams {
                plan: Some(missing_plan.into()),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        let mut merged = FakeForge::merged(
            pr_number,
            branch.clone(),
            format!("Delivers {task}.\n\nOrbit run {}", source.run_id),
            BOT,
            "main",
        );
        merged.head_sha = head.clone();
        merged.url = pr_url;
        fx.forge.0.lock().unwrap().recent.push(merged);
        fx.report_partial_criterion(&task);

        let error = fx.settle_err(&task, "held blocked task without plan and merged PR");
        assert!(error.contains("criterion 2 partial"), "{error}");
        assert!(!error.contains("approve"), "{error}");
        assert!(error.contains("stays blocked"), "{error}");
        assert!(
            error.contains(&format!(
                "orbit task update {task} --status in-progress --plan"
            )) && error.contains("execution plan"),
            "missing plan remedy must include --plan and explain prerequisite: {error}"
        );
        assert!(
            error.contains(&format!(
                "orbit task update {task} --status backlog --discard-candidate"
            )) && error.contains("merged"),
            "merged PR remedy must include --discard-candidate and explain prerequisite: {error}"
        );
        fx.assert_status(&task, TaskStatus::Blocked, "settlement leaves it blocked");

        let bare_in_progress = cli_update_task(
            &fx.runtime,
            json!({
                "id": task,
                "status": "in-progress",
                TASK_CLI_OPTIONS_PARAM: {},
            }),
        )
        .expect_err("bare --status in-progress refuses without an authored plan")
        .to_string();
        assert!(
            bare_in_progress.contains("execution plan"),
            "{bare_in_progress}"
        );
        fx.assert_status(&task, TaskStatus::Blocked, "bare in-progress keeps blocked");

        let bare_backlog = cli_update_task(
            &fx.runtime,
            json!({
                "id": task,
                "status": "backlog",
                TASK_CLI_OPTIONS_PARAM: {},
            }),
        )
        .expect_err("bare --status backlog refuses when the published PR already merged")
        .to_string();
        assert!(
            bare_backlog.contains("settle-merged") || bare_backlog.contains("--discard-candidate"),
            "{bare_backlog}"
        );
        fx.assert_status(&task, TaskStatus::Blocked, "bare backlog keeps blocked");

        if index == 0 {
            cli_update_task(
                &fx.runtime,
                json!({
                    "id": task,
                    "status": "in-progress",
                    "plan": "Complete criterion 2 docs",
                    TASK_CLI_OPTIONS_PARAM: {},
                }),
            )
            .expect("advertised --status in-progress --plan succeeds");
            fx.assert_status(&task, TaskStatus::InProgress, "moved to in-progress");

            cli_update_task(
                &fx.runtime,
                json!({
                    "id": task,
                    "plan": "",
                    TASK_CLI_OPTIONS_PARAM: {},
                }),
            )
            .expect("clearing plan succeeds while report remains");
            let still_held = fx.settle_err(&task, "report persists after clearing plan");
            assert!(still_held.contains("criterion 2 partial"), "{still_held}");
            cli_update_task(
                &fx.runtime,
                json!({
                    "id": task,
                    "status": "review",
                    TASK_CLI_OPTIONS_PARAM: {},
                }),
            )
            .expect("move to review");
        } else {
            cli_update_task(
                &fx.runtime,
                json!({
                    "id": task,
                    "status": "backlog",
                    TASK_CLI_OPTIONS_PARAM: {"discard_candidate": true},
                }),
            )
            .expect("advertised --status backlog --discard-candidate succeeds");
            fx.assert_status(&task, TaskStatus::Backlog, "moved to backlog");

            cli_update_task(
                &fx.runtime,
                json!({
                    "id": task,
                    "status": "in-progress",
                    "plan": "Re-implement criterion 2",
                    TASK_CLI_OPTIONS_PARAM: {},
                }),
            )
            .expect("backlog -> in-progress succeeds");
            let still_held = fx.settle_err(&task, "report persists across backlog discard");
            assert!(still_held.contains("criterion 2 partial"), "{still_held}");
            cli_update_task(
                &fx.runtime,
                json!({
                    "id": task,
                    "status": "review",
                    TASK_CLI_OPTIONS_PARAM: {},
                }),
            )
            .expect("move to review");
        }

        let review_held = fx.settle_err(&task, "report still holds review before clearing");
        assert!(
            review_held.contains("held for review") && review_held.contains("criterion 2 partial"),
            "{review_held}"
        );
        fx.clear_unmet_criteria(&task);
        assert_eq!(fx.settle_one(&task).pr_number, pr_number);
        fx.assert_done(&task, "eligible clearing handoff settles to done");
    }
}

fn an_unreadable_unmet_criteria_report_on_an_unclaimed_blocked_task_holds_fail_closed() {
    let fx = Fixture::new();
    let task = fx.add_task("Blocked unreadable report", TaskStatus::Blocked, &[712]);
    fx.merge(712, &task, BOT, &fx.base.clone());
    fx.report_unmet_criteria(&task, "not json");
    let error = fx.settle_err(&task, "blocked unreadable report");
    assert!(
        error.contains("held for review") && error.contains("unreadable"),
        "{error}"
    );
    assert!(
        !error.contains("orbit task update")
            && !error.contains("approve")
            && !error.contains("recover-claim"),
        "unreadable unclaimed report prints only the unreadability reason: {error}"
    );
    fx.assert_status(&task, TaskStatus::Blocked, "settlement leaves it blocked");
    assert!(
        task::approve_task(&fx.runtime, &task, None, None).is_err(),
        "review approval keeps its review-only guard"
    );
}

fn an_unreadable_unmet_criteria_report_holds_settlement_fail_closed() {
    let fx = Fixture::new();
    let task = fx.add_task("Unreadable report", TaskStatus::Review, &[711]);
    fx.merge(711, &task, BOT, &fx.base.clone());
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    fx.report_unmet_criteria(&task, "not json");
    assert_unmet_hold_everywhere(&fx, &task, "unreadable", "unreadable report");
    // An older readable clearing report must not shadow the unreadable newest.
    fx.clear_unmet_criteria(&task);
    fx.report_unmet_criteria(&task, "{\"run_id\":\"r\"}");
    assert_unmet_hold_everywhere(&fx, &task, "unreadable", "newest unreadable");
}

fn a_revoked_handoff_with_an_unmet_criteria_report_settles_only_once_cleared() {
    // Each row: an earlier delivery's report, recorded before the claim binds
    // (a bound claim refuses the owner's history writes), and the unmet
    // criteria the claimed handoff carries. The owner records the handoff's
    // list on acceptance, so an all-met handoff clears any earlier report,
    // an unreadable one included.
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
    for (index, (earlier, carried, held)) in reports.into_iter().enumerate() {
        let fx = Fixture::new();
        let number = 4931 + index as u64;
        *fx.report_before_claim.borrow_mut() = earlier;
        *fx.handoff_unmet_criteria.borrow_mut() = carried;
        let handoff = fx.handed_off(number, Authority::Revoked);
        let task = handoff.task.as_str();
        fx.merge(number, task, "alice", LANDING);
        match held {
            Some(expected) => {
                let error = fx.settle_err(task, "revoked handoff");
                assert!(
                    !error.to_ascii_lowercase().contains("approve"),
                    "revoked handoff hold must not suggest ordinary approval: {error}"
                );
                assert!(
                    error.contains(&format!(
                        "orbit task recover-claim {} --phase handed_off --status",
                        handoff.claim_id
                    )),
                    "revoked handoff hold must suggest claim recovery: {error}"
                );
                assert!(
                    task::approve_task(&fx.runtime, task, None, None).is_err(),
                    "ordinary approval must fail while the handed_off claim owns the task"
                );
                assert_unmet_hold_everywhere(&fx, task, expected, "revoked handoff");
                fx.assert_phase(
                    &handoff.claim_id,
                    ExecutionClaimPhase::HandedOff,
                    "the claim stays handed off while held",
                );
            }
            None => {
                assert_eq!(fx.settle_one(task).pr_number, number);
                fx.assert_done(task, "a cleared report settles the revoked handoff");
            }
        }
    }
}

fn a_revoked_handoff_held_for_unmet_criteria_recovers_through_the_suggested_claim_command() {
    for (index, target) in [TaskStatus::Done, TaskStatus::Blocked]
        .into_iter()
        .enumerate()
    {
        let fx = Fixture::new();
        let number = 4961 + index as u64;
        *fx.handoff_unmet_criteria.borrow_mut() = Some(partial_criterion());
        let handoff = fx.handed_off(number, Authority::Revoked);
        let task = handoff.task.as_str();
        fx.merge(number, task, "alice", LANDING);

        let refusal = fx.settle_err(task, "revoked handoff with unmet criteria");
        assert!(
            refusal.contains("held for review") && refusal.contains("criterion 2 partial"),
            "{refusal}"
        );
        assert!(
            !refusal.to_ascii_lowercase().contains("approve"),
            "{refusal}"
        );
        assert!(
            refusal.contains(&format!(
                "orbit task recover-claim {} --phase handed_off --status done --reason <reason> \
                 --request <key>",
                handoff.claim_id
            )),
            "{refusal}"
        );
        let approval_refusal = task::approve_task(&fx.runtime, task, None, None)
            .expect_err("ordinary approval refuses under a handed_off claim")
            .to_string();
        assert!(
            approval_refusal.contains("active execution claim"),
            "{approval_refusal}"
        );
        fx.assert_phase(
            &handoff.claim_id,
            ExecutionClaimPhase::HandedOff,
            "refusals leave claim ownership intact",
        );
        fx.assert_status(task, TaskStatus::Review, "refusals leave task in review");

        let recovered = orbit_core::app::review::recover_claim_as_operator(
            &fx.runtime,
            &handoff.claim_id,
            "handed_off",
            target,
            "operator",
            "operator disposition for held delivery",
            ("operator-recover", &format!("recover-held-{index}")),
        )
        .expect("suggested recover-claim remedy succeeds");
        assert_eq!(recovered["phase"], "revoked", "{recovered}");
        assert_eq!(recovered["task_status"], target.to_string(), "{recovered}");
        fx.assert_phase(&handoff.claim_id, ExecutionClaimPhase::Revoked, "recovered");
        fx.assert_status(task, target, "recovered target status");
    }
}

fn approving_a_task_held_for_unmet_criteria_reaches_done() {
    let fx = Fixture::new();
    let task = fx.add_task("Accepted shortfall", TaskStatus::Review, &[]);
    fx.report_partial_criterion(&task);
    task::approve_task(&fx.runtime, &task, None, None).expect("approval releases the hold");
    fx.assert_done(&task, "operator approval");
}

fn clock_tick_forge_failure_does_not_fail_the_tick() {
    let fx = Fixture::new();
    let task = fx.add_task("Tick forge down", TaskStatus::Blocked, &[621]);
    fx.merge(621, &task, BOT, &fx.base.clone());
    fx.set_forge_down(true);
    let outcome = tick(&fx, false, false);
    assert!(outcome.external_merge_settlements.is_empty(), "{outcome:?}");
    fx.assert_status(&task, TaskStatus::Blocked, "forge down stays blocked");
    fx.set_forge_down(false);
    let outcome = tick(&fx, false, false);
    assert_eq!(
        outcome.external_merge_settlements.len(),
        1,
        "forge recovered settles one"
    );
    fx.assert_done(&task, "forge recovered done");
}

fn stopped_handoff_settles_a_deleted_branch_after_two_operator_updates() {
    for foreign in [false, true] {
        let fx = Fixture::with_config(
            "[workflow]\nbase_branch = \"release-landing\"\ndistributed_completion = \"done\"\n",
        );
        let handoff = fx.handed_off(4938, Authority::Stopped);
        let repo = fx.runtime.base().paths().repo_root.clone();
        let accepted =
            orbit_core::app::review::accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id)
                .unwrap();
        let candidate = &accepted.handoff.candidate;
        let remote = fx._root.path().join("remote.git");
        let remote_str = remote.to_str().unwrap().to_string();
        settlement_git(&repo, &["clone", "-q", "--bare", ".", &remote_str]);
        let mut head = candidate.candidate.commit.clone();
        for update in 1..=2 {
            let msg = format!("base update {update}");
            let base = commit_tree(&remote, &tree_of(&remote, LANDING), &[LANDING], &msg);
            update_ref(&remote, &format!("refs/heads/{LANDING}"), &base);
            let tree = settlement_git(&remote, &["merge-tree", "--write-tree", &head, &base]);
            head = commit_tree(&remote, &tree, &[&head, &base], "operator base update");
        }
        if foreign {
            let tree = tree_of(&remote, &head);
            head = commit_tree(&remote, &tree, &[&head], "foreign source commit");
        }
        let merge = commit_tree(
            &remote,
            &tree_of(&remote, &head),
            &[LANDING],
            "external squash merge",
        );
        update_ref(&remote, &format!("refs/heads/{LANDING}"), &merge);
        update_ref(&remote, "refs/pull/4938/head", &head);
        let branch_ref = format!("refs/heads/{}", candidate.source_branch);
        settlement_git(&remote, &["update-ref", "-d", &branch_ref]);
        settlement_git(&repo, &["remote", "add", "origin", &remote_str]);
        let absent = crate::git_test_support::command()
            .args(["cat-file", "-e", &head])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            !absent.status.success(),
            "updated PR head starts outside the owner checkout"
        );
        fx.merge(4938, &handoff.task, "alice", LANDING);
        {
            let mut state = fx.forge.0.lock().unwrap();
            state.recent[0].head_sha = head.clone();
            state.recent[0].merge_commit = merge.clone();
        }
        let result = fx.settle_all();
        if foreign {
            assert!(result.is_empty(), "foreign: settles nothing");
            let error = fx.settle_err(&handoff.task, "foreign refuses");
            assert!(error.contains("reconcile_review"), "{error}");
            fx.assert_status(&handoff.task, TaskStatus::Review, "foreign stays review");
            fx.assert_phase(
                &handoff.claim_id,
                ExecutionClaimPhase::HandedOff,
                "foreign handed off",
            );
            // Replay the real refusal on a review task to exercise the public
            // attention projection while the original claim remains protected.
            let attention_task = fx.add_task("Refusal projection", TaskStatus::Review, &[]);
            let refusal = task::MergeSettlementRefusal {
                code: task::MergeSettlementRefusalCode::UnverifiedMergedHead,
                pull_request: 4938,
                head_sha: head.clone(),
                merge_commit: Some(merge.clone()),
                reason: error,
            };
            orbit_core::test_support::EngineHost::new(&fx.runtime)
                .apply_task_automation_update(
                    &attention_task,
                    TaskAutomationUpdate {
                        append_history: vec![
                            orbit_types::task::TaskHistoryEntry::new(
                                Utc::now(),
                                "system",
                                task::MERGE_SETTLEMENT_REFUSED_EVENT,
                            )
                            .with_note(Some(serde_json::to_string(&refusal).unwrap())),
                        ],
                        ..Default::default()
                    },
                )
                .unwrap();
            let session = orbit_types::tool::ToolSessionContext {
                effective_capabilities: [orbit_types::tool::McpCapability::Operator].into(),
                ..Default::default()
            };
            let response =
                orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
                    &fx.runtime,
                    "orbit.attention",
                    json!({"kind": "merge_settlement_refused", "task": attention_task}),
                    None,
                    None,
                    orbit_core::adapter::command::ToolEntryPoint::Mcp,
                    session,
                )
                .unwrap()
                .value;
            assert_eq!(response["degraded"], json!([]));
            let item = &response["items"][0];
            assert_eq!(
                item["detail"]["code"], "unverified_merged_head",
                "{response}"
            );
            assert!(
                item["next"]["command"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("task reconcile-review inspect {}", attention_task)),
                "{item}"
            );
            assert!(
                item["next"]["also"].as_array().unwrap().iter().all(|alt| {
                    let command = alt["command"].as_str().unwrap_or_default();
                    !command.contains("--approve") && !command.contains("settle-merged")
                }),
                "{item}"
            );
        } else {
            assert_eq!(result.len(), 1, "stopped settles one");
            fx.assert_done(&handoff.task, "stopped done");
            fx.assert_phase(
                &handoff.claim_id,
                ExecutionClaimPhase::Landed,
                "stopped landed",
            );
            assert_eq!(
                landing::landing_attempts(fx.runtime.stored()).unwrap()[0].state,
                LandingAttemptState::Merged,
                "stopped attempt merged"
            );
            assert_eq!(
                orbit_core::app::review::landing_start_requests(fx.runtime.stored()).unwrap()[0]
                    .state,
                LandingStartState::Completed,
                "stopped request completed"
            );
            let settled_entry = task::get_task_history(fx.runtime.stored(), &handoff.task)
                .unwrap()
                .into_iter()
                .find(|r| r.event == EXTERNAL_MERGE_SETTLED_EVENT)
                .expect("stopped history records external_merge_settled");
            let note = settled_entry.note.as_deref().expect("stopped note");
            assert!(
                note.ends_with(&format!(
                    " outside Orbit; verified accepted candidate plus base merges at head {head}"
                )),
                "stopped history keeps byte-identical verified-head suffix: {note}"
            );
            let expected = ExternalMergeSettlementEvidence {
                pr_number: 4938,
                base_branch: LANDING.into(),
                merge_commit: merge.clone(),
            };
            assert_eq!(
                settled_entry.decision,
                Some(TaskDecision::ExternalMergeSettled(expected.clone())),
                "stopped verified-head settlement attaches typed evidence"
            );
            assert_eq!(
                ExternalMergeSettlementEvidence::from_history_entry(&settled_entry),
                Some(expected.clone()),
                "typed reader resolves verified-head settlement"
            );
            let legacy_entry = orbit_types::task::TaskHistoryEntry {
                decision: None,
                ..settled_entry
            };
            assert_eq!(
                ExternalMergeSettlementEvidence::from_history_entry(&legacy_entry),
                Some(expected),
                "legacy compatibility reader resolves historical verified-head suffix"
            );
        }
    }
}

crate::scenario_table!(
    mergeability_unknown_landing,
    land_waits_out_unknown_mergeability_then_merges,
    land_refuses_unknown_mergeability_after_the_budget,
    land_refuses_a_conflicting_pull_request_immediately,
    land_refuses_a_pull_request_retargeted_before_merge,
);

fn land_err(fx: &Fixture, task: &str, case: &str) -> String {
    task::land_task_pull_request(&fx.runtime, task, Some("operator"))
        .expect_err(case)
        .to_string()
}

fn land_waits_out_unknown_mergeability_then_merges() {
    let _wait = virtual_mergeability_wait();
    let (fx, forge, task) = mergeability_land(
        &[
            MergeabilityAnswer::Unknown,
            MergeabilityAnswer::Unknown,
            MergeabilityAnswer::Mergeable,
        ],
        MergeabilityAnswer::Mergeable,
    );
    let started = Instant::now();
    let landed = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
        .expect("unknown mergeability yields to a later mergeable read");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the budget advanced without sleeping"
    );
    assert_eq!(
        (landed.pull_request, &landed.merge_commit, landed.status),
        (LAND_PR, &MERGE_COMMIT.to_string(), TaskStatus::Done),
        "landed identity"
    );
    assert!(landed.settlement_pending.is_none(), "{landed:?}");
    assert_eq!(
        forge.reads(),
        4,
        "two unknown reads, one mergeable, then the base reread before the merge"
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
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Unknown);
    let started = Instant::now();
    let message = land_err(
        &fx,
        &task,
        "the budget refuses a pull request that stays unknown",
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the budget advanced without sleeping"
    );
    assert!(
        message.contains("task_landing_refused")
            && message.contains(&format!("pull request #{LAND_PR} mergeability is unknown")),
        "{message}"
    );
    assert_eq!(forge.reads(), 6, "the fixed budget is six reads");
    assert!(
        forge.merges().is_empty(),
        "unknown mergeability never merges"
    );
    fx.assert_status(&task, TaskStatus::Review, "budget refusal stays review");
}

fn land_refuses_a_conflicting_pull_request_immediately() {
    let _wait = virtual_mergeability_wait();
    let (fx, forge, task) = mergeability_land(
        &[MergeabilityAnswer::Conflicting],
        MergeabilityAnswer::Mergeable,
    );
    let started = Instant::now();
    let message = land_err(&fx, &task, "a conflict is a refusal");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "a conflict does not wait"
    );
    assert!(
        message.contains("task_landing_refused")
            && message.contains(&format!("pull request #{LAND_PR} conflicts with its base")),
        "{message}"
    );
    assert!(
        !message.contains("mergeability is unknown"),
        "a conflict is not the unknown-mergeability refusal: {message}"
    );
    assert_eq!(forge.reads(), 1, "a conflict is refused on the first read");
    assert!(forge.merges().is_empty(), "conflict never merges");
    fx.assert_status(&task, TaskStatus::Review, "conflict stays review");
}

fn land_refuses_a_pull_request_retargeted_before_merge() {
    let _wait = virtual_mergeability_wait();
    let (fx, forge, task) = mergeability_land(
        &[MergeabilityAnswer::Unknown, MergeabilityAnswer::Mergeable],
        MergeabilityAnswer::Mergeable,
    );
    let stable = fx.base.clone();
    forge.script_base_answers(&[&stable, "other-branch"], "other-branch");
    let message = land_err(
        &fx,
        &task,
        "a pull request retargeted before merge is refused",
    );
    assert!(
        message.contains("task_landing_refused") && message.contains("other-branch"),
        "{message}"
    );
    assert!(forge.merges().is_empty(), "retargeted PR must never merge");
    fx.assert_status(&task, TaskStatus::Review, "retargeted PR stays review");

    forge.script_base_answers(&[], &stable);
    let landed = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
        .expect("a stable eligible target still lands");
    assert_eq!(landed.status, TaskStatus::Done);
    assert_eq!(forge.merges(), vec![(LAND_PR, LAND_HEAD.to_string())]);
    fx.assert_done(&task, "restored target lands and settles");
}
