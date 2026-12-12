//! [ORB-20956] An operator's discard of a publication survives attempts that
//! stopped without publishing.
//!
//! A publisher's candidate is discarded through the operator route, the next
//! attempt implements fresh because of it and stops held without a PR, and
//! the attempt after that must still implement fresh without another discard,
//! reusing neither the discarded head nor its PR. Every link of that chain is
//! proven from host checkpoints; anything else keeps the legacy-publication
//! refusal.

use orbit_core::app::run::JobRunListParams;
use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_engine::RunLifecycle;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::{FailureActivityCheckpoint, JobRun, PipelineState};
use std::collections::BTreeSet;

use super::published_owner::{checkpoint, next, save_run};
use super::*;

/// The fixture job's `resume_candidate` step.
const ADOPTION_STEP: u32 = 6;

const LEGACY_REFUSAL: &str = "a published candidate predates the current binding";

/// The publisher's failure handoff kept its candidate, as in the incident:
/// the next attempt's fresh outcome then names it as the discarded source.
fn keep_publisher_candidate(f: &Fixture) {
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    state.failure_activity_checkpoint = Some(FailureActivityCheckpoint {
        activity_name: "pr_failure_handoff".into(),
        failed_step_id: "complete_pr".into(),
        output: json!({"decision":"blocked_failure_pr","task_id":f.task,
            "branch":f.branch,"head":f.head,"head_sha":f.head}),
    });
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
}

/// The supported operator route: `orbit task update --status backlog
/// --discard-candidate`.
fn discard(f: &Fixture) {
    task::update_task_as_human(
        f.runtime.run(),
        &f.task,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            discard_candidate: true,
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
}

/// Admit the next owner attempt and run its candidate adoption with the
/// prior run its worktree setup recorded.
fn attempt(f: &Fixture) -> (JobRun, Value, Result<Value, String>) {
    orbit_core::test_support::EngineHost::new(f.runtime.run())
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    let (run, setup) = next(f);
    let resumed = adopt(f, &run, &setup);
    (run, setup, resumed)
}

fn adopt(f: &Fixture, run: &JobRun, setup: &Value) -> Result<Value, String> {
    execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(f.runtime.run()),
        "candidate_resume",
        &json!({}),
        &json!({"job_run_id":run.run_id,"task_ids":[f.task],
            "workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"],
            "prior_job_run_id":setup["prior_job_run_id"]}),
        false,
        &HashMap::new(),
        None,
    )
    .map_err(|error| error.to_string())
}

/// Checkpoint the attempt's adoption and stop it held, before any commit or
/// publication, as `crew_ownership_mismatch` stopped the incident's attempt.
fn hold(f: &Fixture, run: &mut JobRun, resumed: Value) {
    checkpoint(f, &run.run_id, ADOPTION_STEP, "resume_candidate", resumed);
    run.state = JobRunState::Failed;
    run.pid = None;
    run.finished_at = Some(Utc::now());
    save_run(f, run);
}

fn assert_fresh(resumed: &Value, case: &str) {
    assert_eq!(resumed["outcome"], "fresh", "{case}: {resumed}");
    assert_eq!(resumed["implement"], true, "{case}: {resumed}");
    assert!(resumed["reused_branch"].is_null(), "{case}: {resumed}");
    assert!(resumed["reused_head_sha"].is_null(), "{case}: {resumed}");
    assert!(resumed["prior_pull_request"].is_null(), "{case}: {resumed}");
}

fn clean(setup: &Value) -> String {
    git(
        &PathBuf::from(setup["workspace_path"].as_str().unwrap()),
        &["status", "--porcelain"],
    )
}

