//! The ORB-33362 lineage [ORB-34198]: the bound run published pull request
//! 17 and held on an expired completion budget; an out-of-run auto-fix
//! hand-back of it auto-fixed the head, then its own final recovery resumed
//! from `commit`, rebased the repair onto an advanced base, force-pushed the
//! same branch and held again. Both pushes are Orbit's own, so owner landing
//! judges the republished head as the task's publication, and source repair
//! on the newest held run keeps the candidate.

use orbit_core::app::task;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::{
    FinalRecoveryCheckpoint, PR_AUTO_FIX_PUSHED_EVENT, PrAutoFixBlocker, PrAutoFixPush,
};
use std::sync::Arc;

use super::*;
use crate::task_delivery::source_repair::handoff_landing::{
    Forge, record_review_certificate, squash_on_merge,
};

/// The fixture, the held retry, and the head the retry republished.
struct Republished {
    f: Fixture,
    retry: JobRun,
    auto_fixed: String,
    republished: String,
}

fn system_entry(event: &str, note: String) -> TaskHistoryEntry {
    TaskHistoryEntry {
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
    }
}

/// Commit `file` with `text` on the checked-out branch and return its head.
fn commit_file(repo: &std::path::Path, file: &str, text: &str, message: &str) -> String {
    std::fs::write(repo.join(file), text).unwrap();
    git(repo, &["add", file]);
    git(repo, &["commit", "-qm", message]);
    git(repo, &["rev-parse", "HEAD"])
}

/// Rename the fixture's branch to one the default `{prefix}/{task_id}-{hash}`
/// template names, as a real delivery's is, so owner landing reads its pull
/// request as the task's delivery.
fn name_branch_by_convention(f: &mut Fixture) {
    let named = format!("orbit/{}-0c0ffee0", f.task);
    git(&f.repo, &["branch", "-m", &f.branch, &named]);
    git(&f.repo, &["push", "-q", "origin", &named]);
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    state.pipeline = serde_json::from_str(
        &state
            .pipeline
            .to_string()
            .replace(&format!("\"{}\"", f.branch), &format!("\"{named}\"")),
    )
    .unwrap();
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    f.state = state;
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefName"] = json!(named);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    f.branch = named;
}

