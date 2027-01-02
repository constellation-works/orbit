//! The owner merges a delivered pull request its authorised run left behind
//! [ORB-25966]: a `completion: done` run that ended held or without merging,
//! whose checks then went green with no decision open, lands on the owner's
//! next pass. Anything else carries a typed follow-up instead of sitting.

use orbit_core::app::task::{self, LANDING_FOLLOW_UP_EVENT, LandingFollowUp};
use orbit_core::runtime::task_pr_forge::{ForgeMergeBase, LeasePullRequest, PullRequestBlockers};
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::contract::JobRunStepParams;
use orbit_types::task::{TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::handoff::{
    LANDING_CHECKS_OBSERVED_EVENT, LandingChecksObservationState, RecordedLandingChecksObservation,
};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField, JobRunState, JobTargetType,
};

use super::manual_link::{link_fields, open_pr, operator_command};
use super::session_link::raise_decision;
use super::*;
use crate::task_delivery::source_repair::escalated_publication::conflicting_success;

crate::scenario_table!(
    auto_landing,
    the_land_tool_sends_no_merge_for_a_held_task,
    auto_landing_sends_no_merge_for_a_held_carried_task,
    a_held_authorised_run_whose_checks_went_green_is_merged_by_the_owner_tick,
    a_held_absent_runs_delivery_is_not_merged_until_a_required_check_passes,
    a_held_inconclusive_evidence_delivery_is_not_merged_without_a_passed_check_and_its_merge_is_audited,
    a_succeeded_authorised_run_with_a_passed_observation_is_merged,
    a_held_task_is_merged_once_after_its_hold_is_released,
    a_released_hold_leaves_the_completion_rule_in_force,
    a_hold_on_another_task_of_the_delivery_holds_the_merge,
    a_delivery_whose_run_is_not_on_this_host_is_merged_by_hand,
    an_unreadable_task_history_refuses_the_merge_as_an_unreadable_task_does,
    setting_a_hold_names_what_still_moves_and_the_wait_names_the_hold,
    a_bare_no_drain_tag_does_not_hold_the_merge,
    a_delivery_without_completion_authority_records_who_merges_it,
    a_stopped_authorised_run_is_not_reported_as_unauthorised,
    an_authorised_conflicting_pull_request_records_its_follow_up_once,
    two_open_delivery_pull_requests_record_one_ambiguity_follow_up,
    alternating_blockers_on_one_head_record_each_code_once,
    a_retargeted_pull_request_is_not_merged_and_lands_once_restored,
    second_read_rerun_or_changed_head_waits_while_forge_refusal_records_reason,
    an_unsent_merge_is_no_forge_refusal_and_the_same_head_lands_once_recovered,
    a_failed_merge_audit_stores_redacted_error_and_leaves_request_empty,
    a_refused_merge_audit_stores_the_refusal_reason,
    a_refused_private_vcs_merge_audit_stores_the_refusal_reason,
    an_authorised_delivery_held_for_unmet_criteria_is_not_merged_or_settled,
    an_authorised_delivery_with_an_unreadable_unmet_criteria_report_is_not_merged,
    an_authorised_delivery_lands_once_its_unmet_criteria_report_is_cleared,
    a_base_that_moves_after_its_blockers_read_refuses_the_merge,
    fresh_check_blockers_on_final_reread_refuse_the_merge,
    landing_refuses_unreported_inconclusive_or_unreadable_checks,
    a_non_successor_stopped_publication_checks_its_open_pr_url
);

crate::scenario_table!(
    landing_refusal_logging,
    repeated_land_refusals_log_once_per_reason_across_fresh_passes
);

struct UrlPinForge {
    pull: ForgePullRequest,
    head_sha: String,
    url: std::sync::Mutex<Option<String>>,
    url_reads: std::sync::atomic::AtomicUsize,
    merges: std::sync::Mutex<Vec<(u64, String)>>,
}

impl TaskPrForge for UrlPinForge {
    fn open_pull_requests(&self, _: &std::path::Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(vec![self.pull.clone()])
    }

    fn lease_pull_request(
        &self,
        _: &std::path::Path,
        _: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        Ok(Some(LeasePullRequest {
            number: self.pull.number,
            base_branch: "main".into(),
            merged: false,
        }))
    }

    fn pull_request_blockers(
        &self,
        _: &std::path::Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        Ok((self.pull.number == number).then(|| PullRequestBlockers {
            pull: self.pull.clone(),
            head_sha: self.head_sha.clone(),
            conflicting: false,
            passed_required_checks: vec!["Check".into(), "Test".into()],
            requires_status_checks: Some(true),
            merge_base: Some(judged_merge_base()),
            ..PullRequestBlockers::default()
        }))
    }

    fn open_pull_request_url(
        &self,
        _: &std::path::Path,
        _: u64,
    ) -> Result<Option<String>, OrbitError> {
        self.url_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(self.url.lock().unwrap().clone())
    }

    fn merge_pull_request(
        &self,
        _: &std::path::Path,
        number: u64,
        head_sha: &str,
        _: &orbit_types::workflow::MergeMessage,
    ) -> Result<orbit_core::runtime::task_pr_forge::PullRequestMergeOutcome, OrbitError> {
        self.merges.lock().unwrap().push((number, head_sha.into()));
        Ok(
            orbit_core::runtime::task_pr_forge::PullRequestMergeOutcome::Merged {
                merge_commit: MERGE_COMMIT.into(),
            },
        )
    }

    fn authenticated_login(&self, _: &std::path::Path) -> Result<String, OrbitError> {
        Ok("orbit-bot".into())
    }

    fn close_pull_request(&self, _: &std::path::Path, _: u64, _: &str) -> Result<(), OrbitError> {
        Ok(())
    }
}

/// The land tool merges with no waiting run to answer for the holds, so it asks
/// them itself: a recorded hold, an open decision, a rule, and the same of
/// every task the delivery run carried.
fn the_land_tool_sends_no_merge_for_a_held_task() {
    const RULE: &str = "[[completion.hold]]\nname = \"owner sign-off\"\n\
        types = [\"feature\", \"bug\", \"chore\", \"refactor\"]\n";
    for case in [
        "recorded hold",
        "open decision",
        "rule",
        "carried task",
        "carried rule under a link",
    ] {
        let fx = Fixture::with_config(if case.contains("rule") { RULE } else { "" });
        let task = fx.add_task("Held land", TaskStatus::Review, &[LAND_PR]);
        fx.forge
            .script_land(&task, &fx.base.clone(), &[], MergeabilityAnswer::Mergeable);
        let (held, reason) = match case {
            "recorded hold" => {
                delivery_run(&fx, &task, "review", JobRunState::Success, None);
                record_hold(&fx, &task);
                (task.clone(), "release-freeze")
            }
            "open decision" => {
                raise_decision(&fx, &task);
                (task.clone(), "operator decision")
            }
            "rule" => (task.clone(), "owner sign-off"),
            "carried rule under a link" => {
                // The operator's link of the named task answers for it alone.
                let other = fx.add_task("Carried with it", TaskStatus::Review, &[LAND_PR]);
                delivery_run_for_tasks_at(
                    &fx,
                    &[&task, &other],
                    "review",
                    JobRunState::Failed,
                    None,
                    Utc::now(),
                );
                open_pr(&fx, LAND_PR, LAND_HEAD, &fx.base);
                operator_command(&fx, &task, link_fields(LAND_PR, LAND_HEAD))
                    .expect("the operator links the named task");
                (other, "owner sign-off")
            }
            _ => {
                let other = fx.add_task("Carried with it", TaskStatus::Review, &[LAND_PR]);
                delivery_run_for_tasks_at(
                    &fx,
                    &[&task, &other],
                    "review",
                    JobRunState::Success,
                    None,
                    Utc::now(),
                );
                record_hold(&fx, &other);
                (other, "release-freeze")
            }
        };

        let error = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
            .expect_err(case)
            .to_string();
        assert!(
            error.contains("task_landing_refused") && error.contains(reason),
            "{case}: {error}"
        );
        assert!(error.contains(&held), "{case}: {error}");
        assert!(
            fx.forge.merges().is_empty(),
            "{case}: no merge request leaves"
        );
        fx.assert_status(&task, TaskStatus::Review, case);
    }
}

/// An older run of its own gave the task completion authority; a later run
/// delivered it together with another, and that one is held.
fn auto_landing_sends_no_merge_for_a_held_carried_task() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    let other = fx.add_task("Carried with it", TaskStatus::Review, &[LAND_PR]);
    delivery_run_for_tasks_at(
        &fx,
        &[&task, &other],
        "review",
        JobRunState::Success,
        None,
        Utc::now() + chrono::Duration::seconds(1),
    );
    observe_passed(&fx, &task);
    record_hold(&fx, &other);
    assert!(
        task::land_completion_authorized_tasks(&fx.runtime)
            .unwrap()
            .is_empty()
    );
    assert!(forge.merges().is_empty(), "no merge request leaves");
    fx.assert_status(&task, TaskStatus::Review, "the shared delivery waits");
}

