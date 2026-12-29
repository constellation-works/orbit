//! [ORB-24075] A final-recovery requeue applies the source identity the next
//! run's candidate resume applies, so it never admits a successor that fails
//! there, and every identity refusal names its predicate.

use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest};

use super::published_owner::{checkpoint, next, publication, requeue, save_run};
use super::*;

/// Make the published source fail exactly one identity predicate.
fn break_identity(f: &mut Fixture, predicate: &str) {
    match predicate {
        "source_machine" => {
            f.runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .with_transaction(|tx| {
                    tx.connection()
                        .execute(
                            "UPDATE job_runs SET executed_on_json = ?1 WHERE run_id = ?2",
                            [
                                json!({"machine_id":"hm_foreign","machine_name":null}).to_string(),
                                f.source.run_id.clone(),
                            ],
                        )
                        .unwrap();
                    Ok(())
                })
                .unwrap();
            f.source =
                orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &f.source.run_id)
                    .unwrap();
        }
        "task_set" => {
            f.source.input.as_mut().unwrap()["task_ids"] = json!([f.task, "ORB-999999"]);
            save_run(f, &f.source);
        }
        _ => unreachable!(),
    }
}

fn final_recovery_requeue(f: &Fixture) -> FinalRecoveryOutcome {
    requeue_run(f, &f.source.run_id)
}

fn requeue_run(f: &Fixture, run_id: &str) -> FinalRecoveryOutcome {
    let observed = task::final_recovery_revision(
        f.runtime.stored(),
        &task::get_task(f.runtime.stored(), &f.task).unwrap(),
    )
    .unwrap();
    let request = FinalRecoveryRequest {
        task_id: f.task.clone(),
        run_id: run_id.into(),
        observed,
        repo_root: f.repo.clone(),
        base_ref: "origin/main".into(),
        completion: FinalRecoveryCompletion::Review,
        requeue_bound: Default::default(),
    };
    task::apply_final_recovery(
        &f.runtime,
        &request,
        Some(&json!({"decision":"requeue","reason":"observation connectivity recovered"})),
    )
    .unwrap()
}

/// The ORB-23890 shape: a stopped, published owner run whose source fails
/// the owner-source identity. The requeue escalates with the failed
/// predicate instead of preserving a publication the successor's
/// `candidate_resume` would refuse.
pub(super) fn requeue_refuses_a_publication_candidate_resume_would_refuse() {
    for predicate in ["source_machine", "task_set"] {
        let mut f = Fixture::new();
        publication(&mut f);
        break_identity(&mut f, predicate);
        let outcome = final_recovery_requeue(&f);
        let FinalRecoveryOutcome::Escalated {
            reason: Some(reason),
        } = &outcome
        else {
            panic!("{predicate}: requeue must not admit a successor: {outcome:?}");
        };
        assert!(
            reason.contains(&format!(": {predicate} (")),
            "{predicate}: the refusal names its predicate: {reason}"
        );
        let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(task.status, TaskStatus::Blocked, "{predicate}");
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            !history
                .iter()
                .any(|entry| entry.event == "published_owner_requeued"),
            "{predicate}: no publication is preserved for a successor to adopt"
        );
        let recorded = history
            .iter()
            .filter(|entry| entry.event == "final_recovery_unresumable_publication")
            .map(|entry| serde_json::from_str::<Value>(entry.note.as_deref().unwrap()).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            recorded,
            vec![json!({"source_run_id":f.source.run_id,"step":"requeue","reason":predicate})],
            "{predicate}: the typed reason is recorded"
        );
    }
}