fn republished_retry_lineage() -> Republished {
    let mut f = held_completion_fixture_with(DeliveryRefusal::CompletionBudgetExpired);
    name_branch_by_convention(&mut f);
    let retry = insert_held_retry(
        &f,
        json!({
            "task_ids": [f.task],
            "completion": "done",
            "auto_fix": true,
            "out_of_run_auto_fix": {
                "task_id": f.task,
                "pr_number": "17",
                "head_sha": f.head,
                "source_run_id": f.source.run_id,
                "drain_run_id": "drain-1",
                "hold_code": DeliveryRefusal::CompletionBudgetExpired.error_code(),
            },
        }),
        DeliveryRefusal::CompletionBudgetExpired,
    );

    // The retry's auto-fix crew pushed a repaired head (3d65f773 → 54b508f5).
    let auto_fixed = commit_file(&f.repo, "source.txt", "auto-fixed\n", "auto-fix repair");
    git(&f.repo, &["push", "-q", "origin", &f.branch]);
    let push = PrAutoFixPush {
        pr_number: "17".into(),
        from_head_sha: f.head.clone(),
        to_head_sha: auto_fixed.clone(),
        blocker: PrAutoFixBlocker::FailedChecks,
        run_id: retry.run_id.clone(),
    };
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![system_entry(
                    PR_AUTO_FIX_PUSHED_EVENT,
                    serde_json::to_string(&push).unwrap(),
                )],
                ..Default::default()
            },
        )
        .unwrap();

    // Its final recovery committed a repair on that head, the base advanced,
    // and the resumed host steps rebased and force-pushed (→ c9f97721).
    let repaired = commit_file(&f.repo, "source.txt", "recovered\n", "recovery repair");
    git(&f.repo, &["checkout", "-q", "main"]);
    let new_base = commit_file(&f.repo, "later-base.txt", "later\n", "advance the base");
    git(&f.repo, &["push", "-q", "origin", "main"]);
    git(&f.repo, &["checkout", "-q", &f.branch]);
    git(&f.repo, &["rebase", "-q", "main"]);
    let republished = git(&f.repo, &["rev-parse", "HEAD"]);
    git(&f.repo, &["push", "-q", "--force", "origin", &f.branch]);
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(republished);
    std::fs::write(&f.answer, answer.to_string()).unwrap();

    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &retry.run_id)
        .unwrap()
        .unwrap();
    let original_base = state.pipeline["worktree"]["base_sha"].clone();
    for (index, id, output) in [
        (
            1,
            "commit",
            json!({"phase":"commit","decision":"already_committed","committed":false,
                "task_id":f.task,"base_sha":original_base}),
        ),
        (
            2,
            "prepare_branch",
            json!({"phase":"prepare","base":"main","base_ref":"origin/main","base_sha":new_base,
                "head":f.branch,"head_sha":repaired,"remote_sha":auto_fixed,"sync_required":true}),
        ),
        (
            3,
            "sync_base",
            json!({"phase":"rebase","base":"main","base_ref":"origin/main","base_sha":new_base,
                "head":f.branch,"head_sha_before":repaired,"head_sha":republished,
                "rewritten":true,"remote_sha_before":auto_fixed}),
        ),
        (
            4,
            "push",
            json!({"phase":"push","local_sha":republished,"branch":f.branch,
                "remote_sha_before":auto_fixed}),
        ),
        (
            5,
            "pr_open",
            json!({"phase":"pr_open","pr_number":"17","head":f.branch,"base":"main",
                "base_ref":"origin/main","base_sha":new_base,"pr_reused":true,
                "pr_url":"https://github.com/owner/repository/pull/17"}),
        ),
    ] {
        state.record_step(index, JobRunState::Success, Some(output.clone()), None);
        state.record_pipeline_output(id, output);
        // The resumed steps ran in the retry itself, so their records are
        // its own rather than copies inherited from the owner.
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .complete_job_run_step(
                &retry.run_id,
                &JobRunStepParams {
                    step_index: index as usize,
                    target_type: JobTargetType::Activity,
                    target_id: id.into(),
                    state: JobRunState::Success,
                    started_at: retry.created_at,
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
    state.final_recovery = Some(
        serde_json::from_value::<FinalRecoveryCheckpoint>(json!({
            "key": {"run_id": retry.run_id, "attempt": 2},
            "failed_step_id": "complete_pr",
            "task_id": f.task,
            "admitted_at": Utc::now(),
            "decision": {"decision": "resume", "step_id": "commit",
                "rationale": "The worktree holds a validated repair."},
            "repair_commit": {"workspace_path": f.repo, "head_sha_before": auto_fixed,
                "head_sha": repaired},
            "outcome": {"kind": "resume"},
        }))
        .unwrap(),
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &retry.run_id, &state).unwrap();
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .job_run_id
            .as_deref(),
        Some(f.source.run_id.as_str()),
        "the hand-back leaves the task bound to the publishing run"
    );
    Republished {
        f,
        retry,
        auto_fixed,
        republished,
    }
}

fn follow_ups(f: &Fixture) -> Vec<String> {
    task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == task::LANDING_FOLLOW_UP_EVENT)
        .filter_map(|entry| entry.note)
        .collect()
}

/// Owner landing judges the held retry's republished head as the task's
/// publication: no `publication_identity_changed`, and it lands that head.
fn owner_landing_accepts_a_held_retry_republication() {
    let Republished {
        mut f,
        retry,
        auto_fixed,
        republished,
    } = republished_retry_lineage();
    assert_ne!(auto_fixed, republished);
    let forge = Forge::for_fixture(&f);
    forge.set_head(&republished);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));

    task::land_completion_authorized_tasks(&f.runtime).unwrap();

    let recorded = follow_ups(&f);
    assert!(
        recorded
            .iter()
            .all(|note| !note.contains("publication_identity_changed")),
        "Orbit's own pushes by {} are its publication: {recorded:?}",
        retry.run_id
    );
    assert_eq!(
        forge.merges(),
        1,
        "the republished head lands: {recorded:?}"
    );
}

/// A head nobody in the lineage pushed is still a changed publication.
fn owner_landing_still_refuses_a_foreign_head_after_a_republication() {
    let Republished { mut f, .. } = republished_retry_lineage();
    let foreign = commit_file(&f.repo, "hand.txt", "hand edit\n", "hand-pushed change");
    git(&f.repo, &["push", "-q", "origin", &f.branch]);
    let forge = Forge::for_fixture(&f);
    forge.set_head(&foreign);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));

    task::land_completion_authorized_tasks(&f.runtime).unwrap();

    let recorded = follow_ups(&f);
    assert!(
        recorded
            .iter()
            .any(|note| note.contains("publication_identity_changed") && note.contains(&foreign)),
        "{recorded:?}"
    );
    assert_eq!(forge.merges(), 0);
}