/// Record on `task` the hold a landing records.
fn record_hold(fx: &Fixture, task: &str) {
    let hold = CompletionHold {
        rule: "release-freeze".into(),
        field: CompletionHoldField::Paths,
        pattern: "delivery.txt".into(),
        matched: "delivery.txt".into(),
        matched_task_id: None,
        run_id: "jrun-held".into(),
    };
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                        .with_decision(Some(TaskDecision::CompletionHeld(hold))),
                ],
                ..Default::default()
            },
        )
        .expect("record the hold");
}

/// A finished delivery run carrying `tasks` with `completion`, recorded at `at`.
pub(super) fn delivery_run_for_tasks_at(
    fx: &Fixture,
    tasks: &[&str],
    completion: &str,
    state: JobRunState,
    code: Option<&str>,
    at: chrono::DateTime<Utc>,
) -> String {
    delivery_run_with_input(
        fx,
        json!({ "task_ids": tasks, "completion": completion }),
        state,
        code,
        at,
    )
}

/// A finished delivery run recorded at `at` with `input`.
pub(super) fn delivery_run_with_input(
    fx: &Fixture,
    input: serde_json::Value,
    state: JobRunState,
    code: Option<&str>,
    at: chrono::DateTime<Utc>,
) -> String {
    let jobs = orbit_core::runtime::JobRuns::shared(
        fx.runtime.stored().sqlite_store().unwrap(),
        fx.runtime.base().workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run("task_pr_pipeline", 1, at, Some(input), None)
        .unwrap();
    jobs.mark_job_run_running(&run.run_id, at, std::process::id())
        .unwrap();
    jobs.complete_job_run_step(
        &run.run_id,
        &JobRunStepParams {
            step_index: 0,
            target_type: JobTargetType::Activity,
            target_id: "pr_complete".into(),
            started_at: at,
            finished_at: at,
            duration_ms: Some(1),
            exit_code: None,
            agent_response_json: None,
            state,
            lock_wait_ms: None,
            error_code: code.map(str::to_string),
            error_message: None,
        },
    )
    .unwrap();
    jobs.finalize_job_run(&run.run_id, state, at, Some(1))
        .unwrap();
    run.run_id
}

/// A finished delivery run of `task` that carried `completion`.
pub(super) fn delivery_run(
    fx: &Fixture,
    task: &str,
    completion: &str,
    state: JobRunState,
    code: Option<&str>,
) -> String {
    delivery_run_for_tasks_at(fx, &[task], completion, state, code, Utc::now())
}

/// The watch's `passed` observation of the scripted pull request.
pub(super) fn observe_passed(fx: &Fixture, task: &str) {
    let note = RecordedLandingChecksObservation::settled(
        LandingChecksObservationState::Passed,
        LAND_PR.to_string(),
        Some(LAND_HEAD.to_string()),
        None,
    )
    .to_note()
    .unwrap();
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(
                        Utc::now(),
                        "owner-landing",
                        LANDING_CHECKS_OBSERVED_EVENT,
                    )
                    .with_note(Some(note)),
                ],
                ..TaskAutomationUpdate::default()
            },
        )
        .unwrap();
}

pub(super) fn follow_ups(fx: &Fixture, task: &str) -> Vec<LandingFollowUp> {
    task::get_task_history(fx.runtime.stored(), task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == LANDING_FOLLOW_UP_EVENT)
        .map(|entry| serde_json::from_str(entry.note.as_deref().unwrap()).unwrap())
        .collect()
}

fn a_held_authorised_run_whose_checks_went_green_is_merged_by_the_owner_tick() {
    // ORB-24422: the run held after its checks retrigger; the checks passed later.
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(
        &fx,
        &task,
        "done",
        JobRunState::Held,
        Some("delivery_check_runs_absent"),
    );
    tick(&fx, false, false);
    assert_eq!(
        forge.merges(),
        vec![(LAND_PR, LAND_HEAD.to_string())],
        "the sweep tick merges the green pull request once"
    );
    fx.assert_done(&task, "the owner settles the merged task");
    assert!(
        follow_ups(&fx, &task).is_empty(),
        "a merged task owes nothing"
    );
}

fn a_held_absent_runs_delivery_is_not_merged_until_a_required_check_passes() {
    // ORB-25993: a mergeable head with no required check run has no check
    // evidence; the sweep must not ask the forge to merge it.
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(
        &fx,
        &task,
        "done",
        JobRunState::Held,
        Some("delivery_check_runs_absent"),
    );
    forge.report_no_required_checks(true);
    for _ in 0..2 {
        tick(&fx, false, false);
    }
    assert!(
        forge.merges().is_empty(),
        "no required check has passed, so the sweep makes no merge call"
    );
    fx.assert_status(&task, TaskStatus::Review, "waits for check evidence");
    forge.report_no_required_checks(false);
    tick(&fx, false, false);
    assert_eq!(
        forge.merges(),
        vec![(LAND_PR, LAND_HEAD.to_string())],
        "the same delivery merges once a required check passes"
    );
    fx.assert_done(&task, "the owner settles the merged task");
}

