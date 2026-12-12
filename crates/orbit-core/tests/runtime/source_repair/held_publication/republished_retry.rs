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
use crate::task_delivery::source_repair::handoff_landing::Forge;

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
    orbit_core::test_support::EngineHost::new(f.runtime.run())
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
        orbit_core::test_support::EngineHost::new(f.runtime.run())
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

    task::land_completion_authorized_tasks(f.runtime.run()).unwrap();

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

    task::land_completion_authorized_tasks(f.runtime.run()).unwrap();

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
        f.runtime.run(),
        "orbit.workflow.run.resume",
        handback_request(&f, &retry.run_id, "inspect"),
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(inspected["binding"]["source_run_id"], retry.run_id);
    assert_eq!(inspected["binding"]["head_sha"], republished);

    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        f.runtime.run(),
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
    let runs = orbit_core::app::run::job_history(f.runtime.run(), "task_pr_pipeline").unwrap();
    assert!(
        runs.iter().all(|run| run.state == JobRunState::Held),
        "{runs:?}"
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );

    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        f.runtime.run(),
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
        f.runtime.run(),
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

crate::scenario_table!(
    republished_retry_source_repair,
    owner_landing_accepts_a_held_retry_republication,
    owner_landing_still_refuses_a_foreign_head_after_a_republication,
    source_repair_admits_a_held_retry_that_republished_its_pull_request,
    a_review_task_whose_runs_are_all_held_names_and_takes_the_keeping_route,
);