/// Every identity refusal candidate resume reaches names its predicate, and a
/// source that passes still resumes its publication.
pub(super) fn candidate_resume_identity_refusals_name_their_predicate() {
    for predicate in ["source_machine", "task_set"] {
        let mut f = Fixture::new();
        publication(&mut f);
        requeue(&mut f);
        break_identity(&mut f, predicate);
        let (run, setup) = next(&f);
        let refused = execute_deterministic_action(
            &orbit_core::test_support::EngineHost::new(&f.runtime),
            "candidate_resume",
            &json!({}),
            &json!({
                "job_run_id":run.run_id,
                "task_ids":[f.task],
                "workspace_path":setup["workspace_path"],
                "base_sha":setup["base_sha"],
                "prior_job_run_id":setup["prior_job_run_id"]
            }),
            false,
            &HashMap::new(),
            None,
        )
        .unwrap_err();
        assert!(
            refused.to_string().contains(&format!(
                "not an exact owner-local single-task execution: {predicate} ("
            )),
            "{predicate}: {refused}"
        );
    }
    let mut f = Fixture::new();
    publication(&mut f);
    requeue(&mut f);
    let (run, setup) = next(&f);
    let resumed = f.action("candidate_resume", json!({"job_run_id":run.run_id,"task_ids":[f.task],"workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"],"prior_job_run_id":setup["prior_job_run_id"]}));
    assert_eq!(resumed["outcome"], "resumed_carried");
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    checkpoint(&f, &run.run_id, 6, "resume_candidate", resumed);
}

/// [ORB-31682] The ORB-31580 shape: the run pushed, then `pr_open` failed
/// (a forge rate limit), so no `pr_open` checkpoint exists. Adoption of such
/// a source needs that checkpoint, so the requeue escalates with a typed
/// reason instead of admitting a successor that refuses before implementing.
/// The same run with its authenticated `pr_open` checkpoint is still
/// preserved (`candidate_resume_identity_refusals_name_their_predicate`,
/// `published_completion_requeue_adopts_without_reimplementation`).
pub(super) fn requeue_refuses_a_push_with_no_pr_open_checkpoint() {
    let mut f = Fixture::new();
    publication(&mut f);
    assert!(f.source.input.as_ref().is_none_or(|input| {
        input
            .get(orbit_types::workflow::SOURCE_REPAIR_KEY)
            .is_none()
    }));
    let mut state = f.state.clone();
    assert!(state.pipeline.get("push").is_some_and(|v| !v.is_null()));
    assert!(
        state
            .pipeline
            .as_object_mut()
            .unwrap()
            .remove("pr_open")
            .is_some()
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    let outcome = final_recovery_requeue(&f);
    let FinalRecoveryOutcome::Escalated {
        reason: Some(reason),
    } = &outcome
    else {
        panic!("requeue must not admit a successor: {outcome:?}");
    };
    assert!(
        reason.contains(": pr_checkpoint_missing ("),
        "the refusal names the missing PR checkpoint: {reason}"
    );
    let requests = task::get_task_decision_requests(&f.runtime, &f.task).unwrap();
    let action = requests
        .iter()
        .inspect(|request| assert_card_is_plain(request))
        .find_map(|request| request.operator_detail.as_deref())
        .expect("the refusal keeps the exact route");
    assert!(
        action.contains("--discard-candidate")
            && action.contains("no authenticated pull request")
            && action.contains("Without inherited source-repair input")
            && action.contains("explicit source repair cannot adopt it"),
        "the first-publication action is to discard and retry fresh: {action}"
    );
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert!(
        !history
            .iter()
            .any(|entry| entry.event == "published_owner_requeued"),
        "no publication is preserved for a successor to adopt"
    );
    let recorded = history
        .iter()
        .filter(|entry| entry.event == "final_recovery_unresumable_publication")
        .map(|entry| serde_json::from_str::<Value>(entry.note.as_deref().unwrap()).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        recorded,
        vec![json!({
            "source_run_id": f.source.run_id,
            "step": "requeue",
            "reason": "pr_checkpoint_missing"
        })]
    );
}

pub(super) fn requeue_reports_unreadable_source_definition() {
    let mut f = Fixture::new();
    publication(&mut f);
    assert!(
        f.state
            .pipeline
            .get("pr_open")
            .is_some_and(|v| !v.is_null())
    );
    let snapshot = f
        .runtime
        .base()
        .paths()
        .job_runs_dir
        .join(format!("{}.job.yaml", f.source.run_id));
    std::fs::create_dir_all(&f.runtime.base().paths().job_runs_dir).unwrap();
    std::fs::write(&snapshot, "invalid: [").unwrap();
    let observed = task::final_recovery_revision(
        f.runtime.stored(),
        &task::get_task(f.runtime.stored(), &f.task).unwrap(),
    )
    .unwrap();
    let request = FinalRecoveryRequest {
        task_id: f.task.clone(),
        run_id: f.source.run_id.clone(),
        observed,
        repo_root: f.repo.clone(),
        base_ref: "origin/main".into(),
        completion: FinalRecoveryCompletion::Review,
        requeue_bound: Default::default(),
    };
    let error = task::apply_final_recovery(
        &f.runtime,
        &request,
        Some(&json!({"decision":"requeue","reason":"observation connectivity recovered"})),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains(&snapshot.display().to_string()),
        "{error}"
    );
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert!(
        !history
            .iter()
            .any(|entry| entry.event == "published_owner_requeued")
    );
    assert!(
        !history
            .iter()
            .any(|entry| entry.event == "final_recovery_unresumable_publication")
    );
}

/// Completion retries inherit the publisher's checkpoints without running
/// worktree setup again. Admission would still see the original publisher.
pub(super) fn completion_retry_cannot_requeue_under_a_different_publication_owner() {
    let mut f = Fixture::new();
    publication(&mut f);
    f.source.state = JobRunState::Failed;
    f.source.pid = None;
    f.source.finished_at = Some(Utc::now());
    save_run(&f, &f.source);
    let mut retry = orbit_core::test_support::EngineHost::new(&f.runtime)
        .insert_job_run(
            "task_pr_pipeline",
            2,
            Utc::now(),
            f.source.input.clone(),
            Some(f.source.run_id.clone()),
        )
        .unwrap();
    retry.state = JobRunState::Failed;
    retry.finished_at = Some(Utc::now());
    save_run(&f, &retry);
    let mut state = f.state.clone();
    state.run_id = retry.run_id.clone();
    orbit_core::app::run::write_run_state(f.runtime.stored(), &retry.run_id, &state).unwrap();

    let outcome = requeue_run(&f, &retry.run_id);
    assert!(
        matches!(outcome, FinalRecoveryOutcome::Escalated { .. }),
        "{outcome:?}"
    );
    assert_eq!(requeue_run(&f, &retry.run_id), outcome);
    let current = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(current.status, TaskStatus::Blocked);
    assert_eq!(current.job_run_id, Some(f.source.run_id.clone()));
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert!(!history.iter().any(|entry| matches!(
        entry.event.as_str(),
        "published_owner_requeued"
            | "final_recovery_requeued"
            | orbit_types::task::CANDIDATE_DISCARDED_EVENT
    )));
    let requests = task::get_task_decision_requests(&f.runtime, &f.task).unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].answers.len(), 1);
    assert!(requests[0].answers[0].option.is_none());
    assert_card_is_plain(&requests[0]);
    let action = requests[0].operator_detail.as_deref().unwrap();
    assert!(
        action.contains(&retry.run_id)
            && action.contains(&f.source.run_id)
            && action.contains("orbit.workflow")
            && action.contains("refresh")
            && !action.contains("--discard-candidate"),
        "{action}"
    );
}

