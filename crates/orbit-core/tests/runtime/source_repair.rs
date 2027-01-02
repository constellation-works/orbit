//! Cancelled owner-local source recovery through the public tool/runtime carrier.
#![cfg(unix)]

#[path = "admission_recovery_context.rs"]
mod admission_recovery_context;
#[path = "source_repair/admission_write_back.rs"]
mod admission_write_back;
#[path = "source_repair/adoption_conflict.rs"]
mod adoption_conflict;
#[path = "source_repair/association.rs"]
mod association;
#[path = "source_repair/base_only_merge.rs"]
mod base_only_merge;
#[path = "source_repair/board_decision.rs"]
mod board_decision;
#[path = "source_repair/carried_hold_evidence.rs"]
mod carried_hold_evidence;
#[path = "source_repair/completion.rs"]
mod completion;
#[path = "source_repair/completion_hold_continuity.rs"]
mod completion_hold_continuity;
#[path = "source_repair/completion_hold_stop.rs"]
mod completion_hold_stop;
#[path = "source_repair/crew_redraw.rs"]
mod crew_redraw;
#[path = "source_repair/decision_answer.rs"]
mod decision_answer;
#[path = "source_repair/decision_read_lock.rs"]
mod decision_read_lock;
#[path = "source_repair/desktop_native.rs"]
mod desktop_native;
#[path = "source_repair/discarded_successors.rs"]
mod discarded_successors;
#[path = "source_repair/escalated_publication.rs"]
pub(crate) mod escalated_publication;
#[path = "source_repair/failed_publication.rs"]
mod failed_publication;
#[path = "source_repair/failed_successors.rs"]
mod failed_successors;
#[path = "source_repair/fixture.rs"]
mod fixture;
#[path = "source_repair/generations.rs"]
mod generations;
#[path = "source_repair/handoff_landing.rs"]
mod handoff_landing;
#[path = "source_repair/handoff_requeue.rs"]
mod handoff_requeue;
#[path = "source_repair/held_backlog_act.rs"]
mod held_backlog_act;
#[path = "source_repair/held_observation.rs"]
mod held_observation;
#[path = "source_repair/held_publication.rs"]
mod held_publication;
#[path = "source_repair/inline_completion_retry.rs"]
mod inline_completion_retry;
#[path = "source_repair/inline_publication.rs"]
mod inline_publication;
#[path = "source_repair/pre_worktree_recovery.rs"]
mod pre_worktree_recovery;
#[path = "source_repair/preflight.rs"]
mod preflight;
#[path = "source_repair/publication.rs"]
mod publication;
#[path = "source_repair/publication_quota.rs"]
mod publication_quota;
#[path = "source_repair/published_owner.rs"]
mod published_owner;
#[path = "source_repair/published_pilot.rs"]
mod published_pilot;
#[path = "source_repair/published_pull_hold.rs"]
mod published_pull_hold;
#[path = "source_repair/published_settlement.rs"]
mod published_settlement;
#[path = "source_repair/reconciliation.rs"]
mod reconciliation;
#[path = "source_repair/repair_reservations.rs"]
mod repair_reservations;
#[path = "source_repair/replay.rs"]
mod replay;
#[path = "source_repair/requeue_command.rs"]
mod requeue_command;
#[path = "source_repair/resumed_in_place.rs"]
mod resumed_in_place;
#[path = "source_repair/resumed_recovery.rs"]
mod resumed_recovery;
#[path = "source_repair/retained_edit.rs"]
mod retained_edit;
#[path = "source_repair/retired_failure_handoff.rs"]
mod retired_failure_handoff;
#[path = "source_repair/review_requeue.rs"]
mod review_requeue;
#[path = "source_repair/reviewer_push.rs"]
mod reviewer_push;
#[path = "source_repair/reviewers.rs"]
mod reviewers;
#[path = "source_repair/unresumable_requeue.rs"]
mod unresumable_requeue;

use chrono::Utc;
use orbit_core::app::task;
use orbit_engine::Dispatch;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_engine::execute_deterministic_action;
use orbit_types::task::{DecisionRequest, TaskStatus};
use orbit_types::workflow::JobRunState;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;