/// F2026-11-023: discard, a fresh held attempt, then an attempt that must
/// still implement fresh, and another after a restart and a second held
/// attempt.
pub(super) fn discard_survives_unpublished_held_successors() {
    let f = Fixture::new();
    keep_publisher_candidate(&f);
    let refs = task::get_task(f.runtime.stored(), &f.task)
        .unwrap()
        .external_refs;
    let publisher_state = serde_json::to_value(
        orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap(),
    )
    .unwrap();
    discard(&f);

    let (mut held, setup, resumed) = attempt(&f);
    assert_eq!(setup["prior_job_run_id"], f.source.run_id);
    let resumed = resumed.unwrap();
    assert_fresh(&resumed, "first successor");
    assert_eq!(resumed["reason_code"], "candidate_discarded");
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    assert_eq!(resumed["source_sha"], f.head);
    hold(&f, &mut held, resumed);

    let (mut following, setup, resumed) = attempt(&f);
    assert_eq!(setup["prior_job_run_id"], held.run_id);
    let resumed = resumed
        .unwrap_or_else(|error| panic!("the discard still governs after a held attempt: {error}"));
    assert_fresh(&resumed, "following attempt");
    assert_eq!(
        clean(&setup),
        "",
        "nothing of the discarded head is applied"
    );
    // A restart replays the adoption step on the same run.
    let replayed = adopt(&f, &following, &setup).unwrap();
    assert_eq!(replayed, resumed, "a restarted adoption decides the same");
    hold(&f, &mut following, resumed);

    let (_, setup, resumed) = attempt(&f);
    assert_eq!(setup["prior_job_run_id"], following.run_id);
    assert_fresh(
        &resumed.unwrap_or_else(|error| panic!("second held attempt: {error}")),
        "after two held attempts",
    );

    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.external_refs, refs, "closed publication refs are kept");
    assert_eq!(
        serde_json::to_value(
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap()
        )
        .unwrap(),
        publisher_state,
        "the discarded publication's evidence is untouched"
    );
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .filter(|e| e.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT)
            .count(),
        1,
        "no second discard was needed"
    );
}