fn a_held_inconclusive_evidence_delivery_is_not_merged_without_a_passed_check_and_its_merge_is_audited()
 {
    // ORB-26389: scribe#89's complete_pr held because its required-check read
    // failed, and the owner sweep merged it 14 s later, before CI ran: the
    // forge then reported no required check, which read as no blocker. The
    // merge also left no audit row.
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    let run_id = delivery_run(
        &fx,
        &task,
        "done",
        JobRunState::Held,
        Some("delivery_check_evidence_inconclusive"),
    );
    forge.report_no_required_checks(true);
    for _ in 0..2 {
        tick(&fx, false, false);
    }
    assert!(
        forge.merges().is_empty(),
        "a held delivery whose head shows no passed required check is never merged"
    );
    fx.assert_status(&task, TaskStatus::Review, "waits for check evidence");
    forge.report_no_required_checks(false);
    tick(&fx, false, false);
    assert_eq!(
        forge.merges(),
        vec![(LAND_PR, LAND_HEAD.to_string())],
        "the delivery merges once a required check passed on its head"
    );
    fx.assert_done(&task, "the owner settles the merged task");
    let rows = orbit_core::app::audit::list_audit_events_with_kind(
        fx.runtime.stored(),
        None,
        None,
        Some("pull_request".into()),
        None,
        None,
        50,
    )
    .unwrap();
    let phases = rows
        .iter()
        .filter(|row| row.command == "pr_merge")
        .map(|row| {
            assert_eq!(
                row.error_message, None,
                "successful merge rows have no error"
            );
            let payload: serde_json::Value =
                serde_json::from_str(row.arguments_json.as_deref().unwrap()).unwrap();
            assert_eq!(
                row.job_run_id.as_deref(),
                Some(run_id.as_str()),
                "the merge audit row names the delivery run it acts on"
            );
            assert_eq!(
                payload["step"], "owner_sweep.auto_land",
                "the merge audit row names the step that merged"
            );
            row.subcommand.clone().unwrap()
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        phases,
        ["merged".to_string(), "requested".to_string()].into(),
        "the one merge is audited before and after the forge call"
    );
}

fn a_failed_merge_audit_stores_redacted_error_and_leaves_request_empty() {
    // The public owner landing path reaches `audited_forge_merge` and persists
    // the outcome rows through the runtime audit store.
    const TOKEN: &str = "fixture-merge-token-76f3d2";
    let pattern_token = format!("ghp_{}", "A".repeat(36));
    let _token = orbit_common::test_env::scoped([("GITHUB_TOKEN", Some(TOKEN))]);
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    forge.fail_merge(Some(&format!(
        "forge rejected merge with token {TOKEN} and credential {pattern_token}"
    )));
    delivery_run(&fx, &task, "done", JobRunState::Success, None);

    tick(&fx, false, false);

    assert!(
        forge.merges().is_empty(),
        "a failed forge merge stays unmerged"
    );
    fx.assert_status(&task, TaskStatus::Review, "failed merge remains in review");
    let rows = orbit_core::app::audit::list_audit_events_with_kind(
        fx.runtime.stored(),
        None,
        None,
        Some("pull_request".into()),
        None,
        None,
        50,
    )
    .unwrap();
    let requested = rows
        .iter()
        .find(|row| row.command == "pr_merge" && row.subcommand.as_deref() == Some("requested"))
        .expect("requested merge audit row");
    assert_eq!(
        requested.status,
        orbit_types::telemetry::AuditEventStatus::Success
    );
    assert_eq!(
        requested.error_message, None,
        "requested rows have no error"
    );

    let failed = rows
        .iter()
        .find(|row| row.command == "pr_merge" && row.subcommand.as_deref() == Some("failed"))
        .expect("failed merge audit row");
    assert_eq!(
        failed.status,
        orbit_types::telemetry::AuditEventStatus::Failure
    );
    let message = failed
        .error_message
        .as_deref()
        .expect("failed merge row stores its error message");
    assert!(message.contains("forge rejected merge with token [REDACTED_ENV]"));
    assert!(!message.contains(TOKEN), "credential survived: {message}");
    assert!(
        message.contains("credential [REDACTED_SECRET]"),
        "pattern credential was not redacted: {message}"
    );
    assert!(
        !message.contains(&pattern_token),
        "pattern credential survived: {message}"
    );
    // The same row persists the error's detail as `arguments_json`, which
    // must be redacted as the message is.
    let arguments = failed
        .arguments_json
        .as_deref()
        .expect("failed merge row stores its arguments");
    assert!(
        arguments.contains("forge rejected merge with token [REDACTED_ENV]"),
        "arguments keep the redacted forge error: {arguments}"
    );
    assert!(
        !arguments.contains(TOKEN),
        "credential survived in arguments: {arguments}"
    );
    assert!(
        arguments.contains("credential [REDACTED_SECRET]"),
        "pattern credential was not redacted in arguments: {arguments}"
    );
    assert!(
        !arguments.contains(&pattern_token),
        "pattern credential survived in arguments: {arguments}"
    );
}

fn a_refused_merge_audit_stores_the_refusal_reason() {
    // A forge refusal is an answer, not a failure: the refused row is
    // `denied`, and its error carries the refusal reason, redacted like
    // every other audit text, instead of an empty error.
    const TOKEN: &str = "fixture-refusal-token-76f3d2";
    let pattern_token = format!("ghp_{}", "B".repeat(36));
    let _token = orbit_common::test_env::scoped([("GITHUB_TOKEN", Some(TOKEN))]);
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    forge.refuse_merge(Some(&format!(
        "forge refused merge with token {TOKEN} and credential {pattern_token}"
    )));
    delivery_run(&fx, &task, "done", JobRunState::Success, None);

    tick(&fx, false, false);

    assert!(forge.merges().is_empty(), "a refused merge stays unmerged");
    fx.assert_status(&task, TaskStatus::Review, "refused merge remains in review");
    let rows = orbit_core::app::audit::list_audit_events_with_kind(
        fx.runtime.stored(),
        None,
        None,
        Some("pull_request".into()),
        None,
        None,
        50,
    )
    .unwrap();
    let refused = rows
        .iter()
        .find(|row| row.command == "pr_merge" && row.subcommand.as_deref() == Some("refused"))
        .expect("refused merge audit row");
    assert_eq!(
        refused.status,
        orbit_types::telemetry::AuditEventStatus::Denied
    );
    let message = refused
        .error_message
        .as_deref()
        .expect("refused merge row stores its refusal reason");
    assert!(message.contains("forge refused merge with token [REDACTED_ENV]"));
    assert!(!message.contains(TOKEN), "credential survived: {message}");
    assert!(
        message.contains("credential [REDACTED_SECRET]"),
        "pattern credential was not redacted: {message}"
    );
    assert!(
        !message.contains(&pattern_token),
        "pattern credential survived: {message}"
    );
    let arguments = refused
        .arguments_json
        .as_deref()
        .expect("refused merge row stores its arguments");
    assert!(
        arguments.contains("forge refused merge with token [REDACTED_ENV]"),
        "arguments keep the redacted refusal reason: {arguments}"
    );
    assert!(
        !arguments.contains(TOKEN),
        "credential survived in arguments: {arguments}"
    );
}

fn a_refused_private_vcs_merge_audit_stores_the_refusal_reason() {
    #[cfg(unix)]
    refused_private_vcs_merge_audit_stores_the_refusal_reason();
}

#[cfg(unix)]
fn refused_private_vcs_merge_audit_stores_the_refusal_reason() {
    use orbit_engine::HostEnvironment;
    use std::os::unix::fs::PermissionsExt;

    // The engine's private `pr.merge` path writes the same audit rows: a
    // synchronous refusal (`merged: false` with its refusal reason) is a
    // `denied` row carrying that reason, while an unsent merge and an
    // ambiguous merge keep their own diagnostics.
    let root = tempfile::TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let gh = root.path().join("gh");
    let answer = root.path().join("answer");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n 'api '*) . '{}';;\n *) exit 99;;\nesac\n",
            answer.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(std::iter::once(root.path().to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let _path_env = orbit_common::test_env::scoped([("PATH", Some(path.to_str().unwrap()))]);
    let fx = Fixture::new();
    let host = orbit_core::test_support::EngineHost::new(&fx.runtime);
    let merge = |pr: &str, report_field: &str, script: &str| {
        std::fs::write(&answer, script).unwrap();
        let mut input = json!({
            "pr": pr,
            "workspace_path": root.path().to_str().unwrap(),
            "strategy": "squash",
            "commit_title": "test merge",
            "commit_message": "test body",
            "reviewed_head_sha": LAND_HEAD,
        });
        input[report_field] = json!(true);
        input["attribution"] = json!({
            "run_id": "jrun-private-merge-test",
            "step_id": "private_merge_test",
        });
        host.run_private_vcs_operation("pr.merge", input).unwrap()
    };

    let refused = merge(
        "8801",
        "report_base_modified",
        concat!(
            "echo 'gh: Base branch was modified. ",
            "Review and try the merge again. (HTTP 405)' >&2; exit 1"
        ),
    );
    assert_eq!(refused["refusal"], "base_modified", "{refused}");
    let unsent = merge(
        "8802",
        "report_merge_not_sent",
        concat!(
            "echo 'Put \"https://api.github.com/repos/owner/repo/pulls/8802/merge\": ",
            "net/http: TLS handshake timeout' >&2; exit 1"
        ),
    );
    assert!(
        unsent["merge_not_sent"]
            .as_str()
            .is_some_and(|diagnostic| diagnostic.contains("TLS handshake timeout")),
        "{unsent}"
    );
    let ambiguous = merge(
        "8803",
        "report_ambiguous",
        "echo 'gh: Server Error (HTTP 502)' >&2; exit 1",
    );
    assert!(
        ambiguous["ambiguous_merge"]
            .as_str()
            .is_some_and(|diagnostic| !diagnostic.is_empty()),
        "{ambiguous}"
    );

    let rows = orbit_core::app::audit::list_audit_events_with_kind(
        fx.runtime.stored(),
        None,
        None,
        Some("pull_request".into()),
        None,
        None,
        50,
    )
    .unwrap();
    let row = |pr: &str, phase: &str| {
        rows.iter()
            .find(|row| {
                row.command == "pr_merge"
                    && row.target_id.as_deref() == Some(pr)
                    && row.subcommand.as_deref() == Some(phase)
            })
            .unwrap_or_else(|| panic!("{phase} merge audit row for PR {pr}"))
    };

    let refused_row = row("8801", "refused");
    assert_eq!(
        refused_row.status,
        orbit_types::telemetry::AuditEventStatus::Denied
    );
    assert_eq!(
        refused_row.error_message.as_deref(),
        Some("base_modified"),
        "refused row carries the refusal reason"
    );
    let arguments = refused_row
        .arguments_json
        .as_deref()
        .expect("refused merge row stores its arguments");
    assert!(
        arguments.contains("\"refusal\":\"base_modified\""),
        "arguments keep the refusal reason: {arguments}"
    );
    assert_eq!(
        row("8801", "requested").error_message,
        None,
        "requested rows have no error"
    );

    let unsent_row = row("8802", "failed");
    assert_eq!(
        unsent_row.status,
        orbit_types::telemetry::AuditEventStatus::Failure
    );
    let unsent_message = unsent_row
        .error_message
        .as_deref()
        .expect("unsent merge row stores its diagnostic");
    assert!(
        unsent_message.contains("TLS handshake timeout"),
        "unsent row keeps its diagnostic: {unsent_message}"
    );

    let ambiguous_row = row("8803", "ambiguous");
    assert_eq!(
        ambiguous_row.status,
        orbit_types::telemetry::AuditEventStatus::Failure
    );
    assert!(
        ambiguous_row
            .error_message
            .as_deref()
            .is_some_and(|diagnostic| !diagnostic.is_empty()),
        "ambiguous row keeps its diagnostic"
    );
}

fn a_succeeded_authorised_run_with_a_passed_observation_is_merged() {
    // ORB-25385: checks observed passed, no run left to merge.
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    observe_passed(&fx, &task);
    let landed = task::land_completion_authorized_tasks(&fx.runtime).unwrap();
    assert_eq!(landed.len(), 1, "{landed:?}");
    assert_eq!(
        (landed[0].pull_request, landed[0].task_id.as_str()),
        (LAND_PR, task.as_str())
    );
    assert_eq!(forge.merges().len(), 1);
    fx.assert_done(&task, "landed and settled");
}

fn a_held_task_is_merged_once_after_its_hold_is_released() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(
        &fx,
        &task,
        "done",
        JobRunState::Held,
        Some("delivery_task_held"),
    );
    // Set, and set again right after a release.
    for _ in 0..2 {
        crate::task_hold_fixture::set(&fx.runtime, &task);
        assert_not_landed(&fx, &forge, &task, "held");
        let refused = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
            .expect_err("a person's landing waits too")
            .to_string();
        for part in [
            "Wait for the vendor",
            "Release is confirmed",
            "human:fixture",
            "--release-hold",
        ] {
            assert!(refused.contains(part), "{part}: {refused}");
        }
        assert!(forge.merges().is_empty());
        crate::task_hold_fixture::release(&fx.runtime, &task);
    }
    assert!(
        follow_ups(&fx, &task).is_empty(),
        "a wait that ends by itself asks nobody for anything"
    );
    tick(&fx, false, false);
    tick(&fx, false, false);
    assert_eq!(forge.merges(), vec![(LAND_PR, LAND_HEAD.to_string())]);
    fx.assert_done(&task, "landed after the release");
}