use admission_write_back::{
    acceptance_criterion_change_after_write_back_refuses_task_meaning,
    context_files_change_after_write_back_refuses_task_meaning,
    description_change_after_write_back_refuses_task_meaning,
    non_system_crew_change_after_write_back_refuses_task_meaning,
    provider_limit_draw_from_unset_crew_passes_candidate_resume,
    provider_limit_write_back_passes_candidate_resume,
    system_crew_assignment_outside_this_admission_refuses_task_meaning,
    unknown_before_crew_write_back_refuses_task_meaning,
    unreadable_system_link_refuses_task_meaning, unset_crew_write_back_passes_candidate_resume,
};
use completion::base_wait::{
    completion_requeues_under_base_wait_before_asking_recovery,
    dismiss_of_a_wait_review_closed_mid_press_reports_the_request_state,
    expired_published_base_wait_settles_through_its_options,
    published_base_wait_past_the_requeue_bound_offers_a_settleable_answer,
    push_without_pr_open_past_the_requeue_bound_qualifies_wait_guidance,
    resident_dismiss_of_a_published_wait_review_is_refused_without_a_forge_read,
    shown_wait_advice_is_dropped_when_the_task_leaves_blocked_mid_read,
};
use completion::mutation::{
    enabled_completion_refuses_repair_and_mutation_provenance,
    expired_completion_budget_never_merges,
};
use completion::policy::{
    candidate_drift_refuses_equivalent_policy_retry, equivalent_policy_drift_retries_observation,
    relevant_policy_drift_preserves_publication,
};
use completion::post_sync::{
    rewritten_candidate_with_both_command_kinds_validates_the_ordered_list,
    rewritten_candidate_with_only_post_sync_checks_retries_completion,
};
use completion::prerequisite::{
    later_prerequisite_read_failure_resumes_only_completion,
    managed_rebase_required_check_outage_retries_completion,
    permanent_required_check_and_merge_capability_answers_do_not_resume,
    prerequisite_read_after_mutation_provenance_never_resumes,
    transient_required_check_and_merge_capability_reads_resume_completion,
};
use completion::quota::{
    declined_quota_record_holds_the_run_without_a_record,
    drain_recovery_stops_when_the_head_or_base_changes,
    drain_resumes_an_unsent_merge_after_its_reset_and_lands,
    resident_quota_recovery_respects_operator_decisions, resident_resumes_expired_core_hold_once,
    source_repair_observation_holds_adapt_guidance,
};
use completion::{
    changed_base_gets_fresh_native_validation, completion_observation_requires_a_stopped_owner,
    completion_reuse_refuses_drift, concurrent_and_lost_admission_keep_one_completion_budget,
    configured_review_requires_unchanged_host_certificate,
    empty_requirements_still_bind_completion_policy,
    managed_sync_recovery_refuses_unproven_or_changed_evidence,
    moved_base_and_empty_requirements_retry_unchanged_completion,
    recovered_prepared_base_requires_certified_sync,
    refreshed_preparation_retry_admits_unchanged_and_refuses_drift,
    refused_receipts_stop_before_agent_or_republication,
    repeated_observation_failure_holds_after_one_retry,
    timing_alias_rewrites_preserve_published_completion_authentication,
    unchanged_publication_retries_only_completion,
    unknown_merge_reply_is_reconciled_without_republication,
};
use crew_redraw::{
    crew_redraws_keep_every_other_adoption_refusal,
    provider_limit_write_back_keeps_the_preserved_publication_adoptable,
    provider_limit_write_back_refuses_unrelated_crew_and_meaning_changes,
    system_crew_redraws_keep_the_preserved_publication_adoptable,
};
use discarded_successors::{
    discard_across_successors_keeps_every_refusal, discard_survives_unpublished_stopped_successors,
    unbound_published_candidate_resume_holds_the_run,
};
use failed_successors::{
    failed_pre_adoption_chain_rebinds_the_original_publication,
    failed_successor_chain_keeps_every_neighboring_refusal,
};
use fixture::{Fixture, git, with_steady_source_clock};
use generations::cancelled_published_repair_accepts_fresh_generation;
use published_owner::{
    adopting_run_refuses_a_head_it_did_not_record,
    auto_fix_advanced_publication_is_adopted_at_its_recorded_head,
    deferred_resumed_runs_behind_one_holder_take_the_footprint_in_turn,
    failed_requeued_direct_publisher_retains_authority_and_drift_refusals,
    failed_requeued_publisher_is_inspected_and_submitted_without_a_successor,
    failure_handoff_push_counts_only_once_the_push_step_records_it,
    footprint_held_resume_before_a_commit_keeps_the_pull_request,
    footprint_held_resume_keeps_the_preserved_publication,
    legacy_publication_behind_a_stopped_successor_cannot_start_fresh,
    operator_shipped_published_requeue_overrides_held_local_lock,
    published_completion_requeue_adopts_without_reimplementation,
    published_requeue_is_admitted_past_held_locks_and_reuses_its_pr,
    published_requeue_refuses_changed_scope_head_and_incomplete_source,
    resumed_adopted_pr_passes_pr_open_and_reuses_pr,
    resumed_adopted_pr_retains_every_authority_refusal,
    resumed_run_accepts_only_a_head_its_delivery_recorded,
    settled_wait_does_not_refuse_a_later_recorded_repair,
    source_repair_hold_blocks_only_an_in_progress_task,
    stopped_successor_is_explicitly_bound_when_repairing_older_publication,
    unrecorded_publication_move_is_refused, unsettled_wait_refuses_a_later_head,
};
use published_pilot::{
    kept_delivery_still_holds_or_refuses_every_independent_pilot_and_publication_guard,
    requeued_failure_handoffs_keep_pilots_off_only_while_adoptable,
    stale_feasibility_rules_keep_pilots_off_kept_deliveries_and_adopt_pr,
};
use published_pull_hold::a_preserved_publication_is_held_from_claims_for_the_owner_run;
use replay::lost_spawn_reply_reconciles_the_reserved_run_after_older_retries;
use unresumable_requeue::{
    candidate_resume_identity_refusals_name_their_predicate,
    completion_retry_cannot_requeue_under_a_different_publication_owner,
    missing_receipt_resumable_run_names_resume_and_never_recommends_refused_or_discard,
    requeue_refuses_a_publication_candidate_resume_would_refuse,
    requeue_refuses_a_push_with_no_pr_open_checkpoint,
    requeue_reports_unreadable_source_definition,
};