/// Every link the walk cannot prove keeps the legacy-publication refusal,
/// before the incoming attempt touches its checkout.
pub(super) fn discard_across_successors_keeps_every_refusal() {
    for case in [
        "no_discard",
        "successor_pushed",
        "successor_handoff_published",
        "successor_committed",
        "successor_uncommitted_work",
        "successor_live",
        "successor_unauthenticated_output",
        "successor_resumed_candidate",
        "successor_names_foreign_source",
        "successor_other_prior",
        "publisher_live",
        "publisher_preserved",
        "newer_execution",
    ] {
        let mut f = Fixture::new();
        if case != "no_discard" {
            discard(&f);
        }
        let (mut held, setup, resumed) = attempt(&f);
        let resumed = match (case, resumed) {
            // Without a discard the first attempt already refuses the
            // undiscarded publication; stop it as a fresh attempt anyway.
            ("no_discard", Err(error)) => {
                assert!(error.contains("--discard-candidate"), "{case}: {error}");
                json!({"phase":"candidate_resume","outcome":"fresh","implement":true,
                    "reason":"fixture","reason_code":"no_candidate","repair":null,
                    "source_run_id":null,"source_machine_id":null,"source_branch":null,
                    "source_sha":null,"base_sha":setup["base_sha"],"prior_pull_request":null,
                    "prior_pull_request_head":null,"reused_branch":null,
                    "reused_head_sha":null,"branch_reuse_refused":null})
            }
            (_, resumed) => resumed.unwrap_or_else(|error| panic!("{case}: {error}")),
        };
        hold(&f, &mut held, resumed.clone());
        let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &held.run_id)
            .unwrap()
            .unwrap();
        match case {
            "no_discard" => {}
            "successor_pushed" => {
                // A publication after the discard stays subject to adoption.
                state.record_pipeline_output(
                    "push",
                    json!({"phase":"push","local_sha":f.head,"branch":f.branch}),
                );
                orbit_core::app::run::write_run_state(f.runtime.stored(), &held.run_id, &state)
                    .unwrap();
            }
            "successor_handoff_published" => {
                state.failure_activity_checkpoint = Some(FailureActivityCheckpoint {
                    activity_name: "pr_failure_handoff".into(),
                    failed_step_id: "resume_candidate".into(),
                    output: json!({"decision":"blocked_failure_pr","task_id":f.task}),
                });
                orbit_core::app::run::write_run_state(f.runtime.stored(), &held.run_id, &state)
                    .unwrap();
            }
            "successor_committed" => {
                // [ORB-20970] A commit the next adoption would not resume.
                state.record_pipeline_output("commit", json!({"committed":true}));
                orbit_core::app::run::write_run_state(f.runtime.stored(), &held.run_id, &state)
                    .unwrap();
            }
            "successor_uncommitted_work" => {
                // [ORB-20970] Files in the held attempt's checkout, no commit.
                let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
                std::fs::write(checkout.join("unfinished.txt"), "unfinished work\n").unwrap();
            }
            "successor_live" => {
                held.state = JobRunState::Running;
                held.pid = Some(std::process::id());
                held.finished_at = None;
                save_run(&f, &held);
            }
            "successor_unauthenticated_output" => {
                // The pipeline record no longer matches the step's output.
                state.pipeline["resume_candidate"]["source_run_id"] = json!("jrun-forged");
                orbit_core::app::run::write_run_state(f.runtime.stored(), &held.run_id, &state)
                    .unwrap();
            }
            "successor_resumed_candidate" => {
                let mut changed = resumed.clone();
                changed["outcome"] = json!("resumed_carried");
                changed["implement"] = json!(false);
                checkpoint(&f, &held.run_id, ADOPTION_STEP, "resume_candidate", changed);
            }
            "successor_names_foreign_source" => {
                let mut changed = resumed.clone();
                changed["reason_code"] = json!("candidate_discarded");
                changed["source_run_id"] = json!("jrun-foreign");
                checkpoint(&f, &held.run_id, ADOPTION_STEP, "resume_candidate", changed);
            }
            "successor_other_prior" => {
                let mut worktree = state.pipeline["worktree"].clone();
                worktree["prior_job_run_id"] = json!("jrun-other");
                checkpoint(&f, &held.run_id, 0, "worktree", worktree);
            }
            "publisher_live" => {
                f.source.pid = Some(std::process::id());
                f.source.finished_at = None;
                f.source.state = JobRunState::Running;
                save_run(&f, &f.source);
            }
            "publisher_preserved" => {
                let note = json!({"schema_version":1,"source_run_id":f.source.run_id,
                    "task_digest":"fixture"});
                orbit_core::test_support::EngineHost::new(f.runtime.run())
                    .apply_task_automation_update(
                        &f.task,
                        TaskAutomationUpdate {
                            append_history: vec![TaskHistoryEntry {
                                actor: None,
                                at: Utc::now(),
                                by: "system".into(),
                                event: "published_owner_requeued".into(),
                                note: Some(note.to_string()),
                                from_status: None,
                                to_status: None,
                                operation_id: None,
                                decision: None,
                                surface: None,
                                caller: None,
                            }],
                            ..Default::default()
                        },
                    )
                    .unwrap();
            }
            "newer_execution" => {}
            _ => unreachable!(),
        }
        orbit_core::test_support::EngineHost::new(f.runtime.run())
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    ..Default::default()
                },
            )
            .unwrap();
        let (incoming, setup) = next(&f);
        if case == "newer_execution" {
            let mut newer = orbit_core::test_support::EngineHost::new(f.runtime.run())
                .insert_job_run(
                    "task_pr_pipeline",
                    1,
                    Utc::now(),
                    Some(json!({"task_ids":[f.task]})),
                    None,
                )
                .unwrap();
            newer.state = JobRunState::Running;
            newer.pid = Some(std::process::id());
            save_run(&f, &newer);
        }
        let error = adopt(&f, &incoming, &setup).expect_err(case).to_string();
        // A publication after the discard is judged as the publisher by the
        // existing adoption checks; everything else keeps the legacy refusal.
        let expected = match case {
            "successor_pushed" => "lacks a unique requeue binding",
            _ => LEGACY_REFUSAL,
        };
        assert!(error.contains(expected), "{case}: {error}");
        assert_eq!(
            clean(&setup),
            "",
            "{case}: refusal precedes any checkout write"
        );
    }
}