fn a_released_hold_leaves_the_completion_rule_in_force() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(
        &fx,
        &task,
        "done",
        JobRunState::Held,
        Some("delivery_task_held"),
    );
    let rule = CompletionHold {
        rule: "sensitive paths".into(),
        field: CompletionHoldField::Tags,
        pattern: "sensitive".into(),
        matched: "sensitive".into(),
        matched_task_id: None,
        run_id: "jrun-fixture".into(),
    };
    EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                        .with_decision(Some(TaskDecision::CompletionHeld(rule))),
                ],
                ..TaskAutomationUpdate::default()
            },
        )
        .unwrap();
    crate::task_hold_fixture::set(&fx.runtime, &task);
    assert_not_landed(&fx, &forge, &task, "both");
    crate::task_hold_fixture::release(&fx.runtime, &task);
    assert_not_landed(&fx, &forge, &task, "the rule alone");
}

/// Whoever sets a hold learns what of the task still moves, and the review
/// wait then shows the hold's own words and how to end it.
fn setting_a_hold_names_what_still_moves_and_the_wait_names_the_hold() {
    use orbit_core::app::task::{TaskUpdateAuthority, TaskUpdateParams, TaskWriteScreen};
    use orbit_types::task::{TaskHoldInput, TaskHoldText};

    let (fx, _forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    let hold = |fx: &Fixture, id: &str| {
        let params = TaskUpdateParams {
            hold: Some(TaskHoldInput::Set(TaskHoldText {
                reason: "Wait for the vendor".into(),
                until: "Release is confirmed".into(),
            })),
            ..Default::default()
        };
        task::update_task_screened(
            &fx.runtime,
            id,
            params,
            &TaskWriteScreen::default(),
            TaskUpdateAuthority::default(),
            None,
            None,
        )
        .unwrap()
        .warnings
        .join("\n")
    };
    let idle = fx.add_task("nothing runs yet", TaskStatus::Backlog, &[]);
    assert!(!hold(&fx, &idle).contains("is held"));
    let running = fx.add_task("a run works on it", TaskStatus::InProgress, &[]);
    fx.bind_live_run(&running);
    let run = task::get_task(fx.runtime.stored(), &running)
        .unwrap()
        .job_run_id
        .unwrap();
    let notice = hold(&fx, &running);
    assert!(
        notice.contains(&format!("run {run} goes on until its merge")),
        "{notice}"
    );
    assert!(notice.contains("comes too late"), "{notice}");

    // A follower and an independent owner run can mint the same ID.
    let owner = Fixture::new();
    let (remote, claim, _) = owner.bound_claim(4975, LANDING, true);
    let binding = task::get_task(owner.runtime.stored(), &remote).unwrap();
    assert!(binding.job_run_machine.is_some());
    let collision = binding.job_run_id.unwrap();
    let local = owner
        .runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    owner
        .runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            assert_eq!(
                tx.connection()
                    .execute(
                        "UPDATE job_runs SET run_id = ?1 WHERE run_id = ?2",
                        rusqlite::params![collision, local.run_id]
                    )
                    .unwrap(),
                1
            );
            Ok(())
        })
        .unwrap();
    let notice = hold(&owner, &remote);
    assert!(notice.contains(&format!("claim {claim}")), "{notice}");

    delivery_run(
        &fx,
        &task,
        "done",
        JobRunState::Held,
        Some("delivery_task_held"),
    );
    assert!(hold(&fx, &task).contains("not merged while the hold stands"));
    let next = |case: &str| -> (String, String) {
        let answer = dispatch_tool(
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
        let item = &answer["items"][0];
        let text = |value: &Value| -> String {
            value
                .as_str()
                .unwrap_or_else(|| panic!("{case}: {answer}"))
                .to_string()
        };
        let action = &item["next"];
        if case == "held" {
            assert_eq!(action["tool"], "orbit.task.update");
            assert_eq!(action["input"]["hold"], json!({}));
        } else {
            assert_eq!(action["input"]["action"], "show");
            assert!(!text(&action["summary"]).contains("Release"), "{action}");
        }
        (text(&item["reason"]), text(&action["command"]))
    };
    let (reason, command) = next("held");
    assert!(reason.contains("Wait for the vendor"), "{reason}");
    assert!(command.ends_with("--release-hold"), "{command}");
    crate::task_hold_fixture::release(&fx.runtime, &task);
    let (reason, command) = next("released");
    assert!(!reason.contains("Wait for the vendor"), "{reason}");
    assert!(!command.contains("--release-hold"), "{command}");
}

/// Two tasks of one run share its pull request. Landing one of them by name
/// waits for the other's hold too, also once the other is bound to a later run.
fn a_hold_on_another_task_of_the_delivery_holds_the_merge() {
    for rebound in [false, true] {
        let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
        let other = fx.add_task(
            "another task of the delivery",
            TaskStatus::Review,
            &[LAND_PR],
        );
        let run = delivery_run_for_tasks_at(
            &fx,
            &[&task, &other],
            "done",
            JobRunState::Held,
            Some("delivery_task_held"),
            Utc::now(),
        );
        let other_run = if rebound { "jrun-later" } else { &run };
        for (id, bound) in [(&task, run.as_str()), (&other, other_run)] {
            EngineHost::new(&fx.runtime)
                .apply_task_automation_update(
                    id,
                    TaskAutomationUpdate {
                        job_run_id: Some(bound.to_string()),
                        ..TaskAutomationUpdate::default()
                    },
                )
                .unwrap();
        }
        crate::task_hold_fixture::set(&fx.runtime, &other);
        let refused = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
            .expect_err("the other task is held")
            .to_string();
        assert!(
            refused.contains(&format!("task {other} is held")),
            "rebound {rebound}: {refused}"
        );
        assert!(forge.merges().is_empty(), "rebound {rebound}");
        crate::task_hold_fixture::release(&fx.runtime, &other);
        task::land_task_pull_request(&fx.runtime, &task, Some("operator")).expect("released");
        assert_eq!(forge.merges().len(), 1, "rebound {rebound}");
    }
}

/// The tasks of a run without a record here, or of a run of another host, are
/// unknown, so Orbit sends no merge. A local run with the same ID says nothing
/// about the foreign one. The operator merges by hand and settles the task.
fn a_delivery_whose_run_is_not_on_this_host_is_merged_by_hand() {
    for (case, why) in [
        ("no record", "no record on this host"),
        ("another host", "belongs to another host"),
    ] {
        let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
        let run = delivery_run(&fx, &task, "done", JobRunState::Success, None);
        let foreign = case == "another host";
        let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
            &orbit_store::maintenance::task_registry::task_registry_path(
                &fx.runtime.base().global_root(),
            ),
        )
        .unwrap();
        orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
            registry,
            fx.runtime.base().workspace_id().unwrap(),
            fx.runtime.stored().sqlite_store().unwrap(),
        )
        .unwrap()
        .task
        .document
        .update_task_document(
            &task,
            orbit_store::contract::TaskDocumentUpdateParams {
                actor: "fixture".into(),
                job_run_id: Some(Some(if foreign { run } else { "jrun-gone".into() })),
                job_run_machine: Some(foreign.then(|| orbit_types::task::ExecutionLocation {
                    machine_id: "hm_another_host".into(),
                    machine_name: None,
                })),
                ..Default::default()
            },
        )
        .unwrap();

        let refused = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
            .expect_err("the delivery is unknown");
        assert!(
            matches!(
                refused,
                OrbitError::DeliveryRefused {
                    refusal: orbit_types::workflow::DeliveryRefusal::TaskHeld,
                    ..
                }
            ),
            "{case}: {refused:?}"
        );
        assert!(refused.to_string().contains(why), "{case}: {refused}");
        assert!(forge.merges().is_empty(), "{case}");

        fx.merge(LAND_PR, &task, BOT, &fx.base.clone());
        fx.settle_one(&task);
        fx.assert_done(&task, case);
    }
}