/// Source repair inspect and the operator's `resume_delivery` admit the held
/// retry at its republished head; neither discards the candidate.
fn source_repair_admits_a_held_retry_that_republished_its_pull_request() {
    let Republished {
        f,
        retry,
        republished,
        ..
    } = republished_retry_lineage();
    let inspected = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        handback_request(&f, &retry.run_id, "inspect"),
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(inspected["binding"]["source_run_id"], retry.run_id);
    assert_eq!(inspected["binding"]["head_sha"], republished);

    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.resume_delivery",
        json!({
            "id": f.task, "run_id": retry.run_id,
            "diagnosis": "Four tests regressed on the republished head; repair them",
        }),
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(admitted["retry_source_run_id"], retry.run_id);
    let reservations =
        source_repair_reservations(&task::get_task_history(f.runtime.stored(), &f.task).unwrap())
            .unwrap();
    let [reservation] = reservations.as_slice() else {
        panic!("one reservation expected: {reservations:?}");
    };
    assert_eq!(reservation.binding.head_sha, republished);
    f.wait(admitted["run_id"].as_str().unwrap());
}

/// A review task whose runs are all held: a plain move to backlog is still
/// refused, and the refusal names the non-discarding route, source repair on
/// the newest held run, which is then admitted with the candidate kept.
fn a_review_task_whose_runs_are_all_held_names_and_takes_the_keeping_route() {
    let Republished { f, retry, .. } = republished_retry_lineage();
    let runs = orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline").unwrap();
    assert!(
        runs.iter().all(|run| run.state == JobRunState::Held),
        "{runs:?}"
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );

    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.update",
        json!({"id": f.task, "status": "backlog"}),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("is held")
            && error.contains("resume_delivery")
            && error.contains(&retry.run_id),
        "the refusal names source repair on the newest held run: {error}"
    );

    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.resume_delivery",
        json!({
            "id": f.task, "run_id": retry.run_id,
            "diagnosis": "Keep the candidate and repair the republished head",
        }),
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(admitted["retry_source_run_id"], retry.run_id);
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert!(
        history
            .iter()
            .all(|entry| entry.event != orbit_types::task::CANDIDATE_DISCARDED_EVENT),
        "the candidate is kept"
    );
    f.wait(admitted["run_id"].as_str().unwrap());
}