fn cancelled_candidate_requires_explicit_intent_and_continues_same_branch() {
    let f = Fixture::new();
    let error = orbit_core::app::run::submit_resume_run(
        &f.runtime,
        &f.source.run_id,
        Some("operator"),
        None,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("cancelled"),
        "generic resume retains its terminal-state boundary: {error}"
    );
    let crew_source = task::get_task(f.runtime.stored(), &f.task)
        .unwrap()
        .crew_source;
    let input = f.submit(f.inspect());
    let result = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        input.clone(),
    )
    .unwrap();
    let id = result["run_id"].as_str().unwrap();
    let run = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id).unwrap();
    assert_eq!(
        run.retry_source_run_id.as_deref(),
        Some(f.source.run_id.as_str())
    );
    assert_eq!(
        run.input.as_ref().unwrap()["crew_selection"]["source"],
        json!(crew_source),
        "source recovery must retain normal crew provenance, not invent an explicit override"
    );
    let reserved = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == "source_repair_reserved")
        .unwrap();
    assert!(
        reserved.at <= run.created_at,
        "authority must be durable before run admission"
    );
    assert_eq!(run.input.as_ref().unwrap()["completion"], "review");
    assert_eq!(run.input.as_ref().unwrap()["auto_fix"], false);
    let state = orbit_core::app::run::read_run_state(f.runtime.stored(), id)
        .unwrap()
        .unwrap();
    assert!(
        state.step_states.is_empty(),
        "no review/validation/commit checkpoint is inherited"
    );
    let replay = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        input.clone(),
    )
    .unwrap();
    assert_eq!(replay["run_id"], id);
    assert_eq!(replay["replayed"], true);
    let mut changed = input;
    changed["source_repair"]["diagnosis"] = json!("different authority");
    assert!(
        orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            changed
        )
        .unwrap_err()
        .to_string()
        .contains("different input")
    );
    assert!(
        orbit_core::app::run::submit_resume_run(&f.runtime, id, Some("operator"), None)
            .unwrap_err()
            .to_string()
            .contains("one attempt")
    );
    f.start_actions(id);
    let setup = f.action(
        "worktree_setup",
        json!({"job_run_id":id,"task_ids":[f.task],"base":"main","base_sync":"remote"}),
    );
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    // Linked worktrees share origin but not per-worktree URL rewriting config.
    let resumed=f.action("candidate_resume",json!({"job_run_id":id,"task_ids":[f.task],"workspace_path":checkout,"base_sha":setup["base_sha"],"prior_job_run_id":f.source.run_id}));
    assert_eq!(resumed["implement"], true);
    assert_eq!(resumed["repair"]["trigger"], "continuation");
    assert!(
        resumed["repair"]["output"]
            .as_str()
            .unwrap()
            .contains("E0603")
    );
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["reused_head_sha"], f.head);
    assert_eq!(resumed["prior_pull_request"], "17");
    assert_eq!(git(&checkout, &["branch", "--show-current"]), f.branch);
    assert_eq!(
        std::fs::read_to_string(checkout.join("source.txt")).unwrap(),
        "candidate needing repair\n"
    );
    assert_eq!(
        git(
            &f.repo,
            &["ls-remote", "origin", &format!("refs/heads/{}", f.branch)]
        )
        .split_whitespace()
        .next(),
        Some(f.head.as_str())
    );
    f.assert_original();
}