/// [ORB-43189] A blocked run whose pipeline pushed without a failure-handoff
/// receipt keeping its pull request (such as a failure at `pr_open`) refuses
/// requeue, but when `orbit job resume <run>` can still resume it:
/// - the requeue refusal names `orbit job resume <run>`,
/// - the final-recovery decision names `orbit job resume <run>` and does not
///   recommend discarding or a refused requeue,
/// - even an already-raised `"Done — requeue"` or discarding-rewrite request
///   clears `recommended` and exposes `resume_check` without side effects,
/// - once the worktree is removed so resume cannot run, the refusal no longer
///   claims the run is resumable and the refused requeue still stays
///   unrecommended.
pub(super) fn missing_receipt_resumable_run_names_resume_and_never_recommends_refused_or_discard() {
    use orbit_types::task::{
        DecisionAction, DecisionAnswer, DecisionBinding, DecisionGate, DecisionOption,
        DecisionRequest, DecisionRewrite,
    };

    let mut f = Fixture::new();
    let checkout = publication(&mut f);
    // Simulate a `pr_open` failure: `push` succeeded, no `pr_open` checkpoint,
    // no failure-handoff receipt keeping its PR, and the run ended `Failed`
    // while its worktree is still on disk.
    let mut state = f.state.clone();
    assert!(state.pipeline.get("push").is_some_and(|v| !v.is_null()));
    state.pipeline.as_object_mut().unwrap().remove("pr_open");
    state.failure_activity_checkpoint = None;
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    f.source.state = JobRunState::Failed;
    f.source.pid = None;
    f.source.finished_at = Some(Utc::now());
    save_run(&f, &f.source);

    let run_id = f.source.run_id.clone();
    let resume_cmd = format!("orbit job resume {run_id}");

    // 1) Final-recovery escalation on this failed run without receipt names
    //    `orbit job resume <run>`, keeps the card plain, and does not
    //    recommend discarding or a refused requeue.
    super::failed_publication::escalate(&f, &run_id);
    let requests = task::get_task_decision_requests(&f.runtime, &f.task).unwrap();
    assert_eq!(requests.len(), 1);
    let raised = &requests[0];
    assert_card_is_plain(raised);
    assert_eq!(raised.answers.len(), 1);
    assert_eq!(raised.answers[0].id, "dismiss");
    assert!(
        raised
            .operator_detail
            .as_deref()
            .is_some_and(|detail| detail.contains(&resume_cmd)),
        "decision must name exact resume command `{resume_cmd}`: {:?}",
        raised.operator_detail
    );
    assert!(
        raised
            .human_action
            .as_deref()
            .is_some_and(|action| action.contains("Resume")),
        "decision human_action must lead with Resume, not discard: {:?}",
        raised.human_action
    );

    // 2) Requeue refusal names the missing receipt AND `orbit job resume <run>`.
    let refusal = task::requeue_task_as_operator(
        &f.runtime,
        &f.task,
        "try requeue",
        task::OperatorRequeueDisposition::Resume,
        Some("operator"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        refusal.contains("the run's failure handoff recorded no receipt keeping its pull request")
            && refusal.contains(&resume_cmd),
        "requeue refusal must name missing receipt and exact resume command: {refusal}"
    );

    // 3) Even for an already-stored open request offering "Done — requeue"
    //    marked `recommended: "done"` and advising "Discard and re-implement",
    //    reading/showing it clears `recommended`, exposes `resume_check`,
    //    and leaves the run and task untouched (side-effect-free).
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let blocked_at = history
        .iter()
        .rev()
        .find(|entry| entry.to_status == Some(TaskStatus::Blocked))
        .unwrap()
        .at;
    let binding = DecisionBinding::BlockEpisode {
        episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
    };
    let mut legacy_requeue = DecisionRequest::new(
        f.task.clone(),
        DecisionGate::BlockTriage,
        vec![DecisionAnswer {
            risk_tier: Default::default(),
            id: "done".into(),
            label: "Done — requeue".into(),
            consequence: "Returns the task to backlog.".into(),
            option: Some(DecisionOption {
                summary: "Done — requeue".into(),
                rewrite: None,
                action: Some(DecisionAction::Requeue),
            }),
            acts: Vec::new(),
        }],
        binding.clone(),
        "final_recovery".into(),
        Utc::now(),
    );
    legacy_requeue.recommended = Some("done".into());
    legacy_requeue.human_action =
        Some("To start over, press \"Discard and re-implement\" on this task.".into());

    // Also raise a `Decide` request whose recommended option is a changing
    // rewrite (which discards the candidate).
    let mut discard_decide = DecisionRequest::new(
        f.task.clone(),
        DecisionGate::BlockTriage,
        vec![
            DecisionAnswer {
                risk_tier: Default::default(),
                id: "1".into(),
                label: "Rewrite and retry".into(),
                consequence: "Rewrites the task and requeues.".into(),
                option: Some(DecisionOption {
                    summary: "Rewrite and retry".into(),
                    rewrite: Some(DecisionRewrite {
                        description: Some("Rewritten task description".into()),
                        acceptance_criteria: None,
                    }),
                    action: Some(DecisionAction::Requeue),
                }),
                acts: Vec::new(),
            },
            DecisionAnswer {
                risk_tier: Default::default(),
                id: "2".into(),
                label: "Keep blocked".into(),
                consequence: "Stays blocked.".into(),
                option: None,
                acts: Vec::new(),
            },
        ],
        binding,
        "final_recovery".into(),
        Utc::now(),
    );
    discard_decide.recommended = Some("1".into());

    // 3a) Test `legacy_requeue` while it is the active open request for this
    //     block episode (before a newer `block_triage` request supersedes it).
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![legacy_requeue.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();

    let run_before =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &run_id).unwrap();
    let task_before = task::get_task(f.runtime.stored(), &f.task).unwrap();

    let shown =
        task::decision_request_shown(&f.runtime, &legacy_requeue.id, Some(&f.task)).unwrap();
    assert_eq!(shown["state"], "open", "{shown}");
    assert!(
        shown["recommended"].is_null(),
        "refused `Done — requeue` must never be marked recommended: {shown}"
    );
    assert_eq!(shown["resume_check"]["state"], "resumable", "{shown}");
    assert_eq!(shown["resume_check"]["command"], resume_cmd, "{shown}");
    assert!(
        shown["operator_detail"]
            .as_str()
            .is_some_and(|detail| detail.contains(&resume_cmd)),
        "shown operator_detail must name exact resume command: {shown}"
    );
    assert!(
        shown["human_action"]
            .as_str()
            .is_some_and(|action| action.contains("Resume")),
        "shown human_action must not advise only discard while resumable: {shown}"
    );

    // Confirm side-effect-free read: run and task unchanged.
    let run_after =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &run_id).unwrap();
    let task_after = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(run_before.state, run_after.state);
    assert_eq!(task_before.status, task_after.status);
    assert_eq!(task_before.updated_at, task_after.updated_at);

    // 3b) Append `discard_decide` (a newer open request for this episode) and
    //     confirm discarding is never recommended while the run is resumable.
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![discard_decide.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    let shown_discard =
        task::decision_request_shown(&f.runtime, &discard_decide.id, Some(&f.task)).unwrap();
    assert_eq!(shown_discard["state"], "open", "{shown_discard}");
    assert!(
        shown_discard["recommended"].is_null(),
        "discarding a candidate must never be recommended while the run is resumable: {shown_discard}"
    );

    // 4) Remove the reused worktree so the run can no longer be resumed.
    git(
        &f.repo,
        &["worktree", "remove", "--force", checkout.to_str().unwrap()],
    );
    let refusal_unresumable = task::requeue_task_as_operator(
        &f.runtime,
        &f.task,
        "try requeue after worktree gone",
        task::OperatorRequeueDisposition::Resume,
        Some("operator"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        !refusal_unresumable.contains("can still be resumed"),
        "non-resumable run must not claim it can still be resumed: {refusal_unresumable}"
    );
    let shown_discard_now =
        task::decision_request_shown(&f.runtime, &discard_decide.id, Some(&f.task)).unwrap();
    assert_eq!(shown_discard_now["state"], "open", "{shown_discard_now}");
    assert_eq!(
        shown_discard_now["recommended"], "1",
        "once the run is no longer resumable, an admissible rewrite option keeps its recommendation: {shown_discard_now}"
    );
    assert!(
        shown_discard_now.get("resume_check").is_none(),
        "non-resumable run omits resume_check: {shown_discard_now}"
    );
    // A fresh refused `Done — requeue` request still stays unrecommended when
    // the run is not resumable.
    let mut legacy_after = DecisionRequest::new(
        f.task.clone(),
        DecisionGate::BlockTriage,
        legacy_requeue.answers.clone(),
        legacy_requeue.binding.clone(),
        "final_recovery".into(),
        Utc::now(),
    );
    legacy_after.recommended = Some("done".into());
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![legacy_after.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    let shown_unresumable =
        task::decision_request_shown(&f.runtime, &legacy_after.id, Some(&f.task)).unwrap();
    assert_eq!(shown_unresumable["state"], "open", "{shown_unresumable}");
    assert!(
        shown_unresumable["recommended"].is_null(),
        "refused requeue remains unrecommended even when unresumable: {shown_unresumable}"
    );
    assert!(
        shown_unresumable.get("resume_check").is_none(),
        "non-resumable run omits resume_check: {shown_unresumable}"
    );
}