/// A held owner delivery whose hold was recorded by a completion retry shows a
/// version to approve and lands the republished head; a hold of a run outside
/// the task's delivery lineage is refused without an `invalid input:` prefix.
fn owner_approval_offers_and_lands_a_held_completion_retry_and_refuses_foreign_run() {
    use orbit_core::app::review::{
        self, Command, DashboardAction, DashboardWrite, DashboardWritten, DistributedClaimState,
        Outcome,
    };
    use orbit_core::app::{DashboardOrigin, Session};
    use orbit_core::composition::core_for_session;
    use orbit_types::task::TaskDecision;
    use orbit_types::workflow::COMPLETION_HELD_EVENT;

    let Republished {
        mut f,
        retry,
        republished,
        ..
    } = republished_retry_lineage();
    // Mark the retry run held on CompletionHeld rather than CompletionBudgetExpired.
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .complete_job_run_step(
            &retry.run_id,
            &JobRunStepParams {
                step_index: 6,
                target_type: JobTargetType::Job,
                target_id: retry.job_id.clone(),
                state: JobRunState::Held,
                started_at: retry.created_at,
                finished_at: Utc::now(),
                duration_ms: None,
                exit_code: None,
                lock_wait_ms: None,
                agent_response_json: None,
                error_code: Some(DeliveryRefusal::CompletionHeld.error_code().into()),
                error_message: Some(format!(
                    "auto_fix_stopped: {}",
                    DeliveryRefusal::CompletionHeld.error_code()
                )),
            },
        )
        .unwrap();
    let cfg_path = f.repo.join(".orbit/config.toml");
    let cfg = std::fs::read_to_string(&cfg_path).unwrap();
    std::fs::write(
        &cfg_path,
        format!("{cfg}\n[[completion.hold]]\nname='protected'\npaths=['source.txt']\n"),
    )
    .unwrap();
    let forge = Forge::for_fixture(&f);
    forge.set_head(&republished);
    let new_base = git(&f.repo, &["rev-parse", "main"]);
    forge.set_base_sha(new_base.clone());
    let global = f._root.path().join("global");
    let rt = orbit_core::composition::from_roots(&global, &f.repo.join(".orbit")).unwrap();
    let rt = orbit_core::runtime::with_automation_machine_identity(rt, Some("hm_fixture".into()));
    f.runtime = orbit_core::runtime::with_task_pr_forge(rt, Arc::new(forge.clone()));
    record_review_certificate(&f, &f.repo, &republished, |_, _| {});
    let task_record = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let base_info = f.runtime.base();
    let hold = orbit_engine::candidate_commit_completion_hold(
        base_info.env(),
        base_info.completion_hold_rules(),
        &task_record,
        &f.repo,
        &new_base,
        &republished,
        &retry.run_id,
    )
    .unwrap()
    .expect("protected retry source");
    let card_for = |f: &Fixture| -> Value {
        let cmd = Command::ClaimConsole {
            task_id: Some(f.task.clone()),
            state: DistributedClaimState::All,
            detail: true,
        };
        let Outcome::ClaimConsole(d) = review::exec(
            &core_for_session(f.runtime.clone(), Session::new(true)),
            cmd,
        )
        .unwrap() else {
            panic!("no console")
        };
        d["owner_delivery"].clone()
    };
    let press_approve = |f: &Fixture, version: &Value, key: &str| -> Result<Value, String> {
        let act = Box::new(DashboardAction {
            write_caller: None,
            write: DashboardWrite::OwnerDelivery {
                task_id: f.task.clone(),
                version: version.clone(),
                request_id: key.into(),
                withdraw: false,
                reason: None,
            },
        });
        match review::exec(
            &core_for_session(f.runtime.clone(), Session::new(true)),
            Command::Dashboard(DashboardOrigin::default(), act),
        )
        .unwrap()
        {
            Outcome::Dashboard(DashboardWritten::Applied(v)) => Ok(v),
            Outcome::Dashboard(DashboardWritten::Failed(e)) => Err(e.to_string()),
            Outcome::Dashboard(DashboardWritten::Refused { message, .. }) => Err(message),
            _ => panic!("missing owner result"),
        }
    };
    // First, a hold naming a run outside the task's delivery lineage is refused,
    // and the card reason omits the `invalid input:` prefix.
    let mut foreign_hold = hold.clone();
    foreign_hold.run_id = "jrun-outside-lineage".into();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                        .with_decision(Some(TaskDecision::CompletionHeld(foreign_hold))),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    let refused_card = card_for(&f);
    assert!(
        refused_card["version"].is_null(),
        "foreign hold must not show a version: {refused_card}"
    );
    let refused_reason = refused_card["reason"].as_str().unwrap_or_default();
    assert!(
        !refused_reason.is_empty() && !refused_reason.starts_with("invalid input:"),
        "card reason must not carry invalid input prefix: {refused_reason}"
    );
    // Now record the hold for the completion retry itself.
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                        .with_decision(Some(TaskDecision::CompletionHeld(hold))),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    let offered = card_for(&f);
    assert!(
        offered["version"].is_object(),
        "held completion retry must offer a version: {offered}"
    );
    assert_eq!(offered["version"]["head"], json!(republished));
    assert_eq!(offered["version"]["hold"]["run_id"], json!(retry.run_id));
    let mut forged = offered["version"].clone();
    forged["hold"]["run_id"] = json!("jrun-outside-lineage");
    assert!(
        press_approve(&f, &forged, "approve-foreign").is_err(),
        "forged foreign run id must be refused"
    );
    press_approve(&f, &offered["version"], "approve-retry").unwrap();
    squash_on_merge(&f, &forge, &republished);
    task::land_completion_authorized_tasks(&f.runtime).unwrap();
    assert_eq!(forge.merges(), 1, "republished head must land");
    let settled = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(settled.status, TaskStatus::Done);
    let hist = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert!(
        hist.iter().all(|e| e.event != "merged_past_hold"),
        "approved retry landing must not record merged_past_hold"
    );
}

crate::scenario_table!(
    republished_retry_source_repair,
    owner_landing_accepts_a_held_retry_republication,
    owner_landing_still_refuses_a_foreign_head_after_a_republication,
    source_repair_admits_a_held_retry_that_republished_its_pull_request,
    a_review_task_whose_runs_are_all_held_names_and_takes_the_keeping_route,
    owner_approval_offers_and_lands_a_held_completion_retry_and_refuses_foreign_run,
);