fn cancelled_admission_refuses_identity_liveness_lease_and_evidence_drift() {
    for case in [
        "scope",
        "footprint",
        "binding",
        "binding_task",
        "binding_pr",
        "binding_repo",
        "claimed_input",
        "before_head",
        "after_head",
        "checkpoint_base",
        "checkpoint_pr",
        "checkpoint_branch",
        "checkpoint_lease",
        "push_lease",
        "rewrite_flag",
        "checkpoint_state",
        "checkpoint_copy",
        "missing_prepare",
        "host_action",
        "live",
        "local_head",
        "remote_head",
        "closed",
        "merged",
        "merged_at",
        "merge_intent",
        "missing_intent",
        "wrong_pr",
        "wrong_repo",
        "wrong_branch",
        "wrong_base",
        "missing_checkpoint",
        "foreign",
        "rebound",
    ] {
        let expected = match case {
            "scope" | "footprint" | "binding" | "binding_pr" | "binding_repo" => "binding is stale",
            "binding_task" => "request and binding identify different source or task",
            "claimed_input" | "foreign" | "rebound" => {
                "requires the exact owner-local single-task run"
            }
            "before_head" | "checkpoint_base" | "checkpoint_branch" | "checkpoint_lease"
            | "push_lease" | "checkpoint_copy" => "task, source branch and published PR disagree",
            "after_head" => "initial publication lacks authenticated review provenance",
            "checkpoint_pr" => "task PR association is missing",
            "rewrite_flag" => "authenticated prepare/rebase commit chain is inconsistent",
            "checkpoint_state" => "prepare_branch checkpoint is not authenticated success",
            "missing_prepare" => "source lacks prepare_branch evidence",
            "host_action" => "prepare_branch is not the authenticated host pr_prepare action",
            "live" => "requires a conclusively stopped task PR pipeline",
            "local_head" => "retained local branch moved",
            "remote_head" => "published branch lease drifted or disappeared",
            "closed" | "merged" | "merged_at" | "merge_intent" | "missing_intent" | "wrong_pr"
            | "wrong_repo" | "wrong_branch" | "wrong_base" => {
                "provider PR identity changed, closed/merged, or automatic merge intent is uncertain"
            }
            "missing_checkpoint" => "source lacks push evidence",
            _ => unreachable!("unknown case: {case}"),
        };
        let mut f = Fixture::new();
        let binding = f.inspect();
        let input = f.submit(binding);
        match case {
            "scope" | "footprint" => {
                task::update_task_with_identity(
                    &f.runtime,
                    &f.task,
                    orbit_core::app::task::TaskUpdateParams {
                        description: (case == "scope").then(|| "new work".into()),
                        context_files: (case == "footprint")
                            .then(|| vec!["file:source.txt".into()]),
                        ..Default::default()
                    },
                    None,
                    Some("codex".into()),
                )
                .unwrap();
            }
            "claimed_input" => {
                f.source.input.as_mut().unwrap()["claimed"] = json!(true);
                f.runtime
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .write(|tx| {
                        tx.job_run()
                            .put(&f.runtime.base().workspace_id().unwrap(), &f.source, None)
                    })
                    .unwrap();
            }
            "host_action" => {
                let path = f
                    ._root
                    .path()
                    .join("global/resources/jobs/task_pr_pipeline.yaml");
                let yaml = std::fs::read_to_string(&path).unwrap();
                std::fs::write(
                    path,
                    yaml.replace(
                        "id: prepare_branch, target: 'activity:pr_prepare'",
                        "id: prepare_branch, target: 'activity:git_rebase'",
                    ),
                )
                .unwrap();
            }
            "before_head" | "after_head" | "checkpoint_base" | "checkpoint_pr"
            | "checkpoint_branch" | "checkpoint_lease" | "push_lease" | "rewrite_flag"
            | "checkpoint_state" | "checkpoint_copy" | "missing_prepare" => {
                let (step, index, field, value) = match case {
                    "before_head" => ("sync_base", 3, "head_sha_before", json!(f.base)),
                    "after_head" => ("sync_base", 3, "head_sha", json!(f.base)),
                    "checkpoint_base" => ("sync_base", 3, "base_sha", json!(f.head)),
                    "checkpoint_pr" => ("pr_open", 5, "pr_number", json!("18")),
                    "checkpoint_branch" => ("push", 4, "branch", json!("foreign")),
                    "checkpoint_lease" => ("sync_base", 3, "remote_sha_before", json!(f.base)),
                    "push_lease" => ("push", 4, "remote_sha_before", json!(f.base)),
                    "rewrite_flag" => ("sync_base", 3, "rewritten", json!(false)),
                    _ => ("prepare_branch", 2, "head_sha", json!(f.base)),
                };
                if case == "missing_prepare" {
                    f.state.pipeline.as_object_mut().unwrap().remove(step);
                } else if case == "checkpoint_state" {
                    f.state.step_states.insert(index, JobRunState::Failed);
                } else {
                    f.state.pipeline[step][field] = value;
                    if case != "checkpoint_copy" {
                        f.state
                            .step_outputs
                            .insert(index, f.state.pipeline[step].clone());
                    }
                }
                orbit_core::app::run::write_run_state(
                    f.runtime.stored(),
                    &f.source.run_id,
                    &f.state,
                )
                .unwrap();
                // Re-inspection also refuses a self-consistent but foreign chain.
                let error = orbit_core::adapter::tool_execution::run_tool_as_human(
                    &f.runtime,
                    "orbit.workflow.run.resume",
                    f.request("inspect"),
                )
                .unwrap_err();
                assert!(
                    error.to_string().contains(expected),
                    "inspect {case}: {error}"
                );
            }
            "binding" | "binding_task" | "binding_pr" | "binding_repo" => {
                let mut input = input.clone();
                let (field, value) = match case {
                    "binding_task" => ("task_id", "foreign-task".into()),
                    "binding_pr" => ("pull_request", "18".into()),
                    "binding_repo" => ("repository", "foreign/repository".into()),
                    _ => ("head_sha", "a".repeat(40)),
                };
                input["source_repair"]["binding"][field] = json!(value);
                let error = orbit_core::adapter::tool_execution::run_tool_as_human(
                    &f.runtime,
                    "orbit.workflow.run.resume",
                    input,
                )
                .unwrap_err();
                assert!(
                    error.to_string().contains(expected),
                    "submit {case}: {error}"
                );
                assert!(
                    !task::get_task_history(f.runtime.stored(), &f.task)
                        .unwrap()
                        .iter()
                        .any(|e| e.event == "source_repair_reserved"),
                    "{case} must leave no reservation"
                );
                continue;
            }
            "live" => {
                f.source.pid = Some(std::process::id());
                f.runtime
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .write(|tx| {
                        tx.job_run()
                            .put(&f.runtime.base().workspace_id().unwrap(), &f.source, None)
                    })
                    .unwrap();
            }
            "local_head" => {
                git(&f.repo, &["reset", "--hard", &f.base]);
            }
            "remote_head" => {
                git(
                    &f.repo,
                    &[
                        "push",
                        "-q",
                        "--force",
                        "origin",
                        &format!("{}:refs/heads/{}", f.base, f.branch),
                    ],
                );
            }
            "missing_checkpoint" => {
                f.state.pipeline.as_object_mut().unwrap().remove("push");
                orbit_core::app::run::write_run_state(
                    f.runtime.stored(),
                    &f.source.run_id,
                    &f.state,
                )
                .unwrap();
            }
            "foreign" => {
                // The normal upsert preserves the trusted origin. Corrupt it
                // explicitly as hostile persisted evidence for this boundary case.
                f.runtime
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .with_transaction(|tx| {
                        tx.connection()
                            .execute(
                                "UPDATE job_runs SET executed_on_json = ?1 WHERE run_id = ?2",
                                [
                                    json!({"machine_id":"hm_foreign","machine_name":null})
                                        .to_string(),
                                    f.source.run_id.clone(),
                                ],
                            )
                            .unwrap();
                        Ok(())
                    })
                    .unwrap();
            }
            "rebound" => {
                orbit_core::test_support::EngineHost::new(&f.runtime)
                    .apply_task_automation_update(
                        &f.task,
                        TaskAutomationUpdate {
                            job_run_id: Some("other".into()),
                            ..Default::default()
                        },
                    )
                    .unwrap();
            }
            _ => {
                let mut answer: Value =
                    serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
                match case {
                    "closed" => answer["state"] = json!("CLOSED"),
                    "merged" => answer["state"] = json!("MERGED"),
                    "merged_at" => answer["mergedAt"] = json!("2026-10-15T00:00:00Z"),
                    "merge_intent" => answer["autoMergeRequest"] = json!({"enabledAt":"now"}),
                    "missing_intent" => {
                        answer.as_object_mut().unwrap().remove("autoMergeRequest");
                    }
                    "wrong_pr" => answer["number"] = json!(18),
                    "wrong_repo" => answer["url"] = json!("https://github.com/other/repo/pull/17"),
                    "wrong_branch" => answer["headRefName"] = json!("other"),
                    "wrong_base" => answer["baseRefName"] = json!("other"),
                    _ => unreachable!(),
                };
                std::fs::write(&f.answer, answer.to_string()).unwrap();
            }
        }
        let error = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            input,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains(expected),
            "submit {case}: {error}"
        );
        assert!(
            !task::get_task_history(f.runtime.stored(), &f.task)
                .unwrap()
                .iter()
                .any(|e| e.event == "source_repair_reserved"),
            "{case} must leave no reservation"
        );
    }
}