/// The `successor_pushed` refusal, executed through the pipeline worker.
///
/// `next` marks its run running, and a running run is not executed, so this
/// leaves the incoming run pending and replaces the fixture catalog with one
/// `candidate_resume` step. The worker is what records the run outcome.
pub(super) fn unbound_published_candidate_resume_holds_the_run() {
    let f = Fixture::new();
    discard(&f);
    let (mut held, _setup, resumed) = attempt(&f);
    let resumed = resumed.expect("the discarded publication implements fresh once");
    hold(&f, &mut held, resumed);
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &held.run_id)
        .unwrap()
        .unwrap();
    state.record_pipeline_output(
        "push",
        json!({"phase":"push","local_sha":f.head,"branch":f.branch}),
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &held.run_id, &state).unwrap();
    orbit_core::test_support::EngineHost::new(f.runtime.run())
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();

    let mut incoming = orbit_core::test_support::EngineHost::new(f.runtime.run())
        .insert_job_run(
            "task_pr_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids":[f.task]})),
            None,
        )
        .unwrap();
    incoming.state = JobRunState::Running;
    incoming.pid = Some(std::process::id());
    incoming.started_at = Some(Utc::now());
    save_run(&f, &incoming);
    orbit_core::app::run::write_run_state(
        f.runtime.stored(),
        &incoming.run_id,
        &PipelineState::new(
            incoming.run_id.clone(),
            incoming.job_id.clone(),
            incoming.input.clone().unwrap(),
        ),
    )
    .unwrap();
    let setup = f.action(
        "worktree_setup",
        json!({"job_run_id":incoming.run_id,"run_id":incoming.run_id,"task_ids":[f.task],"base":"main","base_sync":"remote"}),
    );
    assert_eq!(
        setup["prior_job_run_id"], held.run_id,
        "the pushed successor is the publication this resume judges"
    );
    incoming =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &incoming.run_id).unwrap();
    incoming.state = JobRunState::Pending;
    incoming.pid = None;
    incoming.pid_start_time = None;
    incoming.started_at = None;
    incoming.finished_at = None;
    save_run(&f, &incoming);
    orbit_core::app::run::write_run_state(
        f.runtime.stored(),
        &incoming.run_id,
        &PipelineState::new(
            incoming.run_id.clone(),
            incoming.job_id.clone(),
            incoming.input.clone().unwrap(),
        ),
    )
    .unwrap();
    let jobs = f._root.path().join("global/resources/jobs");
    std::fs::write(
        jobs.join("task_pr_pipeline.yaml"),
        json!({
            "schemaVersion": 2,
            "kind": "Job",
            "metadata": {"name": "task_pr_pipeline"},
            "spec": {
                "state": "enabled",
                "max_active_runs": 4,
                "steps": [{
                    "id": "resume_candidate",
                    "default_input": {
                        "job_run_id": incoming.run_id,
                        "task_ids": [f.task],
                        "workspace_path": setup["workspace_path"],
                        "base_sha": setup["base_sha"],
                        "prior_job_run_id": setup["prior_job_run_id"],
                    },
                    "spec": {
                        "type": "deterministic",
                        "action": "candidate_resume",
                        "config": {},
                    },
                }],
            },
        })
        .to_string(),
    )
    .unwrap();

    let discards_before = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT)
        .count();
    let status_before = task::get_task(f.runtime.stored(), &f.task).unwrap().status;
    let executed =
        orbit_core::app::run::execute_pipeline_run_worker(f.runtime.run(), &incoming.run_id);
    let run = orbit_core::app::run::show_job_run(f.runtime.run(), &incoming.run_id).unwrap();
    let step = run
        .steps
        .iter()
        .rev()
        .find(|step| step.error_message.is_some())
        .unwrap_or_else(|| {
            panic!(
                "no refused step; state={:?} executed={executed:?}",
                run.state
            )
        });
    let message = step.error_message.as_deref().unwrap();
    assert_eq!(
        run.state,
        JobRunState::Held,
        "candidate_resume refusal must hold the run; executed={executed:?} message={message}"
    );
    assert_eq!(
        step.error_code.as_deref(),
        Some("delivery_source_repair_decision"),
        "{message}"
    );
    assert!(
        message.contains("lacks a unique requeue binding"),
        "{message}"
    );
    assert!(
        message.contains("inspect explicit source repair"),
        "{message}"
    );
    assert!(message.contains("--discard-candidate"), "{message}");
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        status_before,
        "the hold leaves the task for the operator"
    );
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|entry| entry.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT)
            .count(),
        discards_before,
        "the hold does not discard the candidate"
    );
    assert!(
        !history
            .iter()
            .any(|entry| entry.event == "published_owner_requeued"),
        "the hold does not requeue"
    );
    let runs = orbit_core::app::run::list_job_runs_observed(
        f.runtime.host(),
        JobRunListParams {
            job_id: Some("task_pr_pipeline".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let ids = runs
        .iter()
        .map(|run| run.run_id.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        ids,
        BTreeSet::from([
            f.source.run_id.as_str(),
            held.run_id.as_str(),
            incoming.run_id.as_str(),
        ]),
        "the hold does not submit another run"
    );
    assert_eq!(clean(&setup), "", "refusal precedes any checkout write");
}