/// A hold cannot be ruled out for a task whose history cannot be read, so it
/// is refused as a task that cannot be read is, not as a store failure.
fn an_unreadable_task_history_refuses_the_merge_as_an_unreadable_task_does() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    let other = fx.add_task(
        "another task of the delivery",
        TaskStatus::Review,
        &[LAND_PR],
    );
    delivery_run_for_tasks_at(
        &fx,
        &[&task, &other],
        "done",
        JobRunState::Success,
        None,
        Utc::now(),
    );
    let log = super::stopped_evidence::events_log(&fx.runtime.base().global_root(), &other);
    // A damaged line before valid ones is no torn append, so no read skips it.
    let mut damaged = b"{not a history entry\n".to_vec();
    damaged.extend(std::fs::read(&log).unwrap());
    std::fs::write(log, damaged).unwrap();

    let refused = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
        .expect_err("the other task's history is unreadable");
    assert!(
        matches!(
            refused,
            OrbitError::DeliveryRefused {
                refusal: orbit_types::workflow::DeliveryRefusal::TaskHeld,
                ..
            }
        ),
        "{refused:?}"
    );
    let why = format!("task {other} could not be read directly before the merge");
    assert!(refused.to_string().contains(&why), "{refused}");
    assert!(forge.merges().is_empty());
}

fn a_bare_no_drain_tag_does_not_hold_the_merge() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    observe_passed(&fx, &task);
    task::update_task_as_human(
        &fx.runtime,
        &task,
        task::TaskUpdateParams {
            tags: Some(vec!["no-drain".into()]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    task::land_task_pull_request(&fx.runtime, &task, Some("operator")).expect("the tag is no hold");
    assert_eq!(forge.merges().len(), 1);
}

fn a_delivery_without_completion_authority_records_who_merges_it() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(&fx, &task, "review", JobRunState::Success, None);
    observe_passed(&fx, &task);
    for _ in 0..2 {
        assert!(
            task::land_completion_authorized_tasks(&fx.runtime)
                .unwrap()
                .is_empty()
        );
    }
    assert!(forge.merges().is_empty(), "no authority, no merge");
    fx.assert_status(&task, TaskStatus::Review, "left for the operator");
    let recorded = follow_ups(&fx, &task);
    assert_eq!(recorded.len(), 1, "recorded once: {recorded:?}");
    assert_eq!(
        (
            recorded[0].code.as_str(),
            recorded[0].owner.as_str(),
            recorded[0].pull_request
        ),
        ("completion_not_authorized", "operator", LAND_PR)
    );
}

fn a_stopped_authorised_run_is_not_reported_as_unauthorised() {
    // ORB-25995: a `completion: done` run that failed after a passed
    // observation had authority; it must not be told to merge by hand.
    for (state, code) in [
        (JobRunState::Failed, None),
        (JobRunState::Held, Some("review_budget_exhausted")),
    ] {
        let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
        delivery_run(&fx, &task, "done", state, code);
        observe_passed(&fx, &task);
        assert!(
            task::land_completion_authorized_tasks(&fx.runtime)
                .unwrap()
                .is_empty()
        );
        assert!(forge.merges().is_empty(), "a stopped run is not landed");
        assert!(
            follow_ups(&fx, &task).is_empty(),
            "{state:?}: no missing-authority follow-up: {:?}",
            follow_ups(&fx, &task)
        );
    }
}

fn an_authorised_conflicting_pull_request_records_its_follow_up_once() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Conflicting);
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    for _ in 0..2 {
        assert!(
            task::land_completion_authorized_tasks(&fx.runtime)
                .unwrap()
                .is_empty()
        );
    }
    assert!(forge.merges().is_empty(), "a conflict never merges");
    fx.assert_status(&task, TaskStatus::Review, "conflict stays review");
    let recorded = follow_ups(&fx, &task);
    assert_eq!(recorded.len(), 1, "recorded once: {recorded:?}");
    assert_eq!(recorded[0].code, "pull_request_conflicting");
}

fn two_open_delivery_pull_requests_record_one_ambiguity_follow_up() {
    // ORB-25997: two open pull requests deliver the task, so the sweep must not
    // pick one, and must leave the operator a reason instead of only logging.
    const SECOND_PR: u64 = LAND_PR + 1;
    let fx = Fixture::new();
    let task = fx.add_task("Ambiguous land", TaskStatus::Review, &[LAND_PR, SECOND_PR]);
    fx.forge
        .script_land(&task, &fx.base.clone(), &[], MergeabilityAnswer::Mergeable);
    fx.forge.0.lock().unwrap().open.insert(
        SECOND_PR,
        ForgePullRequest {
            number: SECOND_PR,
            head_branch: format!("orbit/{task}-5a5a5a5a"),
            body: format!("Delivers {task}.\n\nOrbit run jrun-2"),
            author: BOT.into(),
        },
    );
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    for _ in 0..2 {
        assert!(
            task::land_completion_authorized_tasks(&fx.runtime)
                .unwrap()
                .is_empty()
        );
    }
    assert!(
        fx.forge.merges().is_empty(),
        "an ambiguous delivery never merges"
    );
    fx.assert_status(&task, TaskStatus::Review, "left for the operator");
    let recorded = follow_ups(&fx, &task);
    assert_eq!(recorded.len(), 1, "recorded once: {recorded:?}");
    assert_eq!(recorded[0].code, "ambiguous_delivery_pull_requests");
    assert_eq!(recorded[0].owner, "operator");
    assert!(
        recorded[0].detail.contains(&LAND_PR.to_string())
            && recorded[0].detail.contains(&SECOND_PR.to_string()),
        "names both pull requests: {}",
        recorded[0].detail
    );
}

fn a_retargeted_pull_request_is_not_merged_and_lands_once_restored() {
    // ORB-26002: retargeting the PR after candidate selection preserves the
    // head SHA; neither the second read in auto_land_one nor the final merge
    // read in merge_delivery_pull_request may issue a merge against another branch.
    for bases in [
        // Retargeted between Read #1 (candidate selection) and Read #2 (auto_land_one).
        vec!["other-branch"],
        // Retargeted between Read #2 (auto_land_one) and Read #3 (merge_delivery_pull_request).
        vec!["stable", "other-branch"],
    ] {
        let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
        let stable = fx.base.clone();
        let scripted: Vec<&str> = std::iter::once(stable.as_str())
            .chain(
                bases
                    .iter()
                    .map(|b| if *b == "stable" { stable.as_str() } else { *b }),
            )
            .collect();
        forge.script_base_answers(&scripted, "other-branch");
        delivery_run(
            &fx,
            &task,
            "done",
            JobRunState::Held,
            Some("delivery_check_runs_absent"),
        );

        tick(&fx, false, false);
        assert!(
            forge.merges().is_empty(),
            "retargeted PR must never receive a merge request ({bases:?})"
        );
        fx.assert_status(&task, TaskStatus::Review, "retargeted PR stays in review");
        let recorded = follow_ups(&fx, &task);
        assert_eq!(
            recorded.len(),
            1,
            "recorded follow-up ({bases:?}): {recorded:?}"
        );
        assert_eq!(recorded[0].code, "merge_refused");
        assert!(
            recorded[0].detail.contains("other-branch"),
            "detail names the changed target: {}",
            recorded[0].detail
        );

        // Retargeting back to the stable eligible branch lets the next sweep land it.
        forge.script_base_answers(&[], &stable);
        tick(&fx, false, false);
        assert_eq!(
            forge.merges(),
            vec![(LAND_PR, LAND_HEAD.to_string())],
            "restored target lands on the next sweep ({bases:?})"
        );
        fx.assert_done(&task, "restored target settles to done");
    }
}