fn current_policy_is_captured_and_review_runs_at_its_scheduled_boundary() {
    for timing in ["none", "before-landing"] {
        let f = Fixture::with_policy(timing);
        // Explicitly revised canonical remaining work is admitted, rather than
        // replaying the original submitted task or implementation instructions.
        task::update_task_with_identity(
            &f.runtime,
            &f.task,
            orbit_core::app::task::TaskUpdateParams {
                description: Some("New authorized remaining repair specification".into()),
                context_files: Some(vec!["file:source.txt".into()]),
                ..Default::default()
            },
            None,
            Some("codex".into()),
        )
        .unwrap();
        let inspection = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            f.request("inspect"),
        )
        .unwrap();
        assert_eq!(inspection["review"]["timing"], timing);
        assert_eq!(
            inspection["review"]["required_validation_commands"],
            json!(["true"])
        );
        let result = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            f.submit(inspection["binding"].clone()),
        )
        .unwrap();
        let id = result["run_id"].as_str().unwrap();
        let run = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id).unwrap();
        assert_eq!(run.input.as_ref().unwrap()["review"]["timing"], timing);
        assert_eq!(
            run.input.as_ref().unwrap()["__source_repair"]["review"],
            run.input.as_ref().unwrap()["review"]
        );
        f.start_actions(id);
        let setup = f.action(
            "worktree_setup",
            json!({"job_run_id":id,"task_ids":[f.task],"base":"main","base_sync":"remote"}),
        );
        let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
        f.action("candidate_resume", json!({"job_run_id":id,"task_ids":[f.task],"workspace_path":checkout,"base_sha":setup["base_sha"]}));
        std::fs::write(checkout.join("source.txt"), "repaired source\n").unwrap();
        f.action("git_commit", json!({"job_run_id":id,"scope":"all","workspace_path":checkout,"base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}));
        let validated = f.action("candidate_validate", json!({"job_run_id":id,"completed_task_ids":[f.task],"workspace_path":checkout,"base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}));
        assert_eq!(validated["decision"], "passed");
        // Publication must use the durable owner admission, even without the
        // claimed pipeline's candidate_resume argument.
        let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
        answer["autoMergeRequest"] = json!({"enabledAt":"now"});
        std::fs::write(&f.answer, answer.to_string()).unwrap();
        let push_input = json!({"job_run_id":id,"workspace_path":checkout,"branch":f.branch,"base":"main","base_ref":setup["base_ref"]});
        let refused = execute_deterministic_action(
            &orbit_core::test_support::EngineHost::new(&f.runtime).with_run_id(id),
            "git_push",
            &json!({}),
            &push_input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap_err();
        assert!(refused.to_string().contains("push_lease_lost"), "{refused}");
        assert_eq!(
            git(
                &f.repo,
                &["ls-remote", "origin", &format!("refs/heads/{}", f.branch)]
            )
            .split_whitespace()
            .next(),
            Some(f.head.as_str())
        );
        answer["autoMergeRequest"] = Value::Null;
        std::fs::write(&f.answer, answer.to_string()).unwrap();
        let pushed = f.action("git_push", push_input);
        assert_eq!(pushed["force_with_lease"], true);
        let unrecorded = orbit_core::app::run::read_run_state(f.runtime.stored(), id)
            .unwrap()
            .unwrap();
        published_owner::checkpoint(&f, id, 4, "push", pushed.clone());
        let repaired_head = git(&checkout, &["rev-parse", "HEAD"]);
        answer["headRefOid"] = json!(repaired_head);
        answer["number"] = json!(18);
        std::fs::write(&f.answer, answer.to_string()).unwrap();
        let open_input = json!({"job_run_id":id,"completed_task_ids":[f.task],"workspace_path":checkout,"head":f.branch,"base":"main","base_ref":setup["base_ref"],"base_sha":setup["base_sha"]});
        let refused = execute_deterministic_action(
            &orbit_core::test_support::EngineHost::new(&f.runtime).with_run_id(id),
            "pr_open",
            &json!({}),
            &open_input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap_err();
        assert!(
            refused.to_string().contains("creating or replacing"),
            "{refused}"
        );
        answer["number"] = json!(17);
        std::fs::write(&f.answer, answer.to_string()).unwrap();
        let opened = f.action("pr_open", open_input);
        assert_eq!(opened["pr_number"], "17");
        assert_eq!(opened["pr_reused"], true);
        if timing == "before-landing" {
            std::fs::write(checkout.join("source.txt"), "reviewer fixed source\n").unwrap();
            git(&checkout, &["add", "source.txt"]);
            git(&checkout, &["commit", "-qm", "reviewer correction"]);
            let followup = json!({"job_run_id":id,"workspace_path":checkout,"branch":f.branch,"lease_remote_sha":repaired_head,"pr_number":"17"});
            orbit_core::app::run::write_run_state(f.runtime.stored(), id, &unrecorded).unwrap();
            let refused = execute_deterministic_action(
                &orbit_core::test_support::EngineHost::new(&f.runtime).with_run_id(id),
                "git_push",
                &json!({}),
                &followup,
                false,
                &HashMap::new(),
                None,
            )
            .unwrap_err();
            assert!(
                refused
                    .to_string()
                    .contains("lacks this run's successful publication"),
                "{refused}"
            );
            published_owner::checkpoint(&f, id, 4, "push", pushed);
            f.action("candidate_validate",json!({"job_run_id":id,"completed_task_ids":[f.task],"workspace_path":checkout,"base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}));
            let published = f.action("git_push", followup);
            assert_eq!(published["force_with_lease"], true);
            answer["headRefOid"] = json!(git(&checkout, &["rev-parse", "HEAD"]));
            std::fs::write(&f.answer, answer.to_string()).unwrap();
        }

        let gh_calls = std::fs::read_to_string(f._root.path().join("gh-calls")).unwrap();
        assert!(
            !gh_calls
                .lines()
                .any(|call| call.split_whitespace().take(2).eq(["pr", "ready"])),
            "source recovery must not request removal of the explicit draft hold: {gh_calls}"
        );

        let mut gate = json!({"job_run_id":id,"completed_task_ids":[f.task],"workspace_path":checkout,"base":"main","base_sha":setup["base_sha"],"base_sync":"remote","mode":"pr"});
        let pre_push = f.action("review_gate_admit", gate.clone());
        assert_eq!(pre_push["applies"], false, "{pre_push}");
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Review),
                    ..Default::default()
                },
            )
            .unwrap();
        gate["before_landing"] = json!(true);
        let admission = f.action("review_gate_admit", gate.clone());
        assert_eq!(
            admission["applies"],
            timing == "before-landing",
            "{admission}"
        );
        if timing == "before-landing" {
            gate["admission"] = admission;
            let report = json!({"schema_version":1,"attempt_id":gate["admission"]["attempt_id"],"verdict":"reject","summary":"Independent reviewer found remaining repair work.","findings":[],"validation":[{"id":"V1","command":"true","outcome":"passed","role":"required"}],"escalation":"Source still needs correction."});
            let path = f.repo.join(".orbit/tmp/review-report.json");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, report.to_string()).unwrap();
            orbit_core::adapter::tool_execution::run_tool(
                &f.runtime,
                "orbit.task.artifact.put",
                json!({"id":f.task,"model":"codex","path":"review-report.json","source_path":path}),
            )
            .unwrap();
            let error = orbit_core::test_support::EngineHost::new(&f.runtime)
                .run_deterministic("review_gate_settle", &json!({}), &gate, Default::default())
                .unwrap_err();
            assert!(error.to_string().contains("review_gate_blocked"), "{error}");
            assert_eq!(
                task::get_task(f.runtime.stored(), &f.task).unwrap().status,
                TaskStatus::Review
            );
        } else {
            gate["admission"] = admission;
            let settled = f.action("review_gate_settle", gate);
            assert_eq!(settled["gate"], "not_required");
        }
        f.assert_original();
    }
}

fn concurrent_replay_and_cancelled_attempt_keep_one_durable_reservation() {
    let f = Fixture::new();
    let input = f.submit(f.inspect());
    let barrier = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let submit = || {
            barrier.wait();
            orbit_core::adapter::tool_execution::run_tool_as_human(
                &f.runtime,
                "orbit.workflow.run.resume",
                input.clone(),
            )
            .unwrap()
        };
        let a = scope.spawn(submit);
        let b = scope.spawn(submit);
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!(results.0["run_id"], results.1["run_id"]);
    let id = results.0["run_id"].as_str().unwrap();
    f.wait(id);
    let mut run = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id).unwrap();
    run.state = JobRunState::Cancelled;
    run.finished_at = Some(Utc::now());
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run()
                .put(&f.runtime.base().workspace_id().unwrap(), &run, None)
        })
        .unwrap();
    let replay = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        input.clone(),
    )
    .unwrap();
    assert_eq!(replay["run_id"], id);
    assert_eq!(replay["state"], "cancelled");
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|e| e.event == "source_repair_reserved")
            .count(),
        1
    );
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                job_run_id: Some(f.source.run_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    let mut another = input;
    another["source_repair"]["request_key"] = json!("new-key-after-cancel");
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        another,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("already has a repair reservation"),
        "{error}"
    );
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .filter(|e| e.event == "source_repair_reserved")
            .count(),
        1
    );
    f.assert_original();
}

fn exhausted_budget_and_unreadable_ledger_refuse_without_run_admission() {
    use orbit_types::task::TaskHistoryEntry;
    for corrupt in [false, true] {
        let f = Fixture::new();
        let input = f.submit(f.inspect());
        let entries = if corrupt {
            vec![("source_repair_reserved", "{".to_string())]
        } else {
            (0..orbit_types::workflow::PR_AUTO_FIX_BUDGET).map(|i| (
                "pr_auto_fix_admitted",
                json!({"pr_number":"17","head_sha":format!("{i:040x}"),"blocker":"failed_checks","attempt":i+1,"budget":3,"run_id":format!("old-{i}"),"crew":"fixture","crew_source":"fixture"}).to_string()
            )).collect()
        };
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    append_history: entries
                        .into_iter()
                        .map(|(event, note)| TaskHistoryEntry {
                            actor: None,
                            at: Utc::now(),
                            by: "system".into(),
                            event: event.into(),
                            note: Some(note),
                            from_status: None,
                            to_status: None,
                            operation_id: None,
                            decision: None,
                            surface: None,
                            caller: None,
                        })
                        .collect(),
                    ..Default::default()
                },
            )
            .unwrap();
        let error = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            input,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains(if corrupt {
                "unreadable repair reservation"
            } else {
                "budget exhausted"
            }),
            "{error}"
        );
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Review
        );
        f.assert_original();
    }
}