fn alternating_blockers_on_one_head_record_each_code_once() {
    // ORB-25996: a failed check, then green checks awaiting the pre-landing
    // review, then the failed check again on the same head. Each code is
    // written once per head; a new head writes its own.
    let fx = Fixture::with_config("[review]\ntiming = \"before_landing\"\n");
    let task = fx.add_task("Alternating blockers", TaskStatus::Review, &[LAND_PR]);
    fx.forge
        .script_land(&task, &fx.base.clone(), &[], MergeabilityAnswer::Mergeable);
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    let owner_pass = || task::land_completion_authorized_tasks(&fx.runtime).unwrap();

    fx.forge.report_failed_checks(&["Check"]);
    assert!(owner_pass().is_empty());
    fx.forge.report_failed_checks(&[]);
    assert!(owner_pass().is_empty());
    fx.forge.report_failed_checks(&["Check"]);
    assert!(owner_pass().is_empty());
    assert!(fx.forge.merges().is_empty(), "a blocked head never merges");
    fx.assert_status(&task, TaskStatus::Review, "blocked stays in review");
    let recorded = follow_ups(&fx, &task);
    assert_eq!(
        recorded
            .iter()
            .map(|entry| (entry.code.as_str(), entry.head_sha.as_deref()))
            .collect::<Vec<_>>(),
        [
            ("required_checks_failed", Some(LAND_HEAD)),
            ("review_not_settled", Some(LAND_HEAD)),
        ],
        "each code is recorded once on the head: {recorded:?}"
    );

    let moved = "5a".repeat(20);
    fx.forge.move_head(&moved);
    fx.forge.report_failed_checks(&["Check"]);
    assert!(owner_pass().is_empty());
    let recorded = follow_ups(&fx, &task);
    assert_eq!(
        recorded
            .iter()
            .map(|entry| (entry.code.as_str(), entry.head_sha.as_deref()))
            .collect::<Vec<_>>(),
        [
            ("required_checks_failed", Some(LAND_HEAD)),
            ("review_not_settled", Some(LAND_HEAD)),
            ("required_checks_failed", Some(moved.as_str())),
        ],
        "a new head records its own follow-up: {recorded:?}"
    );
}

fn second_read_rerun_or_changed_head_waits_while_forge_refusal_records_reason() {
    // ORB-26001: a pending rerun or moved head on the second blockers read in
    // merge_delivery_pull_request must leave the merge unissued without
    // recording `merge_refused`; a newly discovered conflict records
    // `pull_request_conflicting`; an actual forge refusal records `merge_refused`
    // with the forge's reason.

    // 1. Pending rerun between Read #1 and Read #2 waits and lands once green.
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    forge.script_pending_checks(&[&[], &["Test"]], &["Test"]);
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    tick(&fx, false, false);
    assert!(
        forge.merges().is_empty(),
        "pending rerun on second read leaves merge unissued"
    );
    fx.assert_status(&task, TaskStatus::Review, "pending rerun waits in review");
    assert!(
        follow_ups(&fx, &task).is_empty(),
        "pending rerun on second read records no follow-up: {:?}",
        follow_ups(&fx, &task)
    );
    forge.script_pending_checks(&[], &[]);
    tick(&fx, false, false);
    assert_eq!(forge.merges(), vec![(LAND_PR, LAND_HEAD.to_string())]);
    fx.assert_done(&task, "lands once rerun finishes");

    // 2. Head moved between Read #1 and Read #2 leaves merge unissued with no
    //    `merge_refused`, then evaluates and lands the new head on the next tick.
    let moved = "5a".repeat(20);
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    forge.script_head_answers(&[LAND_HEAD, &moved], &moved);
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    tick(&fx, false, false);
    assert!(
        forge.merges().is_empty(),
        "changed head on second read leaves merge unissued"
    );
    fx.assert_status(&task, TaskStatus::Review, "changed head waits in review");
    assert!(
        follow_ups(&fx, &task).is_empty(),
        "changed head on second read records no merge_refused follow-up: {:?}",
        follow_ups(&fx, &task)
    );
    tick(&fx, false, false);
    assert_eq!(forge.merges(), vec![(LAND_PR, moved)]);
    fx.assert_done(&task, "new green head lands on the next pass");

    // 3. Conflict discovered on Read #2 records `pull_request_conflicting`, not `merge_refused`.
    let (fx, forge, task) = mergeability_land(
        &[
            MergeabilityAnswer::Mergeable,
            MergeabilityAnswer::Conflicting,
        ],
        MergeabilityAnswer::Conflicting,
    );
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    tick(&fx, false, false);
    assert!(forge.merges().is_empty(), "conflicting PR never merges");
    let recorded = follow_ups(&fx, &task);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].code, "pull_request_conflicting");

    // 4. Actual forge refusal from merge_pull_request still records `merge_refused` with its reason.
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    forge.refuse_merge(Some("Required status check \"ci\" is expected"));
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    tick(&fx, false, false);
    assert!(forge.merges().is_empty());
    fx.assert_status(&task, TaskStatus::Review, "forge refusal stays in review");
    let recorded = follow_ups(&fx, &task);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].code, "merge_refused");
    assert!(
        recorded[0]
            .detail
            .contains("Required status check \"ci\" is expected"),
        "forge refusal quotes its reason: {}",
        recorded[0].detail
    );
}

/// A merge that never reached the forge (a failed pre-send read or audit) is
/// not a refusal: the sweep records no follow-up or decision, direct landing
/// reports the underlying failure rather than a landing refusal, and the same
/// head lands once the failure clears.
fn an_unsent_merge_is_no_forge_refusal_and_the_same_head_lands_once_recovered() {
    const REASON: &str = "repository method lookup failed";

    // The sweep: repeated unsent attempts stop nothing.
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    forge.not_send_merge(Some(REASON));
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    for _ in 0..2 {
        tick(&fx, false, false);
    }
    assert!(forge.merges().is_empty(), "nothing was sent");
    fx.assert_status(&task, TaskStatus::Review, "an unsent merge stays in review");
    assert!(
        follow_ups(&fx, &task).is_empty(),
        "an unsent merge records no follow-up: {:?}",
        follow_ups(&fx, &task)
    );
    forge.not_send_merge(None);
    tick(&fx, false, false);
    assert_eq!(forge.merges(), vec![(LAND_PR, LAND_HEAD.to_string())]);
    fx.assert_done(&task, "the same head lands once the read recovers");

    // Direct landing: the underlying failure, not a landing refusal.
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    forge.not_send_merge(Some(REASON));
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    let error = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
        .expect_err("an unsent merge does not land");
    assert!(
        !matches!(error, orbit_common::OrbitError::PolicyDenied(_)),
        "an unsent merge is not a refusal: {error}"
    );
    let message = error.to_string();
    assert!(
        message.contains(REASON) && !message.contains("task_landing_refused"),
        "{message}"
    );
    assert!(forge.merges().is_empty());
    forge.not_send_merge(None);
    task::land_task_pull_request(&fx.runtime, &task, Some("operator")).expect("retry lands");
    fx.assert_done(&task, "the retry lands the same head");
}

/// The sweep tick and the owner pass leave `task` and its open pull request
/// alone: nothing merged, nothing settled.
fn assert_not_landed(fx: &Fixture, forge: &FakeForge, task: &str, case: &str) {
    tick(fx, false, false);
    let landed = task::land_completion_authorized_tasks(&fx.runtime).unwrap();
    assert!(landed.is_empty(), "{case}: {landed:?}");
    assert!(
        forge.merges().is_empty(),
        "{case}: the pull request is not merged"
    );
    fx.assert_status(task, TaskStatus::Review, case);
}

fn an_authorised_delivery_held_for_unmet_criteria_is_not_merged_or_settled() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(
        &fx,
        &task,
        "done",
        JobRunState::Held,
        Some("delivery_check_runs_absent"),
    );
    fx.report_partial_criterion(&task);
    assert_not_landed(&fx, &forge, &task, "active report");
}

fn an_authorised_delivery_with_an_unreadable_unmet_criteria_report_is_not_merged() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    observe_passed(&fx, &task);
    fx.report_unmet_criteria(&task, "not json");
    assert_not_landed(&fx, &forge, &task, "unreadable report");
}

fn an_authorised_delivery_lands_once_its_unmet_criteria_report_is_cleared() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    observe_passed(&fx, &task);
    fx.report_partial_criterion(&task);
    assert_not_landed(&fx, &forge, &task, "active report");
    fx.clear_unmet_criteria(&task);
    let landed = task::land_completion_authorized_tasks(&fx.runtime).unwrap();
    assert_eq!(landed.len(), 1, "{landed:?}");
    assert_eq!(forge.merges().len(), 1);
    fx.assert_done(&task, "a cleared report lands normally");
}

/// The blockers reads one landing pass spends on an unmoved base, the last of
/// them being the reread immediately before the merge.
fn reads_of_one_landing(direct: bool) -> u32 {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    if direct {
        task::land_task_pull_request(&fx.runtime, &task, Some("operator")).unwrap();
    } else {
        tick(&fx, false, false);
    }
    assert_eq!(forge.merges(), vec![(LAND_PR, LAND_HEAD.to_string())]);
    forge.reads()
}