fn scope_and_cancellation_are_rechecked_before_source_effects() {
    for case in ["scope", "cancelled", "association"] {
        let f = Fixture::new();
        let result = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            f.submit(f.inspect()),
        )
        .unwrap();
        let id = result["run_id"].as_str().unwrap();
        f.start_actions(id);
        let setup = f.action(
            "worktree_setup",
            json!({"job_run_id":id,"task_ids":[f.task],"base":"main","base_sync":"remote"}),
        );
        let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
        let before = git(&checkout, &["branch", "--show-current"]);
        if case == "cancelled" {
            let mut run =
                orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id).unwrap();
            run.state = JobRunState::Cancelled;
            run.finished_at = Some(Utc::now());
            f.runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .write(|tx| {
                    tx.job_run()
                        .put(&f.runtime.base().workspace_id().unwrap(), &run, None)
                })
                .unwrap();
        } else if case == "association" {
            f.replace_refs(Vec::new());
        } else {
            task::update_task_with_identity(
                &f.runtime,
                &f.task,
                orbit_core::app::task::TaskUpdateParams {
                    context_files: Some(vec!["file:base-advance.txt".into()]),
                    ..Default::default()
                },
                None,
                Some("codex".into()),
            )
            .unwrap();
        }
        let error = execute_deterministic_action(
            &orbit_core::test_support::EngineHost::new(&f.runtime),
            "candidate_resume",
            &json!({}),
        &json!({"job_run_id":id,"task_ids":[f.task],"workspace_path":checkout,"base_sha":setup["base_sha"]}),
        false,&HashMap::new(),None).unwrap_err();
        assert!(
            error.to_string().contains(if case == "association" {
                "task PR association"
            } else {
                "changed before source application"
            }),
            "{case}: {error}"
        );
        assert_eq!(git(&checkout, &["branch", "--show-current"]), before);
        assert_eq!(
            std::fs::read_to_string(checkout.join("source.txt")).unwrap(),
            "base\n"
        );
        f.assert_original();
    }
}

fn model_context_and_forged_run_inputs_cannot_grant_repair_authority() {
    let f = Fixture::as_agent();
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .unwrap_err();
    // The agent envelope outranks the fixture's operator override, so the
    // shared authorization check refuses before source repair is reached.
    assert!(
        matches!(error, orbit_common::OrbitError::CapabilityDenied(_))
            && error.to_string().contains("agent-envelope"),
        "{error}"
    );
    let forged = json!({"task_ids":[f.task],"__source_repair":{"request_key":"forged"}});
    let error = orbit_core::app::run::submit_job_run(
        &f.runtime,
        "task_pr_pipeline",
        forged.clone(),
        Some("operator"),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("reserved for explicit operator admission"),
        "{error}"
    );
    let path = f
        ._root
        .path()
        .join("global/resources/jobs/task_pr_pipeline.yaml");
    let error = orbit_core::app::run::run_job_v2_from_yaml(&f.runtime, &path, forged).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("reserved for explicit operator admission"),
        "{error}"
    );
    assert!(
        !task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .any(|e| e.event == "source_repair_reserved")
    );
    f.assert_original();
}

// The 29 independent rows were one serial carrier, the largest in its CI
// partition (40-71 s hosted, ORB-25328). Thirteen tables, one more than
// NEXTEST_PARTITIONS, spread them across slots and partitions while every
// other test in this binary keeps its count partition.
crate::scenario_table!(
    cancelled_source_repair_scenarios_01,
    failed_requeued_publisher_is_inspected_and_submitted_without_a_successor,
    failed_requeued_direct_publisher_retains_authority_and_drift_refusals,
    published_completion_requeue_adopts_without_reimplementation,
    a_preserved_publication_is_held_from_claims_for_the_owner_run,
    resumed_adopted_pr_passes_pr_open_and_reuses_pr,
    resumed_adopted_pr_retains_every_authority_refusal,
);

crate::scenario_table!(
    cancelled_source_repair_scenarios_02,
    requeue_refuses_a_publication_candidate_resume_would_refuse,
    requeue_refuses_a_push_with_no_pr_open_checkpoint,
    missing_receipt_resumable_run_names_resume_and_never_recommends_refused_or_discard,
    requeue_reports_unreadable_source_definition,
    candidate_resume_identity_refusals_name_their_predicate,
    completion_retry_cannot_requeue_under_a_different_publication_owner,
    system_crew_redraws_keep_the_preserved_publication_adoptable,
);

crate::scenario_table!(
    cancelled_source_repair_scenarios_03,
    crew_redraws_keep_every_other_adoption_refusal,
    published_requeue_is_admitted_past_held_locks_and_reuses_its_pr,
    operator_shipped_published_requeue_overrides_held_local_lock,
);

crate::scenario_table!(
    provider_limit_publication_adoption,
    provider_limit_write_back_keeps_the_preserved_publication_adoptable,
    provider_limit_write_back_refuses_unrelated_crew_and_meaning_changes,
);

crate::scenario_table!(
    cancelled_source_repair_scenarios_04,
    footprint_held_resume_before_a_commit_keeps_the_pull_request,
    footprint_held_resume_keeps_the_preserved_publication,
    source_repair_hold_blocks_only_an_in_progress_task,
    deferred_resumed_runs_behind_one_holder_take_the_footprint_in_turn,
);

crate::scenario_table!(
    cancelled_source_repair_scenarios_05,
    auto_fix_advanced_publication_is_adopted_at_its_recorded_head,
    unrecorded_publication_move_is_refused,
);

crate::scenario_table!(
    cancelled_source_repair_scenarios_06,
    published_requeue_refuses_changed_scope_head_and_incomplete_source,
    stopped_successor_is_explicitly_bound_when_repairing_older_publication,
);

crate::scenario_table!(
    cancelled_source_repair_scenarios_07,
    legacy_publication_behind_a_stopped_successor_cannot_start_fresh,
    discard_survives_unpublished_stopped_successors,
);

crate::scenario_table!(
    cancelled_source_repair_scenarios_08,
    discard_across_successors_keeps_every_refusal,
    failed_pre_adoption_chain_rebinds_the_original_publication,
);

crate::scenario_table!(
    cancelled_source_repair_scenarios_09,
    failed_successor_chain_keeps_every_neighboring_refusal,
    cancelled_published_repair_accepts_fresh_generation,
);

crate::scenario_table!(
    cancelled_source_repair_scenarios_10,
    cancelled_candidate_requires_explicit_intent_and_continues_same_branch,
    cancelled_admission_refuses_identity_liveness_lease_and_evidence_drift,
);

crate::scenario_table!(
    cancelled_source_repair_scenarios_11,
    current_policy_is_captured_and_review_runs_at_its_scheduled_boundary,
    concurrent_replay_and_cancelled_attempt_keep_one_durable_reservation,
);

crate::scenario_table!(
    cancelled_source_repair_scenarios_12,
    exhausted_budget_and_unreadable_ledger_refuse_without_run_admission,
    scope_and_cancellation_are_rechecked_before_source_effects,
);

crate::scenario_table!(
    cancelled_source_repair_scenarios_13,
    model_context_and_forged_run_inputs_cannot_grant_repair_authority,
    lost_spawn_reply_reconciles_the_reserved_run_after_older_retries,
);

crate::scenario_table!(
    published_completion_base_wait,
    completion_requeues_under_base_wait_before_asking_recovery,
    expired_published_base_wait_settles_through_its_options,
    published_base_wait_past_the_requeue_bound_offers_a_settleable_answer,
    shown_wait_advice_is_dropped_when_the_task_leaves_blocked_mid_read,
    push_without_pr_open_past_the_requeue_bound_qualifies_wait_guidance,
    dismiss_of_a_wait_review_closed_mid_press_reports_the_request_state,
    resident_dismiss_of_a_published_wait_review_is_refused_without_a_forge_read,
);

crate::scenario_table!(
    published_completion_scenarios,
    timing_alias_rewrites_preserve_published_completion_authentication,
    unchanged_publication_retries_only_completion,
    equivalent_policy_drift_retries_observation,
);

crate::scenario_table!(
    published_completion_scenarios_policy,
    relevant_policy_drift_preserves_publication,
    candidate_drift_refuses_equivalent_policy_retry,
    moved_base_and_empty_requirements_retry_unchanged_completion,
    empty_requirements_still_bind_completion_policy,
    rewritten_candidate_with_only_post_sync_checks_retries_completion,
    rewritten_candidate_with_both_command_kinds_validates_the_ordered_list,
);

crate::scenario_table!(
    published_completion_scenarios_retry,
    managed_sync_recovery_refuses_unproven_or_changed_evidence,
    recovered_prepared_base_requires_certified_sync,
    repeated_observation_failure_holds_after_one_retry,
    refreshed_preparation_retry_admits_unchanged_and_refuses_drift,
    changed_base_gets_fresh_native_validation,
);

crate::scenario_table!(
    published_completion_scenarios_reuse,
    completion_reuse_refuses_drift,
    completion_observation_requires_a_stopped_owner,
);

crate::scenario_table!(
    published_completion_scenarios_authority,
    concurrent_and_lost_admission_keep_one_completion_budget,
    unknown_merge_reply_is_reconciled_without_republication,
    configured_review_requires_unchanged_host_certificate,
);

crate::scenario_table!(
    published_completion_scenarios_refusals,
    refused_receipts_stop_before_agent_or_republication,
    enabled_completion_refuses_repair_and_mutation_provenance,
    expired_completion_budget_never_merges,
);

crate::scenario_table!(
    published_completion_scenarios_prerequisites,
    managed_rebase_required_check_outage_retries_completion,
    later_prerequisite_read_failure_resumes_only_completion,
    prerequisite_read_after_mutation_provenance_never_resumes,
    transient_required_check_and_merge_capability_reads_resume_completion,
);

crate::scenario_table!(
    published_completion_scenarios_permanent_prerequisites,
    permanent_required_check_and_merge_capability_answers_do_not_resume
);

crate::scenario_table!(
    resident_completion_quota_scenarios,
    resident_resumes_expired_core_hold_once,
    resident_quota_recovery_respects_operator_decisions,
    declined_quota_record_holds_the_run_without_a_record,
    source_repair_observation_holds_adapt_guidance,
);

crate::scenario_table!(
    drain_completion_quota_scenarios,
    drain_resumes_an_unsent_merge_after_its_reset_and_lands,
    drain_recovery_stops_when_the_head_or_base_changes,
);

crate::scenario_table!(
    recorded_publication_heads,
    adopting_run_refuses_a_head_it_did_not_record,
    resumed_run_accepts_only_a_head_its_delivery_recorded,
    failure_handoff_push_counts_only_once_the_push_step_records_it,
    settled_wait_does_not_refuse_a_later_recorded_repair,
    unsettled_wait_refuses_a_later_head,
);

crate::scenario_table!(
    source_repair_decision_hold,
    unbound_published_candidate_resume_holds_the_run,
);

crate::scenario_table!(
    published_delivery_pilot_scenarios,
    stale_feasibility_rules_keep_pilots_off_kept_deliveries_and_adopt_pr,
    kept_delivery_still_holds_or_refuses_every_independent_pilot_and_publication_guard,
    requeued_failure_handoffs_keep_pilots_off_only_while_adoptable,
);

crate::scenario_table!(
    admission_write_back_scenarios,
    provider_limit_write_back_passes_candidate_resume,
    unset_crew_write_back_passes_candidate_resume,
    provider_limit_draw_from_unset_crew_passes_candidate_resume,
    unknown_before_crew_write_back_refuses_task_meaning,
    non_system_crew_change_after_write_back_refuses_task_meaning,
    description_change_after_write_back_refuses_task_meaning,
    acceptance_criterion_change_after_write_back_refuses_task_meaning,
    context_files_change_after_write_back_refuses_task_meaning,
    system_crew_assignment_outside_this_admission_refuses_task_meaning,
    unreadable_system_link_refuses_task_meaning,
);

/// A final-recovery question is read where there are buttons and no shell, so
/// it names no command, run, code or internal check.
pub(crate) fn assert_card_is_plain(request: &DecisionRequest) {
    let words = request.summary.iter().chain(&request.human_action);
    for text in words.chain(request.answers.iter().map(|answer| &answer.label)) {
        for technical in ["`", "orbit ", "--", "jrun-", "_"] {
            assert!(!text.contains(technical), "`{technical}` in: {text}");
        }
    }
}