fn a_base_that_moves_after_its_blockers_read_refuses_the_merge() {
    // The 09:10Z ruling: the base a merge was judged on is reread just
    // before the merge. The sweep and the direct landing both send it.
    let judged = judged_merge_base;
    let moves = [
        (
            "retarget",
            ForgeMergeBase {
                base_branch: "other-base".into(),
                ..judged()
            },
            "now targets base 'other-base'",
        ),
        (
            "advance",
            ForgeMergeBase {
                base_sha: "moved-tip".into(),
                ..judged()
            },
            "moved from base-tip to moved-tip",
        ),
        (
            "policy",
            ForgeMergeBase {
                required_gates: vec![orbit_types::workflow::RequiredGate {
                    context: "Lint".into(),
                    app_id: None,
                }],
                ..judged()
            },
            "changed its required-check policy",
        ),
    ];
    for direct in [false, true] {
        let reads = reads_of_one_landing(direct);
        for (case, moved, names) in &moves {
            let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
            let mut bases = vec![judged(); reads as usize - 1];
            bases.push(moved.clone());
            forge.script_merge_base_answers(bases);
            delivery_run(&fx, &task, "done", JobRunState::Success, None);
            let detail = if direct {
                task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
                    .expect_err("a moved base does not land")
                    .to_string()
            } else {
                tick(&fx, false, false);
                let recorded = follow_ups(&fx, &task);
                assert_eq!(recorded.len(), 1, "{case}: {recorded:?}");
                recorded[0].detail.clone()
            };
            assert!(
                forge.merges().is_empty(),
                "{case} (direct {direct}): no merge is sent"
            );
            assert_eq!(forge.reads(), reads, "{case}: the reread is the last read");
            fx.assert_status(&task, TaskStatus::Review, case);
            assert!(
                detail.contains("delivery_evidence_stale")
                    && detail.contains(names)
                    && detail.contains("no merge was sent"),
                "{case} (direct {direct}): {detail}"
            );
        }
    }
}

fn fresh_check_blockers_on_final_reread_refuse_the_merge() {
    // Same head, base and policy, initially green, then an applicable pending
    // or failed required check appears in the final `confirm_forge_merge_base`
    // reread: neither direct landing nor the owner sweep may merge or record
    // required-check success for that attempt.
    for direct in [false, true] {
        let reads = reads_of_one_landing(direct);
        for case in ["pending", "failed"] {
            let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
            let mut per_read: Vec<&[&str]> = vec![&[]; reads as usize - 1];
            per_read.push(&["Lint"]);
            if case == "pending" {
                forge.script_pending_checks(&per_read, &["Lint"]);
            } else {
                forge.script_failed_checks(&per_read, &["Lint"]);
            }
            delivery_run(&fx, &task, "done", JobRunState::Success, None);
            if direct {
                let error = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
                    .expect_err("fresh check blocker on final reread must refuse direct landing")
                    .to_string();
                assert!(
                    error.contains("task_landing_refused") && error.contains("Lint"),
                    "{case} (direct): {error}"
                );
            } else {
                tick(&fx, false, false);
                let recorded = follow_ups(&fx, &task);
                if case == "pending" {
                    assert!(
                        recorded.is_empty(),
                        "pending on final reread records no follow-up: {recorded:?}"
                    );
                } else {
                    assert_eq!(recorded.len(), 1, "{case}: {recorded:?}");
                    assert_eq!(recorded[0].code, "required_checks_failed");
                    assert!(
                        recorded[0].detail.contains("Lint"),
                        "follow-up names the failed check: {}",
                        recorded[0].detail
                    );
                }
            }
            assert!(
                forge.merges().is_empty(),
                "{case} (direct {direct}): no merge is sent"
            );
            assert_eq!(
                forge.reads(),
                reads,
                "{case} (direct {direct}): the reread is the last read"
            );
            fx.assert_status(&task, TaskStatus::Review, case);
            let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
            assert!(
                !history
                    .iter()
                    .any(|entry| entry.event == "pre_merge_evidence_recorded"),
                "{case} (direct {direct}): no required-check success recorded: {history:?}"
            );

            // Clearing the blocker lets the normal exact-head merge proceed and
            // records evidence from the fresh green snapshot rather than the
            // earlier read.
            forge.script_pending_checks(&[], &[]);
            forge.script_failed_checks(&[], &[]);
            let mut passed: Vec<&[&str]> = vec![&["Test"]; reads as usize - 1];
            passed.push(&["FreshGate"]);
            forge.script_passed_checks(&passed);
            if direct {
                task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
                    .expect("stable green retry lands");
            } else {
                tick(&fx, false, false);
            }
            assert_eq!(
                forge.merges(),
                vec![(LAND_PR, LAND_HEAD.to_string())],
                "{case} (direct {direct}): green retry merges at exact head"
            );
            fx.assert_done(&task, "stable green retry settles to done");
            let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
            let evidence: Vec<_> = history
                .iter()
                .filter(|entry| entry.event == "pre_merge_evidence_recorded")
                .filter_map(|entry| entry.note.as_deref())
                .collect();
            assert_eq!(
                evidence.len(),
                1,
                "{case} (direct {direct}): one evidence record: {evidence:?}"
            );
            assert!(
                evidence[0].contains("FreshGate") && !evidence[0].contains("Test"),
                "{case} (direct {direct}): evidence comes from the fresh reread: {}",
                evidence[0]
            );
        }
    }
}

/// [ORB-39484] Ordinary `orbit.workflow.land` and the owner sweep both refuse
/// to merge when any required check (rulesets + classic protection, including
/// `enforce_admins: false`) is unreported, inconclusive or unreadable.
fn landing_refuses_unreported_inconclusive_or_unreadable_checks() {
    for direct in [false, true] {
        for case in ["unreported", "inconclusive", "unreadable"] {
            let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
            {
                let mut state = forge.0.lock().unwrap();
                state.requires_status_checks = Some(true);
                match case {
                    "unreported" => state.missing_checks.push("classic-ci".into()),
                    "inconclusive" => state.inconclusive_checks.push("Test".into()),
                    "unreadable" => state.requires_status_checks = None,
                    _ => unreachable!(),
                }
            }
            delivery_run(&fx, &task, "done", JobRunState::Success, None);
            if direct {
                let error = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
                    .expect_err("incomplete required checks must refuse direct landing")
                    .to_string();
                assert!(
                    error.contains("task_landing_refused"),
                    "{case} (direct): {error}"
                );
            } else {
                tick(&fx, false, false);
            }
            assert!(
                forge.merges().is_empty(),
                "{case} (direct {direct}): must not merge"
            );
            fx.assert_status(&task, TaskStatus::Review, case);
        }
    }

    // Real GhTaskPrForge with classic protection `enforce_admins: false`:
    // one classic check passed (`isRequired: false`) while a second classic
    // check has not reported yet. Both direct landing and owner sweep refuse.
    #[cfg(unix)]
    for direct in [false, true] {
        use orbit_core::runtime::task_pr_forge::GhTaskPrForge;
        use std::os::unix::fs::PermissionsExt;

        let (mut fx, _, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
        delivery_run(&fx, &task, "done", JobRunState::Success, None);
        let scratch = tempfile::TempDir::new().unwrap();
        let merge_log = scratch.path().join("merges.log");
        let pr_branch = format!("orbit/{task}-47642870");
        let pr_body = format!("Delivers {task}.\n\nOrbit run jrun-1");
        let graphql = scratch.path().join("graphql.json");
        std::fs::write(
            &graphql,
            json!({"data":{"repository":{"pullRequest":{
                "state":"OPEN","body":pr_body,"author":{"login":BOT},
                "headRefName":pr_branch,"headRefOid":LAND_HEAD,"mergeable":"MERGEABLE",
                "baseRefName":"main",
                "baseRef":{"branchProtectionRule":null,"target":{"oid":"base-tip"}},
                "commits":{"nodes":[{"commit":{"oid":LAND_HEAD,"statusCheckRollup":{"contexts":{
                    "pageInfo":{"hasNextPage":false},
                    "nodes":[{"__typename":"CheckRun","name":"ci-ubuntu","status":"COMPLETED",
                        "conclusion":"SUCCESS","isRequired":false,
                        "checkSuite":{"app":{"databaseId":15368}}}]
                }}}}]}
            }}}})
            .to_string(),
        )
        .unwrap();
        let pr_view = scratch.path().join("pr-view.json");
        std::fs::write(
            &pr_view,
            json!({
                "number": LAND_PR,
                "state": "OPEN",
                "headRefName": pr_branch,
                "baseRefName": "main",
                "body": pr_body,
                "url": format!("https://github.com/owner/repo/pull/{LAND_PR}"),
                "author": {"login": BOT}
            })
            .to_string(),
        )
        .unwrap();
        let protection = scratch.path().join("protection.json");
        std::fs::write(
            &protection,
            json!({
                "enforce_admins": {"enabled": false},
                "required_status_checks": {
                    "strict": false,
                    "contexts": ["ci-ubuntu", "ci-macos"],
                    "checks": [
                        {"context": "ci-ubuntu", "app_id": null},
                        {"context": "ci-macos", "app_id": null}
                    ]
                }
            })
            .to_string(),
        )
        .unwrap();
        let gh = scratch.path().join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\ncase \"$*\" in\n\
                 *graphql*) cat '{}' ;;\n\
                 *'pr view'*) cat '{}' ;;\n\
                 *'pr list'*) printf '[%s]' \"$(cat '{}')\" ;;\n\
                 *'api user'*) echo '{}' ;;\n\
                 *'repo view'*) echo '{{\"squashMergeAllowed\":true}}' ;;\n\
                 *'/protection'*) cat '{}' ;;\n\
                 *'/rules/branches/'*) echo '[]' ;;\n\
                 *'/merge'*) echo \"$*\" >> '{}'; echo '{{\"merged\":true,\"sha\":\"{MERGE_COMMIT}\"}}' ;;\n\
                 *) exit 99 ;;\nesac\n",
                graphql.display(),
                pr_view.display(),
                pr_view.display(),
                BOT,
                protection.display(),
                merge_log.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = orbit_common::Env::from_vars([
            (
                "PATH".to_string(),
                format!("{}:/usr/bin:/bin", scratch.path().display()),
            ),
            ("HOME".to_string(), scratch.path().display().to_string()),
        ]);
        fx.runtime = orbit_core::runtime::with_task_pr_forge(
            fx.runtime.clone(),
            std::sync::Arc::new(GhTaskPrForge::new(&env)),
        );
        if direct {
            let error = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
                .expect_err("unreported classic check under enforce_admins=false must refuse")
                .to_string();
            assert!(error.contains("task_landing_refused"), "gh direct: {error}");
        } else {
            tick(&fx, false, false);
        }
        assert!(
            !merge_log.exists(),
            "gh (direct {direct}): must not send merge while classic check ci-macos is unreported"
        );
        fx.assert_status(&task, TaskStatus::Review, "gh enforce_admins=false");
    }
}

fn repeated_land_refusals_log_once_per_reason_across_fresh_passes() {
    let (fx, forge, task) = mergeability_land(&[], MergeabilityAnswer::Mergeable);
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    observe_passed(&fx, &task);
    forge.fail_merge(Some("forge down"));

    let mut land_lines = 0usize;
    let mut summaries = Vec::new();
    for pass in 0..100 {
        if pass == 1 {
            rewind_land_summary(&fx);
        }
        forge.reset_blockers_reads();
        let (_, lines) = super::capture_external_merge_warnings(|| {
            assert!(
                task::land_completion_authorized_tasks(&fx.runtime)
                    .expect("land pass")
                    .is_empty()
            );
        });
        land_lines += land_warnings(&lines).len();
        summaries.extend(lines.into_iter().filter(|line| {
            line.message
                .contains("settlement pass refusals still waiting")
        }));
    }
    assert_eq!(land_lines, 1, "one hundred passes leave one land line");
    assert_eq!(summaries.len(), 1, "{summaries:?}");
    assert_eq!(
        summaries[0].fields.get("pass").map(String::as_str),
        Some("land")
    );
    assert_eq!(
        summaries[0].fields.get("waiting_tasks").map(String::as_str),
        Some("1"),
        "{summaries:?}"
    );
    let stored = land_refusal_state(&fx);
    assert!(
        stored.open.keys().any(|key| key.contains(&task)),
        "the open refusal is on disk between ticks: {stored:?}"
    );

    forge.fail_merge(Some("forge refused the merge"));
    forge.reset_blockers_reads();
    let (_, changed) = super::capture_external_merge_warnings(|| {
        task::land_completion_authorized_tasks(&fx.runtime).expect("changed reason");
    });
    assert_eq!(
        land_warnings(&changed).len(),
        1,
        "a changed reason logs at once: {changed:?}"
    );

    crate::task_hold_fixture::set(&fx.runtime, &task);
    forge.reset_blockers_reads();
    let (_, held) = super::capture_external_merge_warnings(|| {
        task::land_completion_authorized_tasks(&fx.runtime).expect("held pass");
    });
    assert!(
        land_warnings(&held).is_empty(),
        "a hold is not the land refusal: {held:?}"
    );
    assert!(
        land_refusal_state(&fx)
            .open
            .keys()
            .all(|key| !key.contains(&task)),
        "a refusal that ended is dropped"
    );

    crate::task_hold_fixture::release(&fx.runtime, &task);
    forge.fail_merge(Some("forge refused the merge"));
    forge.reset_blockers_reads();
    let (_, returned) = super::capture_external_merge_warnings(|| {
        task::land_completion_authorized_tasks(&fx.runtime).expect("refusal returned");
    });
    assert_eq!(
        land_warnings(&returned).len(),
        1,
        "a refusal that ended and came back logs at once: {returned:?}"
    );

    let path = land_cursor_path(&fx);
    std::fs::remove_file(&path).expect("drop cursor state");
    forge.reset_blockers_reads();
    let (_, lost) = super::capture_external_merge_warnings(|| {
        task::land_completion_authorized_tasks(&fx.runtime).expect("missing state");
    });
    assert_eq!(
        land_warnings(&lost).len(),
        1,
        "lost state logs the current refusal once: {lost:?}"
    );
    forge.reset_blockers_reads();
    let (_, quiet) = super::capture_external_merge_warnings(|| {
        task::land_completion_authorized_tasks(&fx.runtime).expect("state rewritten");
    });
    assert!(
        land_warnings(&quiet).is_empty(),
        "the rewritten state keeps the next pass quiet: {quiet:?}"
    );

    std::fs::write(&path, b"{not json").expect("corrupt cursor");
    let before = std::fs::read(&path).expect("read corrupt cursor");
    forge.reset_blockers_reads();
    let (_, unreadable) = super::capture_external_merge_warnings(|| {
        assert!(
            task::land_completion_authorized_tasks(&fx.runtime)
                .expect("unreadable state still runs the pass")
                .is_empty()
        );
    });
    assert_eq!(std::fs::read(&path).expect("cursor bytes"), before);
    assert_eq!(
        land_warnings(&unreadable).len(),
        1,
        "an unreadable file logs the refusal and hides nothing: {unreadable:?}"
    );
}

fn land_warnings(lines: &[super::LoggedWarning]) -> Vec<&super::LoggedWarning> {
    lines
        .iter()
        .filter(|line| {
            line.message
                .contains("could not land a task's delivered pull request")
        })
        .collect()
}

fn land_cursor_path(fx: &Fixture) -> std::path::PathBuf {
    orbit_store::cursor_state_path(&fx.runtime.base().paths().state_dir)
}

fn land_refusal_state(fx: &Fixture) -> orbit_types::workflow::SettlementRefusalLog {
    orbit_store::AutoTaskStore::cursor_store(&land_cursor_path(fx))
        .read()
        .auto_task()
        .get()
        .expect("read cursor")
        .settlement_refusals
}

fn rewind_land_summary(fx: &Fixture) {
    let past = (chrono::Utc::now() - chrono::Duration::minutes(61)).to_rfc3339();
    orbit_store::AutoTaskStore::cursor_store(&land_cursor_path(fx))
        .write(|tx| {
            let mut session = tx.auto_task()?;
            session
                .state
                .settlement_refusals
                .summary_at
                .insert("land".to_string(), past);
            session.put()?;
            Ok(())
        })
        .expect("rewind hourly summary");
}

fn a_non_successor_stopped_publication_checks_its_open_pr_url() {
    let published = conflicting_success();
    let repo_root = published.runtime.base().paths().repo_root.clone();
    let pull = published
        .runtime
        .host()
        .task_pr_forge()
        .open_pull_requests(&repo_root)
        .unwrap()
        .into_iter()
        .next()
        .expect("published PR");
    let forge = std::sync::Arc::new(UrlPinForge {
        pull,
        head_sha: published.head.clone(),
        url: std::sync::Mutex::new(Some("https://github.com/other/repository/pull/17".into())),
        url_reads: std::sync::atomic::AtomicUsize::new(0),
        merges: std::sync::Mutex::new(Vec::new()),
    });
    let rt = orbit_core::runtime::with_task_pr_forge(published.runtime.clone(), forge.clone());

    let landed = task::land_completion_authorized_tasks(&rt).unwrap();
    assert!(landed.is_empty(), "mismatched URL must block auto-land");
    assert!(
        forge.url_reads.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "auto_land_one must pin publication.url so merge_delivery_pull_request checks it"
    );
    assert!(
        forge.merges.lock().unwrap().is_empty(),
        "no merge may be sent when the open PR URL does not match the publication"
    );
}
